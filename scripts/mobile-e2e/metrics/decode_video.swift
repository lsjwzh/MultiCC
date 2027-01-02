import AVFoundation
import CoreGraphics
import CoreVideo
import Foundation
import ImageIO

// Decodes an Android screenrecord MP4 using macOS AVFoundation (zero external
// dependencies), locates the 36-cell visual timecode barcode rendered by
// arena.html ([Magenta][Cyan] + 32 data bits + [Cyan][Magenta]), and computes
// true effective video FPS, frame-update intervals, and freeze counts.
//
// Usage:
//   decode_video <input.mp4> [--max-samples 2000]

struct BarcodeBox {
    let xStart: Int
    let xEnd: Int
    let yMid: Int
}

struct DecodedSample: Codable {
    let videoFrame: Int
    let ptsMs: Double
    let frameSeq: Int
    let hostMs12: Int
}

struct VideoSummary: Codable {
    let ok: Bool
    let inputPath: String
    let width: Int
    let height: Int
    let durationMs: Double
    let totalVideoFrames: Int
    let decodedFrames: Int
    let decodeSuccessRate: Double
    let uniqueSeqFrames: Int
    let effectiveFps: Double
    let interUpdateP50Ms: Double
    let interUpdateP95Ms: Double
    let maxFreezeMs: Double
    let freezeCountOver100ms: Int
    let freezeCountOver250ms: Int
    let freezeCountOver500ms: Int
    let barcodeBox: [Int]?
    let samples: [DecodedSample]
    let error: String?
}

@inline(__always)
func isMagenta(_ r: UInt8, _ g: UInt8, _ b: UInt8) -> Bool {
    return r >= 145 && b >= 145 && g <= 130 && (Int(r) - Int(g)) >= 50 && (Int(b) - Int(g)) >= 50
}

@inline(__always)
func isCyan(_ r: UInt8, _ g: UInt8, _ b: UInt8) -> Bool {
    return g >= 145 && b >= 145 && r <= 130 && (Int(g) - Int(r)) >= 50 && (Int(b) - Int(r)) >= 50
}

@inline(__always)
func pixelLuma(_ base: UnsafePointer<UInt8>, _ bpr: Int, _ x: Int, _ y: Int) -> Double {
    let off = y * bpr + x * 4
    let b = Double(base[off])
    let g = Double(base[off + 1])
    let r = Double(base[off + 2])
    return 0.299 * r + 0.587 * g + 0.114 * b
}

func locateBarcode(base: UnsafePointer<UInt8>, width: Int, height: Int, bpr: Int) -> BarcodeBox? {
    // Scan rows with stride 2 to find horizontal spans bounded by Magenta+Cyan ... Cyan+Magenta.
    var bestBox: BarcodeBox? = nil
    var bestScore = 0

    for y in stride(from: 2, to: height - 2, by: 2) {
        let row = base.advanced(by: y * bpr)
        var leftMagStart = -1
        var rightMagEnd = -1

        for x in 0..<width {
            let off = x * 4
            let b = row[off]
            let g = row[off + 1]
            let r = row[off + 2]
            if isMagenta(r, g, b) {
                if leftMagStart < 0 {
                    leftMagStart = x
                }
                rightMagEnd = x
            }
        }
        guard leftMagStart >= 0, rightMagEnd - leftMagStart >= 108 else {
            continue
        }

        let span = Double(rightMagEnd - leftMagStart + 1)
        let cellW = span / 36.0
        // Verify cell 0 (M), cell 1 (C), cell 34 (C), cell 35 (M)
        let c0x = min(width - 1, max(0, leftMagStart + Int(cellW * 0.5)))
        let c1x = min(width - 1, max(0, leftMagStart + Int(cellW * 1.5)))
        let c34x = min(width - 1, max(0, leftMagStart + Int(cellW * 34.5)))
        let c35x = min(width - 1, max(0, leftMagStart + Int(cellW * 35.5)))

        func checkM(_ x: Int) -> Bool {
            let o = x * 4
            return isMagenta(row[o + 2], row[o + 1], row[o])
        }
        func checkC(_ x: Int) -> Bool {
            let o = x * 4
            return isCyan(row[o + 2], row[o + 1], row[o])
        }

        if checkM(c0x) && checkC(c1x) && checkC(c34x) && checkM(c35x) {
            // Find the full vertical extent of the Magenta anchor so we sample the exact
            // vertical center (far from H.264 top/bottom ringing & chroma subsampling).
            var yTop = y
            while yTop > 1 {
                let rPtr = base.advanced(by: (yTop - 1) * bpr + c0x * 4)
                if !isMagenta(rPtr[2], rPtr[1], rPtr[0]) { break }
                yTop -= 1
            }
            var yBot = y
            while yBot < height - 2 {
                let rPtr = base.advanced(by: (yBot + 1) * bpr + c0x * 4)
                if !isMagenta(rPtr[2], rPtr[1], rPtr[0]) { break }
                yBot += 1
            }
            let yCenter = (yTop + yBot) / 2
            let candidateYs = [yCenter, min(yBot, yTop + 3), max(yTop, yBot - 3)]
            for cy in candidateYs {
                let candidate = BarcodeBox(xStart: leftMagStart, xEnd: rightMagEnd, yMid: cy)
                if decodeBarcode(base: base, width: width, height: height, bpr: bpr, box: candidate) != nil {
                    // Prefer wider span + taller bar
                    let score = (rightMagEnd - leftMagStart) * max(1, (yBot - yTop + 1))
                    if score > bestScore {
                        bestScore = score
                        bestBox = candidate
                    }
                    break
                }
            }
        }
    }
    return bestBox
}

