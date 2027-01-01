import Foundation
import AppKit
import CoreGraphics
import CoreImage
import CoreVideo
import ImageIO

#if canImport(ScreenCaptureKit) && canImport(Vision) && compiler(>=5.9)
import ScreenCaptureKit
import Vision

@available(macOS 14.0, *)
final class ScreenTapHub: NSObject, SCStreamOutput, SCStreamDelegate {
  private struct Frame {
    let pixelBuffer: CVPixelBuffer
    let ptsUs: UInt64
    let frameSeq: UInt64
    let logicalW: Int
    let logicalH: Int
    let dirtyRatio: Double
  }

  static let shared = ScreenTapHub()
  private let lock = NSLock()
  private let captureQueue = DispatchQueue(label: "multicc.skydive.capture")
  private let imageContext = CIContext()
  private var frames: [Frame] = []
  private var frameSeq: UInt64 = 0
  private var lastGrid: [Double]?
  private var lastLiveCapturePtsUs: UInt64 = 0
  private var leases: [String: Date] = [:]
  private var lastReadSeq: [String: UInt64] = [:]
  private var dedicatedStream: SCStream?
  private var cleanupTimer: DispatchSourceTimer?

  private override init() {
    super.init()
    let timer = DispatchSource.makeTimerSource(queue: captureQueue)
    timer.schedule(deadline: .now() + 0.5, repeating: 0.5)
    timer.setEventHandler { [weak self] in self?.expireLeases() }
    timer.resume()
    cleanupTimer = timer
  }

  func onLiveFrame(_ pixelBuffer: CVPixelBuffer, ptsUs: UInt64, logicalW: Int, logicalH: Int,
                   requireLease: Bool = true) {
    if requireLease {
      lock.lock()
      let now = Date()
      leases = leases.filter { $0.value > now }
      if leases.isEmpty {
        lock.unlock()
        return
      }
      if lastLiveCapturePtsUs != 0 && ptsUs >= lastLiveCapturePtsUs && ptsUs - lastLiveCapturePtsUs < 250_000 {
        lock.unlock()
        return
      }
      lastLiveCapturePtsUs = ptsUs
      lock.unlock()
    }
    append(pixelBuffer, ptsUs: ptsUs, logicalW: logicalW, logicalH: logicalH)
  }

  var bufferedFrameCount: Int {
    lock.lock(); defer { lock.unlock() }
    return frames.count
  }

  func retainedBufferIdentity(ptsUs: UInt64) -> ObjectIdentifier? {
    lock.lock(); defer { lock.unlock() }
    guard let frame = frames.first(where: { $0.ptsUs == ptsUs }) else { return nil }
    return ObjectIdentifier(frame.pixelBuffer)
  }

  func clearRingForSelfTest() {
    lock.lock()
    frames.removeAll()
    lastGrid = nil
    lastLiveCapturePtsUs = 0
    lastReadSeq.removeAll()
    lock.unlock()
  }

  func handle(_ req: [String: Any]) -> [String: Any] {
    switch req["op"] as? String {
    case "tap-acquire": return acquire(req)
    case "tap-release": return release(req)
    case "frame-tap": return frameTap(req)
    case "ocr": return ocr(req)
    default: return ["ok": false, "error": "unknown visual op"]
    }
  }

  private func acquire(_ req: [String: Any]) -> [String: Any] {
    guard let session = cleanSession(req["session"]) else {
      return ["ok": false, "error": "session is required"]
    }
    let ttl = max(1000, min(120_000, intExact(req["ttlMs"]) ?? 30_000))
    let shared = H264Screen.shared.isRunning
    lock.lock()
    leases[session] = Date().addingTimeInterval(Double(ttl) / 1000.0)
    let hasDedicated = dedicatedStream != nil
    lock.unlock()
    if !shared && !hasDedicated {
      guard startDedicated() else {
        lock.lock(); leases.removeValue(forKey: session); lock.unlock()
        return ["ok": false, "error": "could not start low-frame-rate screen capture"]
      }
    }
    return ["ok": true, "mode": shared ? "shared-live" : "dedicated-lowfps", "ttlMs": ttl]
  }

