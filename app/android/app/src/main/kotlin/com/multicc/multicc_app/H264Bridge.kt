package com.multicc.multicc_app

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

/**
 * 「🖥 屏幕」高清流畅模式的 Android 解码器：MediaCodec 解 H.264，YUV420 → BGRA，
 * 再经 MethodChannel 交给 Flutter 页面（与 RFB 的 framebuffer 同一格式）。
 *
 * 通道协议见 app/lib/services/platform_h264_decoder.dart：
 *   Dart → 原生  create / decode {bytes, pts, key, width, height} / dispose
 *   原生 → Dart  frame {bytes(BGRA), width, height, seq}
 *                error {message}   ← 积压/解码失败，前端据此重新要关键帧
 *
 * 解码输出统一降到 ≤1280 宽，避免 5K Retina 原始尺寸在手机端每帧搬运几十 MB。
 */
class H264Bridge(messenger: BinaryMessenger) : MethodChannel.MethodCallHandler {
    companion object {
        private const val MAX_WIDTH = 1280
        private const val CHANNEL = "com.multicc.multicc_app/h264"
    }

    private val channel = MethodChannel(messenger, CHANNEL)
    private val main = Handler(Looper.getMainLooper())
    private val thread = HandlerThread("multicc-h264").apply { start() }
    private val worker = Handler(thread.looper)
    private val pending = AtomicInteger(0)
    private val closed = AtomicBoolean(false)
    private val latestFrame = AtomicReference<HashMap<String, Any>?>(null)
    private val frameScheduled = AtomicBoolean(false)

    // 通道是 App 级单例，而 Dart 每开一次「🖥 屏幕」都会 create/dispose 一次解码器。
    // epoch 用来作废旧会话还排在 worker 队列里的任务；create 时重新放行。
    private val epoch = AtomicInteger(0)

    // 只在 worker 线程访问。
    private var codec: MediaCodec? = null
    private var csdKey: String? = null
    private var width = 0
    private var height = 0
    private var seq = 0
    private var consecutiveInputStalls = 0
    private var inputsSinceOutput = 0
    private var yScratch = ByteArray(0)
    private var uScratch = ByteArray(0)
    private var vScratch = ByteArray(0)
    // 复用三缓冲 BGRA 输出数组，避免每帧分配 4MB LOS 对象引发连续 500ms GC 停顿，
    // 同时保证主线程正在读取的槽位、待发最新帧槽位与 worker 写入槽位互不重叠。
    private val outPool = arrayOf(ByteArray(0), ByteArray(0), ByteArray(0))
    private var outSlot = 0
    private val uiBusy = AtomicBoolean(false)

    // BT.709 limited-range 查表（H.264 HD 的常见标记），结果按 1/64 缩放。
    private val yTab = IntArray(256) { ((1.164 * (it - 16)) * 64).toInt().coerceAtLeast(0) }
    private val rvTab = IntArray(256) { (1.793 * (it - 128) * 64).toInt() }
    private val guTab = IntArray(256) { (-0.213 * (it - 128) * 64).toInt() }
    private val gvTab = IntArray(256) { (-0.533 * (it - 128) * 64).toInt() }
    private val buTab = IntArray(256) { (2.112 * (it - 128) * 64).toInt() }

    init {
        channel.setMethodCallHandler(this)
    }

