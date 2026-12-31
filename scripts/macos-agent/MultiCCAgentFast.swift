// MultiCCAgentFast.swift — Build 15 fast non-realtime optimizations:
//   1. 5.0s TTL SCShareableContent SCDisplay cache (skips 50-100ms cold IPC)
//   2. Generalized PNG/JPEG writer (O_NOFOLLOW / O_EXCL / 0600) + CGImage downscaler
//   3. Native "activate" op (NSWorkspace + AXWindow raise + 20ms focus confirmation)
//   4. Native "wait-stable" op (35ms lightweight AX/window fingerprint settle detector)

import Foundation
import Dispatch
import CoreGraphics
import ApplicationServices
import AppKit
import ImageIO
import Darwin
#if canImport(ScreenCaptureKit)
import ScreenCaptureKit
#endif

// MARK: - SCShareableContent Display Cache (5.0s TTL)

private let scDisplayCacheLock = NSLock()
private var scDisplayCacheEntries: [CGDirectDisplayID: AnyObject] = [:]
private var scDisplayCachePrimaryId: CGDirectDisplayID?
private var scDisplayCacheExpiresAt = Date.distantPast
private let scDisplayCacheTTL: TimeInterval = 5.0

func invalidateSCDisplayCache() {
  scDisplayCacheLock.lock()
  scDisplayCacheEntries.removeAll()
  scDisplayCachePrimaryId = nil
  scDisplayCacheExpiresAt = .distantPast
  scDisplayCacheLock.unlock()
}

#if canImport(ScreenCaptureKit) && compiler(>=5.9)
@available(macOS 14.0, *)
func getCachedSCDisplay(displayId: CGDirectDisplayID?, forceRefresh: Bool = false) -> (display: SCDisplay?, fromCache: Bool, error: String?) {
  let targetId = displayId ?? CGMainDisplayID()
  if !forceRefresh {
    scDisplayCacheLock.lock()
    let valid = Date() < scDisplayCacheExpiresAt && !scDisplayCacheEntries.isEmpty
    var hit: SCDisplay?
    if valid {
      if let direct = scDisplayCacheEntries[targetId] as? SCDisplay {
        hit = direct
      } else if displayId == nil, let pid = scDisplayCachePrimaryId,
                let fallback = scDisplayCacheEntries[pid] as? SCDisplay {
        hit = fallback
      }
    }
    scDisplayCacheLock.unlock()
    if let hit = hit {
      return (hit, true, nil)
    }
    if valid {
      invalidateSCDisplayCache()
    }
  }

  let sem = DispatchSemaphore(value: 0)
  var content: SCShareableContent?
  var failure: String?
  SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { c, e in
    content = c
    failure = e.map { "shareable content: \($0.localizedDescription)" }
    sem.signal()
  }
  if sem.wait(timeout: .now() + 5) == .timedOut {
    invalidateSCDisplayCache()
    return (nil, false, "shareable content timed out")
  }
  guard let displays = content?.displays, !displays.isEmpty else {
    invalidateSCDisplayCache()
    return (nil, false, failure ?? "no displays")
  }

  var map: [CGDirectDisplayID: AnyObject] = [:]
  for d in displays {
    map[d.displayID] = d
  }
  scDisplayCacheLock.lock()
  scDisplayCacheEntries = map
  scDisplayCachePrimaryId = displays.first?.displayID
  scDisplayCacheExpiresAt = Date().addingTimeInterval(scDisplayCacheTTL)
  scDisplayCacheLock.unlock()

  guard let matched = displays.first(where: { $0.displayID == targetId }) ?? (displayId == nil ? displays.first : nil) else {
    invalidateSCDisplayCache()
    return (nil, false, displayId != nil ? "display \(targetId) not found" : "main display not found")
  }
  return (matched, false, nil)
}
#endif

// MARK: - Generalized Image Writer & CGImage Downscaler

func capImageDimensions(width: Int, height: Int, maxDimension: Int?) -> (width: Int, height: Int) {
  guard let maxDim = maxDimension, maxDim >= 1 else { return (width, height) }
  let longest = max(width, height)
  guard longest > maxDim, longest > 0 else { return (width, height) }
  let ratio = Double(maxDim) / Double(longest)
  let w = max(1, Int((Double(width) * ratio).rounded()))
  let h = max(1, Int((Double(height) * ratio).rounded()))
  return (w, h)
}