func decodeBarcode(
    base: UnsafePointer<UInt8>,
    width: Int,
    height: Int,
    bpr: Int,
    box: BarcodeBox
) -> (frameSeq: Int, hostMs12: Int)? {
    let span = Double(box.xEnd - box.xStart + 1)
    let cellW = span / 36.0
    if cellW < 2.5 { return nil }

    var lumas = [Double](repeating: 0.0, count: 32)
    // Sample a vertical strip at the exact horizontal cell center (dx = 0) so
    // narrow low-bitrate H.264 cells never bleed across adjacent bit boundaries.
    for i in 0..<32 {
        let cx = min(width - 1, max(0, box.xStart + Int(round((Double(i + 2) + 0.5) * cellW))))
        var sum = 0.0
        var cnt = 0
        for dy in -2...2 {
            let yy = min(height - 1, max(0, box.yMid + dy))
            sum += pixelLuma(base, bpr, cx, yy)
            cnt += 1
        }
        lumas[i] = sum / Double(max(1, cnt))
    }

    // Adaptive threshold from full barcode dynamic range (more resilient than
    // preamble-only when low-bitrate H.264 attenuates alternating 1,0,1,0 bars).
    let hi = (lumas[0] + lumas[2]) * 0.5
    let lo = (lumas[1] + lumas[3]) * 0.5
    if hi - lo < 35.0 {
        return nil
    }
    let minLuma = lumas.min() ?? lo
    let maxLuma = lumas.max() ?? hi
    let thresh = ((minLuma + maxLuma) * 0.5 + (hi + lo) * 0.5) * 0.5

    var bits = [Int](repeating: 0, count: 32)
    for i in 0..<32 {
        bits[i] = lumas[i] >= thresh ? 1 : 0
    }

    // Verify preamble 1,0,1,0
    if bits[0] != 1 || bits[1] != 0 || bits[2] != 1 || bits[3] != 0 {
        return nil
    }

    var frameSeq = 0
    for i in 0..<12 {
        frameSeq = (frameSeq << 1) | bits[4 + i]
    }
    var hostMs12 = 0
    for i in 0..<12 {
        hostMs12 = (hostMs12 << 1) | bits[16 + i]
    }
    var csum = 0
    for i in 0..<4 {
        csum = (csum << 1) | bits[28 + i]
    }

    let payload24 = (frameSeq << 12) | hostMs12
    var expected = 0
    for shift in stride(from: 20, through: 0, by: -4) {
        expected ^= (payload24 >> shift) & 0xF
    }
    if csum != expected {
        return nil
    }
    return (frameSeq, hostMs12)
}

func percentile(_ sorted: [Double], _ p: Double) -> Double {
    guard !sorted.isEmpty else { return 0.0 }
    let idx = min(sorted.count - 1, max(0, Int(round((Double(sorted.count - 1)) * p))))
    return sorted[idx]
}