  private func release(_ req: [String: Any]) -> [String: Any] {
    guard let session = cleanSession(req["session"]) else {
      return ["ok": false, "error": "session is required"]
    }
    lock.lock()
    leases.removeValue(forKey: session)
    let empty = leases.isEmpty
    if empty {
      frames.removeAll()
      lastGrid = nil
      lastLiveCapturePtsUs = 0
    }
    lock.unlock()
    if empty { stopDedicated() }
    return ["ok": true]
  }

  private func expireLeases() {
    lock.lock()
    let now = Date()
    leases = leases.filter { $0.value > now }
    let empty = leases.isEmpty
    if empty {
      frames.removeAll()
      lastGrid = nil
      lastLiveCapturePtsUs = 0
    }
    lock.unlock()
    if empty { stopDedicated() }
  }

  private func cleanSession(_ raw: Any?) -> String? {
    guard let rawValue = raw as? String else { return nil }
    let value = String(rawValue.trimmingCharacters(in: .whitespacesAndNewlines).prefix(128))
    return value.isEmpty ? nil : value
  }

  private func startDedicated() -> Bool {
    captureQueue.sync {
      lock.lock()
      if dedicatedStream != nil { lock.unlock(); return true }
      lock.unlock()

      let sem = DispatchSemaphore(value: 0)
      var content: SCShareableContent?
      SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { value, _ in
        content = value
        sem.signal()
      }
      guard sem.wait(timeout: .now() + 5) == .success,
            let display = content?.displays.first(where: { $0.displayID == CGMainDisplayID() }) ?? content?.displays.first else {
        return false
      }
      let overlayNumber = Thread.isMainThread
        ? intentOverlay.overlayWindowNumber
        : DispatchQueue.main.sync { intentOverlay.overlayWindowNumber }
      let excluded = content?.windows.filter { window in
        guard let overlayNumber else { return false }
        return Int(window.windowID) == overlayNumber
      } ?? []
      let width = max(2, Int(display.width)) & ~1
      let height = max(2, Int(display.height)) & ~1
      let config = SCStreamConfiguration()
      config.showsCursor = true
      config.width = width
      config.height = height
      config.minimumFrameInterval = CMTime(value: 1, timescale: 4)
      config.queueDepth = 4
      config.pixelFormat = kCVPixelFormatType_32BGRA
      let stream = SCStream(filter: SCContentFilter(display: display, excludingWindows: excluded),
                            configuration: config, delegate: self)
      do { try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: captureQueue) }
      catch { return false }
      let started = DispatchSemaphore(value: 0)
      var failed = false
      stream.startCapture { error in
        failed = error != nil
        started.signal()
      }
      guard started.wait(timeout: .now() + 5) == .success, !failed else { return false }
      lock.lock(); dedicatedStream = stream; lock.unlock()
      return true
    }
  }

  private func stopDedicated() {
    captureQueue.async { [weak self] in
      guard let self else { return }
      self.lock.lock(); let stream = self.dedicatedStream; self.dedicatedStream = nil; self.lock.unlock()
      guard let stream else { return }
      let sem = DispatchSemaphore(value: 0)
      stream.stopCapture { _ in sem.signal() }
      _ = sem.wait(timeout: .now() + 2)
    }
  }

  func stream(_ stream: SCStream, didStopWithError error: Error) {
    lock.lock()
    if dedicatedStream === stream { dedicatedStream = nil }
    lock.unlock()
    log("skydive capture stopped: \(error.localizedDescription)")
  }

  func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
    guard type == .screen else { return }
    let status = (CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[AnyHashable: Any]])?.first?[SCStreamFrameInfo.status] as? NSNumber
    guard (status?.intValue ?? SCFrameStatus.complete.rawValue) == SCFrameStatus.complete.rawValue,
          let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
    let ptsUs = UInt64(max(0, CMTimeGetSeconds(CMClockGetTime(CMClockGetHostTimeClock())) * 1_000_000))
    append(pixelBuffer, ptsUs: ptsUs, logicalW: CVPixelBufferGetWidth(pixelBuffer), logicalH: CVPixelBufferGetHeight(pixelBuffer))
  }

  private func clonePixelBuffer(_ source: CVPixelBuffer) -> CVPixelBuffer? {
    CVPixelBufferLockBaseAddress(source, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(source, .readOnly) }
    let width = CVPixelBufferGetWidth(source)
    let height = CVPixelBufferGetHeight(source)
    let format = CVPixelBufferGetPixelFormatType(source)
    guard width > 0, height > 0 else { return nil }
    var copy: CVPixelBuffer?
    guard CVPixelBufferCreate(kCFAllocatorDefault, width, height, format, nil, &copy) == kCVReturnSuccess,
          let copy else { return nil }
    CVPixelBufferLockBaseAddress(copy, [])
    defer { CVPixelBufferUnlockBaseAddress(copy, []) }
    if CVPixelBufferIsPlanar(source) {
      let planes = CVPixelBufferGetPlaneCount(source)
      for plane in 0..<planes {
        guard let srcBase = CVPixelBufferGetBaseAddressOfPlane(source, plane),
              let dstBase = CVPixelBufferGetBaseAddressOfPlane(copy, plane) else { return nil }
        let srcRowBytes = CVPixelBufferGetBytesPerRowOfPlane(source, plane)
        let dstRowBytes = CVPixelBufferGetBytesPerRowOfPlane(copy, plane)
        let copyBytes = min(srcRowBytes, dstRowBytes)
        let planeHeight = CVPixelBufferGetHeightOfPlane(source, plane)
        guard copyBytes > 0, planeHeight > 0 else { continue }
        for y in 0..<planeHeight {
          memcpy(dstBase.advanced(by: y * dstRowBytes), srcBase.advanced(by: y * srcRowBytes), copyBytes)
        }
      }
    } else {
      guard let srcBase = CVPixelBufferGetBaseAddress(source),
            let dstBase = CVPixelBufferGetBaseAddress(copy) else { return nil }
      let srcRowBytes = CVPixelBufferGetBytesPerRow(source)
      let dstRowBytes = CVPixelBufferGetBytesPerRow(copy)
      let copyBytes = min(srcRowBytes, dstRowBytes)
      guard copyBytes > 0 else { return nil }
      for y in 0..<height {
        memcpy(dstBase.advanced(by: y * dstRowBytes), srcBase.advanced(by: y * srcRowBytes), copyBytes)
      }
    }
    return copy
  }

  private func append(_ pixelBuffer: CVPixelBuffer, ptsUs: UInt64, logicalW: Int, logicalH: Int) {
    let grid = luminanceGrid(pixelBuffer)
    guard let copied = clonePixelBuffer(pixelBuffer) else { return }
    lock.lock()
    let dirty: Double
    if let previous = lastGrid, previous.count == grid.count {
      dirty = Double(zip(previous, grid).filter { abs($0.0 - $0.1) > 0.035 }.count) / Double(grid.count)
    } else {
      dirty = 1.0
    }
    lastGrid = grid
    frameSeq &+= 1
    frames.append(Frame(pixelBuffer: copied, ptsUs: ptsUs, frameSeq: frameSeq,
                        logicalW: max(1, logicalW), logicalH: max(1, logicalH), dirtyRatio: dirty))
    if frames.count > 8 { frames.removeFirst(frames.count - 8) }
    lock.unlock()
  }

  private func luminanceGrid(_ pixelBuffer: CVPixelBuffer) -> [Double] {
    var values = [Double](repeating: 0, count: 32 * 32)
    CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }
    let width = max(1, CVPixelBufferGetWidth(pixelBuffer))
    let height = max(1, CVPixelBufferGetHeight(pixelBuffer))
    let planar = CVPixelBufferIsPlanar(pixelBuffer)
    let base = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 0) ?? CVPixelBufferGetBaseAddress(pixelBuffer)
    let rowBytes = CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 0)
    guard let base else { return values }
    for row in 0..<32 {
      let y = min(height - 1, row * height / 32)
      for col in 0..<32 {
        let x = min(width - 1, col * width / 32)
        let value: Double
        if planar {
          value = Double(base.load(fromByteOffset: y * rowBytes + x, as: UInt8.self)) / 255.0
        } else {
          let pixel = base.load(fromByteOffset: y * rowBytes + x * 4, as: UInt32.self)
          let b = Double(pixel & 0xff), g = Double((pixel >> 8) & 0xff), r = Double((pixel >> 16) & 0xff)
          value = (0.114 * b + 0.587 * g + 0.299 * r) / 255.0
        }
        values[row * 32 + col] = value
      }
    }
    return values
  }

  private func selectedFrame(targetPtsUs: UInt64?) -> Frame? {
    lock.lock(); defer { lock.unlock() }
    guard !frames.isEmpty else { return nil }
    if let targetPtsUs {
      return frames.min { abs($0.ptsUs.distance(to: targetPtsUs)) < abs($1.ptsUs.distance(to: targetPtsUs)) }
    }
    return frames.last
  }

  private func immediateCapture() -> (CGImage, Int, Int, UInt64)? {
    let sem = DispatchSemaphore(value: 0)
    var content: SCShareableContent?
    SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { value, _ in
      content = value
      sem.signal()
    }
    guard sem.wait(timeout: .now() + 5) == .success,
          let display = content?.displays.first(where: { $0.displayID == CGMainDisplayID() }) ?? content?.displays.first else { return nil }
    let overlayNumber = Thread.isMainThread
      ? intentOverlay.overlayWindowNumber
      : DispatchQueue.main.sync { intentOverlay.overlayWindowNumber }
    let excluded = content?.windows.filter { window in
      guard let overlayNumber else { return false }
      return Int(window.windowID) == overlayNumber
    } ?? []
    let width = max(2, Int(display.width))
    let height = max(2, Int(display.height))
    let config = SCStreamConfiguration()
    config.showsCursor = true
    config.width = width
    config.height = height
    config.pixelFormat = kCVPixelFormatType_32BGRA
    let filter = SCContentFilter(display: display, excludingWindows: excluded)
    var image: CGImage?
    SCScreenshotManager.captureImage(contentFilter: filter, configuration: config) { value, _ in
      image = value
      sem.signal()
    }
    guard sem.wait(timeout: .now() + 10) == .success, let image else { return nil }
    return (image, width, height, UInt64(max(0, CMTimeGetSeconds(CMClockGetTime(CMClockGetHostTimeClock())) * 1_000_000)))
  }

  private func image(for pixelBuffer: CVPixelBuffer) -> CGImage? {
    let image = CIImage(cvPixelBuffer: pixelBuffer)
    return imageContext.createCGImage(image, from: image.extent)
  }

  private func parsedRect(_ raw: Any?, width: Int, height: Int) -> CGRect? {
    guard let raw, let values = raw as? [Any], values.count == 4,
          let x = num(values[0]), let y = num(values[1]), let w = num(values[2]), let h = num(values[3]),
          x.isFinite, y.isFinite, w.isFinite, h.isFinite, w > 0, h > 0 else { return nil }
    let bounds = CGRect(x: 0, y: 0, width: width, height: height)
    let rect = CGRect(x: x, y: y, width: w, height: h).intersection(bounds)
    return rect.isNull || rect.width < 1 || rect.height < 1 ? nil : rect
  }

  private func cropped(_ image: CGImage, logicalRect: CGRect, logicalW: Int, logicalH: Int) -> CGImage? {
    let sx = CGFloat(image.width) / CGFloat(max(1, logicalW))
    let sy = CGFloat(image.height) / CGFloat(max(1, logicalH))
    let pixelRect = CGRect(x: logicalRect.minX * sx, y: logicalRect.minY * sy,
                           width: logicalRect.width * sx, height: logicalRect.height * sy)
      .intersection(CGRect(x: 0, y: 0, width: image.width, height: image.height))
    return image.cropping(to: pixelRect.integral)
  }

  private func jpeg(_ image: CGImage, quality: Double) -> Data? {
    let data = NSMutableData()
    guard let destination = CGImageDestinationCreateWithData(data, "public.jpeg" as CFString, 1, nil) else { return nil }
    CGImageDestinationAddImage(destination, image,
                               [kCGImageDestinationLossyCompressionQuality as String: NSNumber(value: quality)] as CFDictionary)
    return CGImageDestinationFinalize(destination) ? data as Data : nil
  }

  private func imagePayload(_ image: CGImage, logicalRect: CGRect, logicalW: Int, logicalH: Int,
                            quality: Double, maxDimension: Int) -> (Data, Int, Int)? {
    var output = image
    if max(output.width, output.height) > maxDimension {
      let scale = CGFloat(maxDimension) / CGFloat(max(output.width, output.height))
      if let scaled = scaleCGImage(output, targetWidth: max(1, Int((CGFloat(output.width) * scale).rounded())),
                                   targetHeight: max(1, Int((CGFloat(output.height) * scale).rounded()))) {
        output = scaled
      }
    }
    guard let data = jpeg(output, quality: quality) else { return nil }
    return (data, output.width, output.height)
  }

  private func frontAppInfo() -> [String: Any] {
    guard let app = NSWorkspace.shared.frontmostApplication else { return [:] }
    var result: [String: Any] = ["frontApp": app.localizedName ?? "", "frontPid": Int(app.processIdentifier)]
    if let bundle = app.bundleIdentifier { result["frontBundle"] = bundle }
    return result
  }

  private func frameTap(_ req: [String: Any]) -> [String: Any] {
    let session = (req["session"] as? String) ?? "anonymous"
    let target = uint64Exact(req["targetPtsUs"])
    let minDirty = max(0, min(1, num(req["minDirtyRatio"]) ?? 0.005))
    let maxDimension = max(1, min(8192, intExact(req["maxDimension"]) ?? 1280))
    let quality = max(0.1, min(1.0, num(req["quality"]) ?? 0.72))
    var logicalW = 0
    var logicalH = 0
    var dirtyRatio = 1.0
    var ptsUs: UInt64 = 0
    var frameNumber: UInt64 = 0
    var image: CGImage?
    if let frame = selectedFrame(targetPtsUs: target) {
      logicalW = frame.logicalW; logicalH = frame.logicalH; dirtyRatio = frame.dirtyRatio
      ptsUs = frame.ptsUs; frameNumber = frame.frameSeq; image = self.image(for: frame.pixelBuffer)
    } else if let fallback = immediateCapture() {
      image = fallback.0; logicalW = fallback.1; logicalH = fallback.2; ptsUs = fallback.3
      frameNumber = 0
    } else {
      return ["ok": false, "error": "screen capture unavailable"]
    }
    guard let image else { return ["ok": false, "error": "could not convert frame"] }
    let last = lastReadSeq[session]
    lastReadSeq[session] = frameNumber
    if frameNumber != 0, last != nil, dirtyRatio < minDirty {
      return ["ok": true, "unchanged": true, "frameSeq": Int(frameNumber), "ptsUs": Int(ptsUs),
              "logicalSize": [logicalW, logicalH], "dirtyRatio": dirtyRatio]
    }
    let logicalRect = parsedRect(req["rect"], width: logicalW, height: logicalH)
      ?? CGRect(x: 0, y: 0, width: logicalW, height: logicalH)
    guard let cropped = cropped(image, logicalRect: logicalRect, logicalW: logicalW, logicalH: logicalH),
          let payload = imagePayload(cropped, logicalRect: logicalRect, logicalW: logicalW, logicalH: logicalH,
                                     quality: quality, maxDimension: maxDimension) else {
      return ["ok": false, "error": "could not encode frame"]
    }
    var response: [String: Any] = [
      "ok": true, "unchanged": false, "frameSeq": Int(frameNumber), "ptsUs": Int(ptsUs),
      "logicalSize": [logicalW, logicalH],
      "cropRect": [logicalRect.minX, logicalRect.minY, logicalRect.width, logicalRect.height],
      "imageSize": [payload.1, payload.2], "dirtyRatio": dirtyRatio,
      "jpegBase64": payload.0.base64EncodedString(),
    ]
    response.merge(frontAppInfo()) { current, _ in current }
    return response
  }

  private func ocr(_ req: [String: Any]) -> [String: Any] {
    let started = Date()
    let target = uint64Exact(req["targetPtsUs"])
    let selected = selectedFrame(targetPtsUs: target)
    var logicalW = 0
    var logicalH = 0
    var ptsUs: UInt64 = 0
    var image: CGImage?
    if let selected {
      logicalW = selected.logicalW; logicalH = selected.logicalH; ptsUs = selected.ptsUs
      image = self.image(for: selected.pixelBuffer)
    } else if let fallback = immediateCapture() {
      image = fallback.0; logicalW = fallback.1; logicalH = fallback.2; ptsUs = fallback.3
    } else {
      return ["ok": false, "error": "screen capture unavailable"]
    }
    guard let image else { return ["ok": false, "error": "could not convert frame"] }
    let logicalRect = parsedRect(req["rect"], width: logicalW, height: logicalH)
      ?? CGRect(x: 0, y: 0, width: logicalW, height: logicalH)
    guard let cropped = cropped(image, logicalRect: logicalRect, logicalW: logicalW, logicalH: logicalH) else {
      return ["ok": false, "error": "invalid crop rect"]
    }
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.usesLanguageCorrection = false
    request.recognitionLanguages = ["zh-Hans", "zh-Hant", "en-US"]
    do {
      try VNImageRequestHandler(cgImage: cropped, options: [:]).perform([request])
    } catch {
      return ["ok": false, "error": "OCR failed: \(error.localizedDescription)"]
    }
    let query = ((req["query"] as? String) ?? "").lowercased()
    let compactQuery = query.filter { !$0.isWhitespace }
    let limit = max(1, min(200, intExact(req["limit"]) ?? 60))
    let observations = request.results ?? []
    var items: [(score: Int, confidence: Float, text: String, box: CGRect)] = []
    for observation in observations {
      guard let candidate = observation.topCandidates(1).first else { continue }
      let text = candidate.string
      let lower = text.lowercased()
      let compact = lower.filter { !$0.isWhitespace }
      var match = 0
      if !compactQuery.isEmpty {
        if compact == compactQuery { match = 3 }
        else if compact.hasPrefix(compactQuery) { match = 2 }
        else if compact.contains(compactQuery) { match = 1 }
        else { continue }
      }
      items.append((match, candidate.confidence, text, observation.boundingBox))
    }
    items.sort { left, right in
      if left.score != right.score { return left.score > right.score }
      return left.confidence > right.confidence
    }
    let result = items.prefix(limit).enumerated().map { index, item -> [String: Any] in
      let box = item.box
      let x = logicalRect.minX + box.minX * logicalRect.width
      let y = logicalRect.minY + (1 - box.maxY) * logicalRect.height
      let width = box.width * logicalRect.width
      let height = box.height * logicalRect.height
      return ["id": "ocr_\(index + 1)", "text": item.text, "confidence": Double(item.confidence),
              "frame": [x, y, width, height], "center": [x + width / 2, y + height / 2]]
    }
    var response: [String: Any] = [
      "ok": true, "ptsUs": Int(ptsUs),
      "elapsedMs": Int((Date().timeIntervalSince(started) * 1000).rounded()),
      "logicalSize": [logicalW, logicalH],
      "cropRect": [logicalRect.minX, logicalRect.minY, logicalRect.width, logicalRect.height],
      "items": Array(result),
    ]
    response.merge(frontAppInfo()) { current, _ in current }
    return response
  }
}