func scaleCGImage(_ image: CGImage, targetWidth: Int, targetHeight: Int) -> CGImage? {
  guard targetWidth >= 1, targetHeight >= 1,
        targetWidth <= 16384, targetHeight <= 16384 else {
    return nil
  }
  if image.width == targetWidth && image.height == targetHeight {
    return image
  }
  let srcSpace = image.colorSpace
  let rgbSpace = (srcSpace?.model == .rgb) ? srcSpace! : CGColorSpaceCreateDeviceRGB()
  let bitmapInfo = CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
  guard let ctx = CGContext(
    data: nil,
    width: targetWidth,
    height: targetHeight,
    bitsPerComponent: 8,
    bytesPerRow: 0,
    space: rgbSpace,
    bitmapInfo: bitmapInfo
  ) else {
    return nil
  }
  ctx.interpolationQuality = .high
  ctx.draw(image, in: CGRect(x: 0, y: 0, width: targetWidth, height: targetHeight))
  return ctx.makeImage()
}

func writeImage(
  _ image: CGImage,
  to path: String,
  format: String = "png",
  quality: Double = 0.78,
  exclusive: Bool = false
) -> (ok: Bool, width: Int, height: Int) {
  let parent = (path as NSString).deletingLastPathComponent
  if isUnsafeParentSymlink(parent) || isSymlinkPath(path) {
    return (false, 0, 0)
  }
  let fmt = format.lowercased()
  let uti: CFString
  let props: CFDictionary?
  if fmt == "jpeg" || fmt == "jpg" {
    uti = "public.jpeg" as CFString
    let clamped = max(0.1, min(1.0, quality))
    props = [kCGImageDestinationLossyCompressionQuality as String: NSNumber(value: clamped)] as CFDictionary
  } else if fmt == "png" {
    uti = "public.png" as CFString
    props = nil
  } else {
    return (false, 0, 0)
  }

  let data = NSMutableData()
  guard let dest = CGImageDestinationCreateWithData(data as CFMutableData, uti, 1, nil) else {
    return (false, 0, 0)
  }
  CGImageDestinationAddImage(dest, image, props)
  guard CGImageDestinationFinalize(dest) else {
    return (false, 0, 0)
  }

  let flags = exclusive
    ? (O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW)
    : (O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW)
  let fd = open(path, flags, mode_t(0o600))
  guard fd >= 0 else {
    return (false, 0, 0)
  }
  defer { close(fd) }

  var remaining = data.length
  var offset = 0
  let bytes = data.bytes
  while remaining > 0 {
    let written = write(fd, bytes.advanced(by: offset), remaining)
    if written <= 0 {
      return (false, 0, 0)
    }
    offset += written
    remaining -= written
  }
  _ = fchmod(fd, mode_t(0o600))
  return (true, image.width, image.height)
}

// MARK: - Native "activate" Operation

private let LOCALIZED_APP_ALIASES: [String: [String]] = [
  "飞书": ["Feishu", "Lark", "com.electron.feishu", "com.bytedance.feishu"],
  "feishu": ["Feishu", "飞书", "com.electron.feishu", "com.bytedance.feishu"],
  "lark": ["Lark", "Feishu", "飞书", "com.electron.lark"],
  "微信": ["WeChat", "微信", "com.tencent.xinWeChat"],
  "wechat": ["WeChat", "微信", "com.tencent.xinWeChat"],
  "企业微信": ["WeCom", "企业微信", "com.tencent.WeWorkMac"],
  "wecom": ["WeCom", "企业微信", "com.tencent.WeWorkMac"],
  "钉钉": ["DingTalk", "钉钉", "com.alibaba.DingTalkMac"],
  "dingtalk": ["DingTalk", "钉钉", "com.alibaba.DingTalkMac"],
  "访达": ["Finder", "访达", "com.apple.finder"],
  "finder": ["Finder", "访达", "com.apple.finder"],
  "终端": ["Terminal", "终端", "com.apple.Terminal"],
  "terminal": ["Terminal", "终端", "com.apple.Terminal"],
  "chrome": ["Google Chrome", "com.google.Chrome"],
  "google chrome": ["Google Chrome", "com.google.Chrome"],
  "safari": ["Safari", "com.apple.Safari"],
  "备忘录": ["Notes", "备忘录", "com.apple.Notes"],
  "日历": ["Calendar", "日历", "com.apple.iCal"],
  "信息": ["Messages", "信息", "com.apple.MobileSMS"],
  "邮件": ["Mail", "邮件", "com.apple.mail"],
  "预览": ["Preview", "预览", "com.apple.Preview"],
  "文本编辑": ["TextEdit", "文本编辑", "com.apple.TextEdit"],
  "系统设置": ["System Settings", "System Preferences", "com.apple.systempreferences"],
  "系统偏好设置": ["System Preferences", "System Settings", "com.apple.systempreferences"],
  "system settings": ["System Settings", "System Preferences", "com.apple.systempreferences"],
  "system preferences": ["System Preferences", "System Settings", "com.apple.systempreferences"],
  "钥匙串访问": ["Keychain Access", "钥匙串访问", "com.apple.keychainaccess"],
  "keychain access": ["Keychain Access", "钥匙串访问", "com.apple.keychainaccess"],
]