func emitAndExit(_ summary: VideoSummary, code: Int32) -> Never {
    let enc = JSONEncoder()
    enc.outputFormatting = [.prettyPrinted, .sortedKeys]
    if let data = try? enc.encode(summary), let str = String(data: data, encoding: .utf8) {
        print(str)
    }
    exit(code)
}

// ── Main ──
let args = CommandLine.arguments
if args.count < 2 {
    fputs("Usage: decode_video <input.mp4> [--max-samples N]\n", stderr)
    exit(2)
}
let inputPath = args[1]
var maxSamples = 2000
if let idx = args.firstIndex(of: "--max-samples"), idx + 1 < args.count, let v = Int(args[idx + 1]) {
    maxSamples = max(10, v)
}

let url = URL(fileURLWithPath: inputPath)
if inputPath.lowercased().hasSuffix(".png") {
    guard let src = CGImageSourceCreateWithURL(url as CFURL, nil),
          let cg = CGImageSourceCreateImageAtIndex(src, 0, nil) else {
        emitAndExit(
            VideoSummary(
                ok: false, inputPath: inputPath, width: 0, height: 0, durationMs: 0,
                totalVideoFrames: 0, decodedFrames: 0, decodeSuccessRate: 0,
                uniqueSeqFrames: 0, effectiveFps: 0, interUpdateP50Ms: 0, interUpdateP95Ms: 0,
                maxFreezeMs: 0, freezeCountOver100ms: 0, freezeCountOver250ms: 0,
                freezeCountOver500ms: 0, barcodeBox: nil, samples: [],
                error: "Failed to load PNG"
            ),
            code: 1
        )
    }
    let w = cg.width, h = cg.height, bpr = w * 4
    var raw = [UInt8](repeating: 0, count: bpr * h)
    let cs = CGColorSpaceCreateDeviceRGB()
    let bi = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
    _ = raw.withUnsafeMutableBytes { ptr -> Bool in
        guard let base = ptr.baseAddress,
              let ctx = CGContext(data: base, width: w, height: h, bitsPerComponent: 8, bytesPerRow: bpr, space: cs, bitmapInfo: bi)
        else { return false }
        ctx.draw(cg, in: CGRect(x: 0, y: 0, width: w, height: h))
        return true
    }
    var boxArr: [Int]? = nil
    var samples: [DecodedSample] = []
    raw.withUnsafeBufferPointer { buf in
        if let base = buf.baseAddress,
           let box = locateBarcode(base: base, width: w, height: h, bpr: bpr),
           let d = decodeBarcode(base: base, width: w, height: h, bpr: bpr, box: box) {
            boxArr = [box.xStart, box.xEnd, box.yMid]
            samples.append(DecodedSample(videoFrame: 1, ptsMs: 0.0, frameSeq: d.frameSeq, hostMs12: d.hostMs12))
        }
    }
    emitAndExit(
        VideoSummary(
            ok: true, inputPath: inputPath, width: w, height: h, durationMs: 0,
            totalVideoFrames: 1, decodedFrames: samples.count, decodeSuccessRate: samples.isEmpty ? 0.0 : 1.0,
            uniqueSeqFrames: samples.count, effectiveFps: 0.0, interUpdateP50Ms: 0, interUpdateP95Ms: 0,
            maxFreezeMs: 0, freezeCountOver100ms: 0, freezeCountOver250ms: 0,
            freezeCountOver500ms: 0, barcodeBox: boxArr, samples: samples, error: nil
        ),
        code: 0
    )
}

let asset = AVURLAsset(url: url)
guard let track = asset.tracks(withMediaType: .video).first else {
    emitAndExit(
        VideoSummary(
            ok: false, inputPath: inputPath, width: 0, height: 0, durationMs: 0,
            totalVideoFrames: 0, decodedFrames: 0, decodeSuccessRate: 0,
            uniqueSeqFrames: 0, effectiveFps: 0, interUpdateP50Ms: 0, interUpdateP95Ms: 0,
            maxFreezeMs: 0, freezeCountOver100ms: 0, freezeCountOver250ms: 0,
            freezeCountOver500ms: 0, barcodeBox: nil, samples: [],
            error: "No video track found"
        ),
        code: 1
    )
}