    override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            "create" -> {
                // 新会话：放行 + 换 epoch，并清掉上一轮可能残留的 codec 与待派发帧。
                closed.set(false)
                latestFrame.set(null)
                val e = epoch.incrementAndGet()
                worker.post {
                    if (epoch.get() == e) releaseCodec()
                }
                result.success(hasAvcDecoder())
            }
            "decode" -> {
                val bytes = call.argument<ByteArray>("bytes")
                if (bytes == null || bytes.isEmpty()) {
                    result.success(null)
                    return
                }
                val key = call.argument<Boolean>("key") ?: false
                val pts = (call.argument<Number>("pts") ?: 0).toLong()
                val w = (call.argument<Number>("width") ?: 0).toInt()
                val h = (call.argument<Number>("height") ?: 0).toInt()
                if (closed.get()) {
                    result.success(null)
                    return
                }
                // 积压超过 2 帧就丢普通帧，让前端重关键帧——和 Web 端同一策略。
                if (!key && pending.get() > 2) {
                    notifyNeedKey()
                    result.success(null)
                    return
                }
                val e = epoch.get()
                pending.incrementAndGet()
                worker.post {
                    try {
                        if (epoch.get() != e || closed.get()) return@post
                        feed(bytes, key, pts, w, h)
                        drain()
                    } catch (_: Exception) {
                        resetCodec()
                        notifyNeedKey()
                    } finally {
                        pending.decrementAndGet()
                    }
                }
                result.success(null)
            }
            "dispose" -> {
                closed.set(true)
                latestFrame.set(null)
                epoch.incrementAndGet()
                worker.post { releaseCodec() }
                result.success(null)
            }
            else -> result.notImplemented()
        }
    }

    private fun hasAvcDecoder(): Boolean = try {
        MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.any { info ->
            !info.isEncoder && info.supportedTypes.any { it.equals("video/avc", true) }
        }
    } catch (_: Exception) {
        false
    }

    private fun feed(data: ByteArray, key: Boolean, pts: Long, w: Int, h: Int) {
        val c = ensureCodec(data, key, w, h) ?: run {
            if (!key) notifyNeedKey()
            return
        }
        // 先排空已有输出缓冲，避免输出队列积压反压导致 dequeueInputBuffer 永久超时。
        drain()
        // 部分软件解码器（如 OMX.google.h264.decoder）在丢帧或路径切换后可能继续吃输入却不再吐帧；
        // 连续送入超过 12 帧仍无任何输出时主动重建解码器并请求关键帧，避免长达十余秒的假死。
        if (!key && inputsSinceOutput >= 12) {
            resetCodec()
            notifyNeedKey()
            return
        }
        val activeCodec = codec ?: return
        val index = activeCodec.dequeueInputBuffer(10_000)
        if (index < 0) {
            consecutiveInputStalls += 1
            if (consecutiveInputStalls >= 3) {
                resetCodec()
            }
            notifyNeedKey()
            return
        }
        consecutiveInputStalls = 0
        val buffer = activeCodec.getInputBuffer(index) ?: return
        buffer.clear()
        buffer.put(data)
        val flags = if (key) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
        activeCodec.queueInputBuffer(index, 0, data.size, pts, flags)
        inputsSinceOutput += 1
    }

    private fun drain() {
        val c = codec ?: return
        val info = MediaCodec.BufferInfo()
        while (true) {
            val out = try {
                c.dequeueOutputBuffer(info, 0)
            } catch (_: Exception) {
                resetCodec()
                return
            }
            when {
                out >= 0 -> {
                    inputsSinceOutput = 0
                    try {
                        if (info.size > 0) emitFrame(c, out)
                    } finally {
                        try {
                            c.releaseOutputBuffer(out, false)
                        } catch (_: Exception) {
                            resetCodec()
                            return
                        }
                    }
                }
                out == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                    val f = c.outputFormat
                    width = f.getInteger(MediaFormat.KEY_WIDTH)
                    height = f.getInteger(MediaFormat.KEY_HEIGHT)
                }
                else -> return
            }
        }
    }

    private fun ensureCodec(data: ByteArray, key: Boolean, w: Int, h: Int): MediaCodec? {
        codec?.let { existing ->
            if (key) {
                val fp = parameterFingerprint(data, w, h)
                if ((fp != null && fp != csdKey) || inputsSinceOutput >= 4) {
                    releaseCodec()
                } else {
                    return existing
                }
            } else {
                return existing
            }
        }
        if (!key) return null
        val nals = splitAnnexB(data)
        val sps = nals.firstOrNull { it.type == 7 }?.bytes ?: return null
        val pps = nals.firstOrNull { it.type == 8 }?.bytes ?: return null
        csdKey = "${sps.size}:${sps.contentHashCode()}:${pps.size}:${pps.contentHashCode()}:${w}x${h}"
        width = if (w > 0) w else 1920
        height = if (h > 0) h else 1080
        val format = MediaFormat.createVideoFormat("video/avc", width, height)
        format.setByteBuffer("csd-0", ByteBuffer.wrap(sps))
        format.setByteBuffer("csd-1", ByteBuffer.wrap(pps))
        format.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible)
        return try {
            val c = MediaCodec.createDecoderByType("video/avc")
            c.configure(format, null, null, 0)
            c.start()
            codec = c
            consecutiveInputStalls = 0
            c
        } catch (_: Exception) {
            notifyNeedKey()
            null
        }
    }

    private fun parameterFingerprint(data: ByteArray, w: Int, h: Int): String? {
        val nals = splitAnnexB(data)
        val sps = nals.firstOrNull { it.type == 7 }?.bytes ?: return null
        val pps = nals.firstOrNull { it.type == 8 }?.bytes ?: return null
        return "${sps.size}:${sps.contentHashCode()}:${pps.size}:${pps.contentHashCode()}:${w}x${h}"
    }

    private fun releaseCodec() {
        val c = codec
        codec = null
        csdKey = null
        consecutiveInputStalls = 0
        inputsSinceOutput = 0
        if (c != null) {
            try {
                c.stop()
            } catch (_: Exception) {
            }
            try {
                c.release()
            } catch (_: Exception) {
            }
        }
    }

    private fun resetCodec() {
        releaseCodec()
    }

    private fun emitFrame(c: MediaCodec, index: Int) {
        // 如果主线程正在派发上一帧且已有最新待发帧，跳过本中间帧的 YUV→BGRA 转换，
        // 避免无意义的 CPU 与 GC 抖动（MediaCodec 仍正常解码参考帧，不破坏码流状态）。
        if (uiBusy.get() && latestFrame.get() != null) {
            return
        }
        val image = try {
            c.getOutputImage(index)
        } catch (_: Exception) {
            null
        } ?: return
        val sw = image.width
        val sh = image.height
        if (sw <= 0 || sh <= 0) return
        val dw = if (sw > MAX_WIDTH) MAX_WIDTH else sw
        val dh = if (dw == sw) sh else maxOf(2, (sh * dw / sw))
        val needed = dw * dh * 4
        outSlot = (outSlot + 1) % outPool.size
        if (outPool[outSlot].size != needed) {
            outPool[outSlot] = ByteArray(needed)
        }
        val out = outPool[outSlot]

        val yPlane = image.planes[0]
        val uPlane = image.planes[1]
        val vPlane = image.planes[2]
        val yBuf = yPlane.buffer
        val uBuf = uPlane.buffer
        val vBuf = vPlane.buffer
        val yRow = yPlane.rowStride
        val yPix = yPlane.pixelStride
        val uRow = uPlane.rowStride
        val uPix = uPlane.pixelStride
        val vRow = vPlane.rowStride
        val vPix = vPlane.pixelStride

        // Bulk-copy planes into reusable heap ByteArrays so pixel loops avoid
        // millions of per-byte DirectByteBuffer JNI calls per frame.
        val yLen = yBuf.remaining()
        val uLen = uBuf.remaining()
        val vLen = vBuf.remaining()
        if (yScratch.size < yLen) yScratch = ByteArray(yLen)
        if (uScratch.size < uLen) uScratch = ByteArray(uLen)
        if (vScratch.size < vLen) vScratch = ByteArray(vLen)
        yBuf.duplicate().get(yScratch, 0, yLen)
        uBuf.duplicate().get(uScratch, 0, uLen)
        vBuf.duplicate().get(vScratch, 0, vLen)

        val yArr = yScratch
        val uArr = uScratch
        val vArr = vScratch
        val yTabLocal = yTab
        val rvTabLocal = rvTab
        val guTabLocal = guTab
        val gvTabLocal = gvTab
        val buTabLocal = buTab
        val yMax = yLen - 1
        val uMax = uLen - 1
        val vMax = vLen - 1

        for (y in 0 until dh) {
            val sy = y * sh / dh
            val yBase = sy * yRow
            val cBaseU = (sy shr 1) * uRow
            val cBaseV = (sy shr 1) * vRow
            var p = y * dw * 4
            for (x in 0 until dw) {
                val sx = x * sw / dw
                val yi = yBase + sx * yPix
                val ui = cBaseU + (sx shr 1) * uPix
                val vi = cBaseV + (sx shr 1) * vPix
                val yv = yArr[if (yi <= yMax) yi else yMax].toInt() and 0xFF
                val u = uArr[if (ui <= uMax) ui else uMax].toInt() and 0xFF
                val v = vArr[if (vi <= vMax) vi else vMax].toInt() and 0xFF
                val yy = yTabLocal[yv]
                val r = (yy + rvTabLocal[v]) shr 6
                val g = (yy + guTabLocal[u] + gvTabLocal[v]) shr 6
                val b = (yy + buTabLocal[u]) shr 6
                out[p] = if (b < 0) 0 else if (b > 255) -1 else b.toByte()
                out[p + 1] = if (g < 0) 0 else if (g > 255) -1 else g.toByte()
                out[p + 2] = if (r < 0) 0 else if (r > 255) -1 else r.toByte()
                out[p + 3] = -1
                p += 4
            }
        }

        seq += 1
        val args = HashMap<String, Any>()
        args["bytes"] = out
        args["width"] = dw
        args["height"] = dh
        args["seq"] = seq
        latestFrame.set(args)
        scheduleMainDeliver()
    }

    private fun scheduleMainDeliver() {
        if (frameScheduled.compareAndSet(false, true)) {
            main.post {
                uiBusy.set(true)
                frameScheduled.set(false)
                try {
                    val frame = latestFrame.getAndSet(null)
                    if (!closed.get() && frame != null) {
                        channel.invokeMethod("frame", frame)
                    }
                } finally {
                    uiBusy.set(false)
                    if (!closed.get() && latestFrame.get() != null) {
                        scheduleMainDeliver()
                    }
                }
            }
        }
    }

    private fun notifyNeedKey() {
        main.post {
            if (!closed.get()) {
                channel.invokeMethod("error", hashMapOf("message" to "decode-need-key"))
            }
        }
    }

    private class Nal(val type: Int, val bytes: ByteArray)

    /** Annex B 拆 NAL；返回的 bytes 保留原起始码（MediaCodec csd 需要）。 */
    private fun splitAnnexB(data: ByteArray): List<Nal> {
        val marks = ArrayList<IntArray>() // [codeStart, payloadStart]
        var i = 0
        while (i + 3 <= data.size) {
            if (i + 4 <= data.size &&
                data[i] == 0.toByte() && data[i + 1] == 0.toByte() &&
                data[i + 2] == 0.toByte() && data[i + 3] == 1.toByte()
            ) {
                marks.add(intArrayOf(i, i + 4))
                i += 4
            } else if (data[i] == 0.toByte() && data[i + 1] == 0.toByte() && data[i + 2] == 1.toByte()) {
                marks.add(intArrayOf(i, i + 3))
                i += 3
            } else {
                i += 1
            }
        }
        val out = ArrayList<Nal>(marks.size)
        for (k in marks.indices) {
            val payload = marks[k][1]
            val end = if (k + 1 < marks.size) marks[k + 1][0] else data.size
            if (payload >= end) continue
            val type = data[payload].toInt() and 0x1F
            out.add(Nal(type, data.copyOfRange(marks[k][0], end)))
        }
        return out
    }
}