private let HARD_PROTECTED_BUNDLES: Set<String> = [
  "com.apple.SecurityAgent",
  "com.apple.loginwindow",
]

private let SYSTEM_PROTECTED_NAMES: Set<String> = [
  "system settings", "system preferences", "系统设置", "系统偏好设置",
  "keychain access", "钥匙串访问", "passwords", "密码",
]

func expandAppCandidates(_ primary: String, fallback: String? = nil) -> [String] {
  var result: [String] = []
  var seen: Set<String> = []
  func push(_ raw: String?) {
    guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else { return }
    let key = trimmed.lowercased()
    if seen.insert(key).inserted {
      result.append(trimmed)
    }
    if let aliases = LOCALIZED_APP_ALIASES[key] {
      for alias in aliases {
        let ak = alias.lowercased()
        if seen.insert(ak).inserted {
          result.append(alias)
        }
      }
    }
  }
  push(primary)
  push(fallback)
  return result
}

private func checkActivateTargetProtection(bundleId: String?, appName: String?, allowSystem: Bool) -> [String: Any]? {
  if let b = bundleId {
    if HARD_PROTECTED_BUNDLES.contains(b) {
      return refused("protected-app", "\(b) cannot be activated by automation", retrySafe: false)
    }
    if PROTECTED_APPS.contains(b) && !allowSystem {
      return refused("protected-app", "\(b) is protected (System Settings / Keychain / Passwords); pass allowSystem only when explicitly authorized", retrySafe: false)
    }
    if SYSTEM_SURFACES.contains(b) && !allowSystem {
      return refused("system-surface", "\(b) is shared system UI; pass allowSystem only if the task really needs it", retrySafe: false)
    }
  }
  if let n = appName?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !n.isEmpty {
    if n == "loginwindow" || n == "securityagent" {
      return refused("protected-app", "\(n) cannot be activated by automation", retrySafe: false)
    }
    if SYSTEM_PROTECTED_NAMES.contains(n) && !allowSystem {
      return refused("protected-app", "\(appName ?? n) is protected; pass allowSystem only when explicitly authorized", retrySafe: false)
    }
  }
  return nil
}

private func policyMatchesCandidate(_ list: [String], bundleId: String?, name: String?) -> Bool {
  let b = bundleId?.lowercased()
  let bLast = b?.split(separator: ".").last.map(String.init)
  let n = name?.lowercased()
  for raw in list {
    let entry = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    if entry.isEmpty { continue }
    if let b = b, b == entry { return true }
    if let bLast = bLast, bLast == entry { return true }
    if let n = n, n == entry { return true }
  }
  return false
}

private func findApplicationURL(for candidates: [String]) -> URL? {
  let fm = FileManager.default
  for cand in candidates {
    if cand.lowercased().hasPrefix("pid:") { continue }
    if let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: cand) {
      return url
    }
    if cand.contains("/") || cand.contains("..") || cand.contains("\0") { continue }
    let base = cand.hasSuffix(".app") ? String(cand.dropLast(4)) : cand
    let searchPaths = [
      "/Applications/\(base).app",
      "/System/Applications/\(base).app",
      "/System/Applications/Utilities/\(base).app",
      "\(home)/Applications/\(base).app",
      "/System/Library/CoreServices/\(base).app",
    ]
    for path in searchPaths where fm.fileExists(atPath: path) {
      return URL(fileURLWithPath: path)
    }
  }
  return nil
}