func handleVision(_ req: [String: Any]) -> [String: Any] {
  if #available(macOS 14.0, *) { return ScreenTapHub.shared.handle(req) }
  return ["ok": false, "error": "Skydive visual capture requires macOS 14 or newer"]
}

@available(macOS 14.0, *)
private func skydiveOCRConfigurationOK() -> Bool {
  let request = VNRecognizeTextRequest()
  request.recognitionLevel = .accurate
  request.usesLanguageCorrection = false
  request.recognitionLanguages = ["zh-Hans", "zh-Hant", "en-US"]
  return request.recognitionLevel == .accurate && !request.usesLanguageCorrection
    && request.recognitionLanguages == ["zh-Hans", "zh-Hant", "en-US"]
}

@available(macOS 14.0, *)
private func skydiveSyntheticOCR() -> Bool {
  let width = 640
  let height = 160
  guard let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8,
                               bytesPerRow: width * 4, space: CGColorSpaceCreateDeviceRGB(),
                               bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
  context.setFillColor(NSColor.white.cgColor)
  context.fill(CGRect(x: 0, y: 0, width: width, height: height))
  let text = NSAttributedString(string: "文件传输助手  Send", attributes: [
    .font: NSFont.systemFont(ofSize: 42), .foregroundColor: NSColor.black,
  ])
  text.draw(at: CGPoint(x: 20, y: 55))
  guard let image = context.makeImage() else { return false }
  let request = VNRecognizeTextRequest()
  request.recognitionLevel = .accurate
  request.usesLanguageCorrection = false
  request.recognitionLanguages = ["zh-Hans", "zh-Hant", "en-US"]
  do {
    try VNImageRequestHandler(cgImage: image, options: [:]).perform([request])
    return request.results != nil
  } catch { return false }
}