let reader: AVAssetReader
do {
    reader = try AVAssetReader(asset: asset)
} catch {
    emitAndExit(
        VideoSummary(
            ok: false, inputPath: inputPath, width: 0, height: 0, durationMs: 0,
            totalVideoFrames: 0, decodedFrames: 0, decodeSuccessRate: 0,
            uniqueSeqFrames: 0, effectiveFps: 0, interUpdateP50Ms: 0, interUpdateP95Ms: 0,
            maxFreezeMs: 0, freezeCountOver100ms: 0, freezeCountOver250ms: 0,
            freezeCountOver500ms: 0, barcodeBox: nil, samples: [],
            error: "AVAssetReader init failed: \(error)"
        ),
        code: 1
    )
}

let outputSettings: [String: Any] = [
    kCVPixelBufferPixelFormatTypeKey as String: Int(kCVPixelFormatType_32BGRA)
]
let trackOutput = AVAssetReaderTrackOutput(track: track, outputSettings: outputSettings)
trackOutput.alwaysCopiesSampleData = false
reader.add(trackOutput)
guard reader.startReading() else {
    emitAndExit(
        VideoSummary(
            ok: false, inputPath: inputPath, width: 0, height: 0, durationMs: 0,
            totalVideoFrames: 0, decodedFrames: 0, decodeSuccessRate: 0,
            uniqueSeqFrames: 0, effectiveFps: 0, interUpdateP50Ms: 0, interUpdateP95Ms: 0,
            maxFreezeMs: 0, freezeCountOver100ms: 0, freezeCountOver250ms: 0,
            freezeCountOver500ms: 0, barcodeBox: nil, samples: [],
            error: "AVAssetReader failed to start: \(String(describing: reader.error))"
        ),
        code: 1
    )
}

var totalFrames = 0
var decodedFrames = 0
var vidW = 0
var vidH = 0
var firstPtsMs: Double? = nil
var lastPtsMs: Double = 0
var cachedBox: BarcodeBox? = nil
var allSamples: [DecodedSample] = []

while let sbuf = trackOutput.copyNextSampleBuffer() {
    totalFrames += 1
    let pts = CMSampleBufferGetPresentationTimeStamp(sbuf)
    let ptsMs = CMTimeGetSeconds(pts) * 1000.0
    if firstPtsMs == nil { firstPtsMs = ptsMs }
    lastPtsMs = ptsMs

    guard let imgBuf = CMSampleBufferGetImageBuffer(sbuf) else { continue }
    CVPixelBufferLockBaseAddress(imgBuf, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(imgBuf, .readOnly) }

    vidW = CVPixelBufferGetWidth(imgBuf)
    vidH = CVPixelBufferGetHeight(imgBuf)
    let bpr = CVPixelBufferGetBytesPerRow(imgBuf)
    guard let rawPtr = CVPixelBufferGetBaseAddress(imgBuf) else { continue }
    let base = rawPtr.assumingMemoryBound(to: UInt8.self)

    var decoded: (frameSeq: Int, hostMs12: Int)? = nil
    if let box = cachedBox {
        for dy in [0, -4, 4, -6, 6] {
            let probe = BarcodeBox(xStart: box.xStart, xEnd: box.xEnd, yMid: min(vidH - 2, max(1, box.yMid + dy)))
            if let d = decodeBarcode(base: base, width: vidW, height: vidH, bpr: bpr, box: probe) {
                decoded = d
                break
            }
        }
    }
    if decoded == nil && (cachedBox == nil || totalFrames % 10 == 1) {
        if let newBox = locateBarcode(base: base, width: vidW, height: vidH, bpr: bpr) {
            cachedBox = newBox
            decoded = decodeBarcode(base: base, width: vidW, height: vidH, bpr: bpr, box: newBox)
        }
    }

    if let d = decoded {
        decodedFrames += 1
        allSamples.append(
            DecodedSample(
                videoFrame: totalFrames,
                ptsMs: (ptsMs * 100.0).rounded() / 100.0,
                frameSeq: d.frameSeq,
                hostMs12: d.hostMs12
            )
        )
    }
}