private func raiseFrontAXWindow(pid: pid_t) {
  guard AXIsProcessTrusted() else { return }
  let axApp = AXUIElementCreateApplication(pid)
  axPrepare(axApp, 0.25)
  AXUIElementSetAttributeValue(axApp, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
  if let win = appWindow(axApp) {
    axPrepare(win, 0.25)
    _ = AXUIElementPerformAction(win, kAXRaiseAction as CFString)
    AXUIElementSetAttributeValue(win, kAXMainAttribute as CFString, kCFBooleanTrue)
  }
}

func handleActivate(_ req: [String: Any], session: String) -> [String: Any] {
  if screenLocked() {
    return refused("screen-locked", "the screen is locked; cannot activate apps while locked")
  }
  let appArg = (req["app"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
  let rawAppArg = (req["rawApp"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
  let requestedLabel = !appArg.isEmpty ? appArg : rawAppArg
  guard !requestedLabel.isEmpty else {
    return refused("bad-arguments", "app is required")
  }

  let allowSystem = (req["allowSystem"] as? Bool) ?? false
  let shouldLaunch = (req["launch"] as? Bool) ?? false
  let timeoutMs = max(20, min(3000, intExact(req["timeoutMs"]) ?? Int(num(req["timeoutMs"]) ?? 400)))

  let policy = loadDesktopPolicy()
  if policy.blockedOps.contains(where: { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "activate" }) {
    return policyBlocked("operation 'activate' is blocked by desktop-policy.json")
  }

  if control.isHalted && !control.clearIdleHalt() {
    if control.currentHaltReason == "user-takeover" {
      return ["ok": false, "outcome": "refused", "dispatched": "none", "retrySafe": false,
              "reason": "user-takeover", "error": "user-takeover",
              "message": "Physical mouse moved by user; yielded control. Call resume when user confirms."]
    }
    return refused("user-stopped", "the user pressed Esc to stop computer use: stop and ask the user; only run resume when they say so", retrySafe: false)
  }
  if let h = control.holderConflict(session) {
    return refused("busy", "another session (\(h)) is using the computer; wait or ask the user")
  }

  let candidates = expandAppCandidates(appArg, fallback: rawAppArg)
  for cand in candidates {
    if let blocked = checkActivateTargetProtection(bundleId: cand.contains(".") ? cand : nil, appName: cand, allowSystem: allowSystem) {
      return blocked
    }
  }

  var resolvedPid: pid_t?
  for cand in candidates {
    if let p = resolveApp(cand) {
      resolvedPid = p
      break
    }
  }

  if resolvedPid == nil {
    guard shouldLaunch else {
      return refused("not-found", "application '\(requestedLabel)' is not running (pass launch: true to launch)")
    }
    guard let appURL = findApplicationURL(for: candidates) else {
      return refused("not-found", "application '\(requestedLabel)' is not running and could not be found in /Applications")
    }
    let bundle = Bundle(url: appURL)
    let bundleId = bundle?.bundleIdentifier
    let bundleName = (bundle?.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String)
      ?? (bundle?.object(forInfoDictionaryKey: "CFBundleName") as? String)
      ?? appURL.deletingPathExtension().lastPathComponent
    if let blocked = checkActivateTargetProtection(bundleId: bundleId, appName: bundleName, allowSystem: allowSystem) {
      return blocked
    }
    if !policy.blockedApps.isEmpty && policyMatchesCandidate(policy.blockedApps, bundleId: bundleId, name: bundleName) {
      return policyBlocked("target app '\(bundleName)' is blocked by desktop-policy.json")
    }
    if !policy.allowedApps.isEmpty && !policyMatchesCandidate(policy.allowedApps, bundleId: bundleId, name: bundleName) {
      return policyBlocked("target app '\(bundleName)' is not in desktop-policy.json allowedApps")
    }

    let sem = DispatchSemaphore(value: 0)
    var launchedApp: NSRunningApplication?
    var launchErr: Error?
    let cfg = NSWorkspace.OpenConfiguration()
    cfg.activates = true
    let launchStart = Date()
    NSWorkspace.shared.openApplication(at: appURL, configuration: cfg) { app, err in
      launchedApp = app
      launchErr = err
      sem.signal()
    }
    _ = sem.wait(timeout: .now() + 3.0)
    if let app = launchedApp {
      resolvedPid = app.processIdentifier
    } else {
      for cand in candidates {
        if let p = resolveApp(cand) {
          resolvedPid = p
          break
        }
      }
    }
    if let pid = resolvedPid {
      while Date().timeIntervalSince(launchStart) < 3.0 {
        if NSRunningApplication(processIdentifier: pid)?.isFinishedLaunching == true { break }
        if control.isHalted { break }
        usleep(30_000)
      }
    } else {
      return refused("launch-failed", launchErr?.localizedDescription ?? "failed to launch '\(requestedLabel)' within 3.0s")
    }
  }

  guard let pid = resolvedPid, let runningApp = NSRunningApplication(processIdentifier: pid) else {
    return refused("not-found", "application '\(requestedLabel)' process is unavailable")
  }
  if let blocked = checkDesktopPolicy(op: "activate", targetPid: pid, policy: policy) {
    return blocked
  }
  if let blocked = checkActivateTargetProtection(bundleId: runningApp.bundleIdentifier, appName: runningApp.localizedName, allowSystem: allowSystem) {
    return blocked
  }

  control.begin(session)
  defer { control.end() }

  if runningApp.isHidden {
    runningApp.unhide()
  }
  _ = runningApp.activate(options: [.activateIgnoringOtherApps])
  raiseFrontAXWindow(pid: pid)

  func isFrontPid() -> Bool {
    if AXIsProcessTrusted(), let fPid = focusedAppPid() {
      return fPid == pid
    }
    return NSWorkspace.shared.frontmostApplication?.processIdentifier == pid
  }

  let deadline = Date().addingTimeInterval(Double(timeoutMs) / 1000.0)
  var focused = isFrontPid()
  var raisedAfterFocus = focused
  while !focused && Date() < deadline {
    if control.isHalted { break }
    usleep(20_000)
    focused = isFrontPid()
    if focused && !raisedAfterFocus {
      raisedAfterFocus = true
      raiseFrontAXWindow(pid: pid)
    }
  }

  let name = runningApp.localizedName ?? requestedLabel
  var extra: [String: Any] = ["app": name, "pid": Int(pid)]
  if let b = runningApp.bundleIdentifier {
    extra["bundle"] = b
  }
  return dispatched("nsworkspace_activate", confirmed: focused, extra)
}

// MARK: - Native "wait-stable" Operation

private let FAST_FP_ATTRS: [String] = [
  kAXRoleAttribute,
  kAXTitleAttribute,
  kAXDescriptionAttribute,
  kAXPositionAttribute,
  kAXSizeAttribute,
]

private func fastBatchAttrs(_ e: AXUIElement) -> [CFTypeRef?] {
  var out: CFArray?
  if AXUIElementCopyMultipleAttributeValues(e, FAST_FP_ATTRS as CFArray, AXCopyMultipleAttributeOptions(rawValue: 0), &out) == .success,
     let arr = out as? [AnyObject], arr.count == FAST_FP_ATTRS.count {
    return arr.map { v in
      let ref = v as CFTypeRef
      if CFGetTypeID(ref) == AXValueGetTypeID() && AXValueGetType(ref as! AXValue) == .axError { return nil }
      return ref
    }
  }
  return FAST_FP_ATTRS.map { axCopy(e, $0) }
}

private func computeUIFingerprint() -> String {
  if !AXIsProcessTrusted() {
    let frontPid = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
    var parts = ["cg:\(frontPid)"]
    if let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] {
      var count = 0
      for info in list {
        let layer = (info[kCGWindowLayer as String] as? Int) ?? 0
        if layer < 0 || layer > 25 { continue }
        let pid = (info[kCGWindowOwnerPID as String] as? Int) ?? 0
        let wid = (info[kCGWindowNumber as String] as? Int) ?? 0
        let title = (info[kCGWindowName as String] as? String) ?? ""
        let b = info[kCGWindowBounds as String] as? [String: Any]
        let bx = Int(((b?["X"] as? Double) ?? 0).rounded())
        let by = Int(((b?["Y"] as? Double) ?? 0).rounded())
        let bw = Int(((b?["Width"] as? Double) ?? 0).rounded())
        let bh = Int(((b?["Height"] as? Double) ?? 0).rounded())
        parts.append("\(pid):\(wid):\(title):\(bx),\(by),\(bw),\(bh)")
        count += 1
        if count >= 6 { break }
      }
    }
    return parts.joined(separator: ";")
  }

  let pid = focusedAppPid() ?? NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
  guard pid > 0 else { return "pid:0" }
  var parts: [String] = ["pid:\(pid)"]

  let app = AXUIElementCreateApplication(pid)
  axPrepare(app, 0.05)

  if let foc = axElement(axCopy(app, kAXFocusedUIElementAttribute)) {
    axPrepare(foc, 0.05)
    let fRole = axStr(axCopy(foc, kAXRoleAttribute)) ?? ""
    let fRect = axFrame(foc).map { rect($0).map(String.init).joined(separator: ",") } ?? ""
    parts.append("foc:\(fRole)@\(fRect)")
  } else {
    parts.append("foc:none")
  }

  guard let win = appWindow(app) else {
    parts.append("win:none")
    return parts.joined(separator: ";")
  }
  axPrepare(win, 0.05)
  let winTitle = clean(axStr(axCopy(win, kAXTitleAttribute)), 80) ?? ""
  let winRect = axFrame(win).map { rect($0).map(String.init).joined(separator: ",") } ?? ""
  let topChildren = axChildren(win)
  parts.append("win:\(winTitle)@\(winRect)#\(topChildren.count)")

  var queue: [AXUIElement] = Array(topChildren.prefix(25))
  var qIdx = 0
  var visited = 0
  var seen = VisitSet()
  _ = seen.insert(win)
  let walkDeadline = Date().addingTimeInterval(0.025)

  while qIdx < queue.count, visited < 25, Date() < walkDeadline {
    let node = queue[qIdx]
    qIdx += 1
    guard seen.insert(node) else { continue }
    visited += 1
    axPrepare(node, 0.04)
    let attrs = fastBatchAttrs(node)
    let role = axStr(attrs[0]) ?? ""
    let label = clean(axStr(attrs[1]) ?? axStr(attrs[2]), 40) ?? ""
    var frameStr = ""
    if let p = axPoint(attrs[3]), let s = axSize(attrs[4]) {
      frameStr = "\(Int(p.x.rounded())),\(Int(p.y.rounded())),\(Int(s.width.rounded())),\(Int(s.height.rounded()))"
    }
    parts.append("n:\(role)|\(label)|\(frameStr)")
    if visited + (queue.count - qIdx) < 35 {
      for child in axChildren(node).prefix(10) {
        queue.append(child)
        if queue.count >= 50 { break }
      }
    }
  }
  return parts.joined(separator: ";")
}

func handleWaitStable(_ req: [String: Any], session: String) -> [String: Any] {
  let policy = loadDesktopPolicy()
  if let blocked = checkDesktopPolicy(op: "wait-stable", targetPid: focusedAppPid(), policy: policy) {
    return blocked
  }
  if control.isHalted && !control.clearIdleHalt() {
    if control.currentHaltReason == "user-takeover" {
      return ["ok": false, "outcome": "refused", "dispatched": "none", "retrySafe": false,
              "reason": "user-takeover", "error": "user-takeover",
              "message": "Physical mouse moved by user; yielded control. Call resume when user confirms."]
    }
    return refused("user-stopped", "the user pressed Esc to stop computer use", retrySafe: false)
  }
  if let h = control.holderConflict(session) {
    return refused("busy", "another session (\(h)) is using the computer; wait or ask the user")
  }

  let timeoutMs = max(50, min(10_000, intExact(req["timeoutMs"]) ?? Int(num(req["timeoutMs"]) ?? 1200)))
  let settleMs = max(40, min(2_000, intExact(req["settleMs"]) ?? Int(num(req["settleMs"]) ?? 120)))
  let minWaitMs = max(0, min(1_000, intExact(req["minWaitMs"]) ?? Int(num(req["minWaitMs"]) ?? 40)))
  let yieldOnMouseMove = (req["yieldOnMouseMove"] as? Bool) ?? true
  let initialChangeWindowMs = min(timeoutMs / 2, 450)
  let pollIntervalMs = 35

  let start = Date()
  var lastFp = computeUIFingerprint()
  var lastChangeAt = start
  var sawChange = false
  var settled = false

  while true {
    if let planGenId = uint64Exact(req["planGenId"]), control.isPlanCancelled(planGenId) {
      return ["ok": false, "stoppedReason": "voice-barge-in", "op": "wait-stable"]
    }
    if control.isHalted {
      if control.currentHaltReason == "user-takeover" {
        return ["ok": false, "outcome": "refused", "dispatched": "none", "retrySafe": false,
                "reason": "user-takeover", "error": "user-takeover",
                "message": "Physical mouse moved by user; yielded control. Call resume when user confirms."]
      }
      return refused(control.currentHaltReason ?? "user-stopped", "wait-stable interrupted by user stop", retrySafe: false)
    }
    if let takeover = control.checkMouseTakeover(session: session, enabled: yieldOnMouseMove) {
      return takeover
    }

    let elapsedBeforeSleep = Int((Date().timeIntervalSince(start) * 1000.0).rounded())
    if elapsedBeforeSleep >= timeoutMs {
      let stableNow = Int((Date().timeIntervalSince(lastChangeAt) * 1000.0).rounded())
      settled = stableNow >= settleMs
      break
    }

    let remainingMs = max(1, timeoutMs - elapsedBeforeSleep)
    let sleepMs = min(pollIntervalMs, remainingMs)
    usleep(UInt32(sleepMs * 1000))

    if let planGenId = uint64Exact(req["planGenId"]), control.isPlanCancelled(planGenId) {
      return ["ok": false, "stoppedReason": "voice-barge-in", "op": "wait-stable"]
    }
    if control.isHalted {
      if control.currentHaltReason == "user-takeover" {
        return ["ok": false, "outcome": "refused", "dispatched": "none", "retrySafe": false,
                "reason": "user-takeover", "error": "user-takeover",
                "message": "Physical mouse moved by user; yielded control. Call resume when user confirms."]
      }
      return refused(control.currentHaltReason ?? "user-stopped", "wait-stable interrupted by user stop", retrySafe: false)
    }
    if let takeover = control.checkMouseTakeover(session: session, enabled: yieldOnMouseMove) {
      return takeover
    }

    let now = Date()
    let fp = computeUIFingerprint()
    if fp != lastFp {
      sawChange = true
      lastFp = fp
      lastChangeAt = now
    }

    let elapsedMs = Int((now.timeIntervalSince(start) * 1000.0).rounded())
    let stableMs = Int((now.timeIntervalSince(lastChangeAt) * 1000.0).rounded())
    if elapsedMs >= minWaitMs && stableMs >= settleMs && (sawChange || elapsedMs >= initialChangeWindowMs) {
      settled = true
      break
    }
    if elapsedMs >= timeoutMs {
      settled = stableMs >= settleMs
      break
    }
  }

  let totalElapsedMs = Int((Date().timeIntervalSince(start) * 1000.0).rounded())
  return [
    "ok": true,
    "op": "wait-stable",
    "changed": sawChange,
    "settled": settled,
    "elapsedMs": totalElapsedMs,
  ]
}

// MARK: - Build 15 Offline Self-Tests

func runBuild15SelfTests() -> [String: Any] {
  var checks: [[String: Any]] = []
  var passed = 0
  func record(_ name: String, _ ok: Bool, detail: String? = nil) {
    if ok { passed += 1 }
    var item: [String: Any] = ["name": name, "passed": ok]
    if let d = detail { item["detail"] = d }
    checks.append(item)
  }

  // 1. KEY_ALIASES '+' & 'plus' -> equal (0x18)
  let plusChordsOk: Bool = {
    guard let c1 = try? parseChord("cmd++"),
          let c2 = try? parseChord("cmd+plus"),
          let c3 = try? parseChord("+"),
          let c4 = try? parseChord("plus") else {
      return false
    }
    return c1.0 == 0x18 && c1.1.contains(.maskCommand) && c1.2 == "equal"
      && c2.0 == 0x18 && c2.1.contains(.maskCommand) && c2.2 == "equal"
      && c3.0 == 0x18 && c3.1.isEmpty && c3.2 == "equal"
      && c4.0 == 0x18 && c4.1.isEmpty && c4.2 == "equal"
  }()
  record("chord_plus_aliases", plusChordsOk)

  // 2. scaleCGImage + writeImage (PNG, JPEG, O_EXCL, 0600, symlink refusal)
  var imageIoOk = false
  let tmpDir = "\(NSTemporaryDirectory())multicc-b15-test-\(UUID().uuidString)"
  do {
    try FileManager.default.createDirectory(atPath: tmpDir, withIntermediateDirectories: true)
    let space = CGColorSpaceCreateDeviceRGB()
    let bmpInfo = CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
    if let ctx = CGContext(data: nil, width: 200, height: 100, bitsPerComponent: 8, bytesPerRow: 0, space: space, bitmapInfo: bmpInfo),
       let srcImg = ctx.makeImage(),
       let scaled = scaleCGImage(srcImg, targetWidth: 100, targetHeight: 50) {
      let pngPath = "\(tmpDir)/out.png"
      let jpgPath = "\(tmpDir)/out.jpg"
      let linkPath = "\(tmpDir)/link.jpg"
      let rPng = writeImage(scaled, to: pngPath, format: "png", quality: 1.0, exclusive: true)
      let rExclFail = writeImage(scaled, to: pngPath, format: "png", quality: 1.0, exclusive: true)
      let rJpg = writeImage(scaled, to: jpgPath, format: "jpeg", quality: 0.75, exclusive: true)
      try FileManager.default.createSymbolicLink(atPath: linkPath, withDestinationPath: jpgPath)
      let rLinkFail = writeImage(scaled, to: linkPath, format: "jpeg", quality: 0.75, exclusive: false)
      var st = stat()
      let modeOk = lstat(jpgPath, &st) == 0 && (st.st_mode & 0o777) == 0o600
      imageIoOk = scaled.width == 100 && scaled.height == 50
        && rPng.ok && rPng.width == 100 && rPng.height == 50
        && !rExclFail.ok
        && rJpg.ok && rJpg.width == 100 && rJpg.height == 50
        && !rLinkFail.ok
        && modeOk
    }
  } catch {
    imageIoOk = false
  }
  try? FileManager.default.removeItem(atPath: tmpDir)
  record("write_image_and_scale", imageIoOk)

  // 3. Snapshot multi-action counter & consumed computed property compatibility
  let snap = Snapshot(id: "ps1_test", pid: getpid(), app: "Test", bundle: nil, session: "selftest",
                      window: nil, windowTitle: nil, windowFrame: nil, elements: [])
  let initiallyUnconsumed = !snap.consumed && snap.actionCount == 0
  snap.consumed = true
  let afterConsumedSet = snap.consumed && snap.actionCount == 1
  snap.actionCount += 1
  let afterSecondAction = snap.consumed && snap.actionCount == 2
  snap.consumed = false
  let afterReset = !snap.consumed && snap.actionCount == 0
  record("snapshot_multi_action_state", initiallyUnconsumed && afterConsumedSet && afterSecondAction && afterReset)

  // 4. handleVerify polling with timeoutMs & elapsedMs
  let delayedFile = "\(NSTemporaryDirectory())multicc-verify-\(UUID().uuidString).txt"
  DispatchQueue.global().asyncAfter(deadline: .now() + 0.08) {
    try? "ok".write(toFile: delayedFile, atomically: true, encoding: .utf8)
  }
  let vPass = handleVerify(["fileExists": delayedFile, "timeoutMs": 600, "pollMs": 30])
  try? FileManager.default.removeItem(atPath: delayedFile)
  let vFail = handleVerify(["fileExists": "\(delayedFile).missing", "timeoutMs": 90, "pollMs": 30])
  let verifyPollOk = (vPass["ok"] as? Bool == true)
    && (vPass["passed"] as? Bool == true)
    && ((vPass["elapsedMs"] as? Int ?? 0) >= 40)
    && (vFail["ok"] as? Bool == true)
    && (vFail["passed"] as? Bool == false)
    && ((vFail["elapsedMs"] as? Int ?? 0) >= 60)
  record("verify_timeout_polling", verifyPollOk)

  // 5. status.features + snap format validation + activate protected-app guard + wait-stable
  let stRes = handle(["op": "status"])
  let feats = stRes["features"] as? [String: Any] ?? [:]
  let featuresOk = (feats["activate"] as? Bool == true)
    && (feats["waitStable"] as? Bool == true)
    && (feats["multiActionSnapshot"] as? Bool == true)
    && (feats["snapLogical"] as? Bool == true)
    && (feats["snapJpeg"] as? Bool == true)
    && (feats["verifyTimeout"] as? Bool == true)
  record("status_features_build15", featuresOk)

  let mismatchSnap = handle(["op": "snap", "path": "/tmp/test.png", "format": "jpeg"])
  let badExtSnap = handle(["op": "snap", "path": "/tmp/test.bmp"])
  record("snap_format_validation", (mismatchSnap["ok"] as? Bool == false) && (badExtSnap["ok"] as? Bool == false))

  let prot1 = handleActivate(["app": "System Settings"], session: "selftest")
  let prot2 = handleActivate(["app": "钥匙串访问"], session: "selftest")
  let lockedNow = screenLocked()
  let r1 = prot1["reason"] as? String
  let r2 = prot2["reason"] as? String
  let protOk = (prot1["ok"] as? Bool == false) && (r1 == "protected-app" || (lockedNow && r1 == "screen-locked"))
    && (prot2["ok"] as? Bool == false) && (r2 == "protected-app" || (lockedNow && r2 == "screen-locked"))
  record("activate_protected_guard", protOk)

  let wsRes = handleWaitStable(["timeoutMs": 140, "settleMs": 45, "minWaitMs": 20, "yieldOnMouseMove": false], session: "selftest")
  let wsOk = (wsRes["ok"] as? Bool == true)
    && (wsRes["op"] as? String == "wait-stable")
    && (wsRes["settled"] as? Bool != nil)
    && (wsRes["changed"] as? Bool != nil)
    && ((wsRes["elapsedMs"] as? Int ?? 0) >= 20)
  record("wait_stable_execution", wsOk)

  let batchRes = handleBatch([
    "steps": [
      ["op": "wait-stable", "timeoutMs": 100, "settleMs": 40, "minWaitMs": 10],
      ["op": "verify", "fileExists": "/bin/sh", "timeoutMs": 100],
    ],
    "yieldOnMouseMove": false,
  ], session: "selftest-batch")
  _ = control.release("selftest-batch")
  let batchOk = (batchRes["ok"] as? Bool == true) && (batchRes["completed"] as? Int == 2)
  record("batch_expanded_ops", batchOk)

  let total = checks.count
  return [
    "ok": passed == total,
    "passed": passed,
    "total": total,
    "checks": checks,
  ]
}