@available(macOS 14.0, *)
func runSkydiveSelfTests() -> [String: Any] {
  var checks: [[String: Any]] = []
  func record(_ name: String, _ ok: Bool) { checks.append(["name": name, "ok": ok]) }
  record("ocr_request_configuration", skydiveOCRConfigurationOK())
  record("ocr_in_memory_image", skydiveSyntheticOCR())
  let cancelled = handle(["op": "cancel-plan", "planGenId": 17])
  let batch = handle(["op": "batch", "session": "skydive-selftest", "planGenId": 17,
                      "steps": [["op": "wait", "ms": 50]]])
  record("cancel_plan_batch_stop", cancelled["ok"] as? Bool == true
    && batch["stoppedReason"] as? String == "voice-barge-in")
  _ = control.release("skydive-selftest")
  _ = control.hold("skydive-ai", seconds: 30)
  let preempted = control.preemptByRemoteUser()
  record("remote_user_preempt", preempted && control.holderConflict("skydive-ai") == "remote-screen")
  _ = control.release("remote-screen")

  func buffer(_ value: UInt8) -> CVPixelBuffer? {
    var pixelBuffer: CVPixelBuffer?
    guard CVPixelBufferCreate(kCFAllocatorDefault, 64, 64, kCVPixelFormatType_32BGRA, nil, &pixelBuffer) == kCVReturnSuccess,
          let pixelBuffer else { return nil }
    CVPixelBufferLockBaseAddress(pixelBuffer, [])
    if let base = CVPixelBufferGetBaseAddress(pixelBuffer) {
      memset(base, Int32(value), CVPixelBufferGetDataSize(pixelBuffer))
    }
    CVPixelBufferUnlockBaseAddress(pixelBuffer, [])
    return pixelBuffer
  }
  if let first = buffer(0), let second = buffer(255) {
    ScreenTapHub.shared.clearRingForSelfTest()
    ScreenTapHub.shared.onLiveFrame(first, ptsUs: 100, logicalW: 64, logicalH: 64)
    record("idle_live_frame_not_retained", ScreenTapHub.shared.bufferedFrameCount == 0)

    ScreenTapHub.shared.onLiveFrame(first, ptsUs: 100, logicalW: 64, logicalH: 64, requireLease: false)
    ScreenTapHub.shared.onLiveFrame(second, ptsUs: 200, logicalW: 64, logicalH: 64, requireLease: false)
    let matched = handleVision(["op": "frame-tap", "session": "skydive-selftest", "targetPtsUs": 100,
                                "maxDimension": 64])
    record("ring_target_pts_match", matched["ok"] as? Bool == true && (matched["ptsUs"] as? Int) == 100)
    let retainedId = ScreenTapHub.shared.retainedBufferIdentity(ptsUs: 100)
    record("ring_clones_pixel_buffer", retainedId != nil && retainedId != ObjectIdentifier(first))
    ScreenTapHub.shared.clearRingForSelfTest()
  } else {
    record("idle_live_frame_not_retained", false)
    record("ring_target_pts_match", false)
    record("ring_clones_pixel_buffer", false)
  }
  let passed = checks.filter { ($0["ok"] as? Bool) == true }.count
  return ["ok": passed == checks.count, "passed": passed, "total": checks.count, "checks": checks]
}

#else

final class ScreenTapHub {
  static let shared = ScreenTapHub()
  func onLiveFrame(_ pixelBuffer: CVPixelBuffer, ptsUs: UInt64, logicalW: Int, logicalH: Int,
                   requireLease: Bool = true) {}
}

func handleVision(_ req: [String: Any]) -> [String: Any] {
  ["ok": false, "error": "Skydive visual capture is unavailable on this SDK"]
}

func runSkydiveSelfTests() -> [String: Any] {
  ["ok": false, "passed": 0, "total": 1, "checks": [["name": "vision-framework", "ok": false]]]
}

#endif