// Fallback for 1-frame Android screenrecord MP4s whose duration==0 causes AVAssetReader to yield 0 samples.
if totalFrames == 0 {
    let gen = AVAssetImageGenerator(asset: asset)
    gen.appliesPreferredTrackTransform = true
    if let cg = try? gen.copyCGImage(at: .zero, actualTime: nil) {
        vidW = cg.width
        vidH = cg.height
        let bpr = vidW * 4
        var raw = [UInt8](repeating: 0, count: bpr * vidH)
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        let bitmapInfo = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
        let okCtx = raw.withUnsafeMutableBytes { ptr -> Bool in
            guard let base = ptr.baseAddress,
                  let ctx = CGContext(data: base, width: vidW, height: vidH, bitsPerComponent: 8, bytesPerRow: bpr, space: colorSpace, bitmapInfo: bitmapInfo)
            else { return false }
            ctx.draw(cg, in: CGRect(x: 0, y: 0, width: vidW, height: vidH))
            return true
        }
        if okCtx {
            totalFrames = 1
            raw.withUnsafeBufferPointer { buf in
                if let base = buf.baseAddress,
                   let box = locateBarcode(base: base, width: vidW, height: vidH, bpr: bpr),
                   let d = decodeBarcode(base: base, width: vidW, height: vidH, bpr: bpr, box: box) {
                    cachedBox = box
                    decodedFrames = 1
                    allSamples.append(DecodedSample(videoFrame: 1, ptsMs: 0.0, frameSeq: d.frameSeq, hostMs12: d.hostMs12))
                }
            }
        }
    }
}

let durationMs = max(0.0, lastPtsMs - (firstPtsMs ?? 0.0))

// Compute true frame update transitions (distinct frameSeq)
var uniqueCount = 0
var lastSeq: Int? = nil
var lastChangePts: Double? = nil
var interUpdateGaps: [Double] = []
var freeze100 = 0
var freeze250 = 0
var freeze500 = 0
var maxFreeze = 0.0

for s in allSamples {
    if lastSeq == nil || s.frameSeq != lastSeq! {
        uniqueCount += 1
        if let prevPts = lastChangePts {
            let gap = max(0.0, s.ptsMs - prevPts)
            interUpdateGaps.append(gap)
            if gap > maxFreeze { maxFreeze = gap }
            if gap >= 100.0 { freeze100 += 1 }
            if gap >= 250.0 { freeze250 += 1 }
            if gap >= 500.0 { freeze500 += 1 }
        }
        lastSeq = s.frameSeq
        lastChangePts = s.ptsMs
    }
}

let sortedGaps = interUpdateGaps.sorted()
let effDurationS = allSamples.count >= 2
    ? max(0.001, (allSamples.last!.ptsMs - allSamples.first!.ptsMs) / 1000.0)
    : max(0.001, durationMs / 1000.0)
let effectiveFps = Double(max(0, uniqueCount - 1)) / effDurationS

// Downsample output samples array if huge
var outSamples = allSamples
if allSamples.count > maxSamples {
    let strideVal = Double(allSamples.count) / Double(maxSamples)
    outSamples = (0..<maxSamples).map { i in
        allSamples[min(allSamples.count - 1, Int(Double(i) * strideVal))]
    }
}

let boxArr = cachedBox.map { [$0.xStart, $0.xEnd, $0.yMid] }
let summary = VideoSummary(
    ok: true,
    inputPath: inputPath,
    width: vidW,
    height: vidH,
    durationMs: (durationMs * 10.0).rounded() / 10.0,
    totalVideoFrames: totalFrames,
    decodedFrames: decodedFrames,
    decodeSuccessRate: totalFrames > 0 ? ((Double(decodedFrames) / Double(totalFrames)) * 1000.0).rounded() / 1000.0 : 0.0,
    uniqueSeqFrames: uniqueCount,
    effectiveFps: (effectiveFps * 100.0).rounded() / 100.0,
    interUpdateP50Ms: (percentile(sortedGaps, 0.50) * 10.0).rounded() / 10.0,
    interUpdateP95Ms: (percentile(sortedGaps, 0.95) * 10.0).rounded() / 10.0,
    maxFreezeMs: (maxFreeze * 10.0).rounded() / 10.0,
    freezeCountOver100ms: freeze100,
    freezeCountOver250ms: freeze250,
    freezeCountOver500ms: freeze500,
    barcodeBox: boxArr,
    samples: outSamples,
    error: nil
)
emitAndExit(summary, code: 0)
