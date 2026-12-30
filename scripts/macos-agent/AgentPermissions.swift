import Foundation
import ApplicationServices
import CoreGraphics
import AppKit

// TCC must see the request from the long-lived .app, not the CLI/web server.
// Queue the system prompt so a modal sheet never holds the socket response open.
func requestAgentPermissions(_ req: [String: Any]) -> [String: Any] {
  let permission = req["permission"] as? String
  if req["permission"] != nil && permission != "accessibility" && permission != "screenRecording" {
    return ["ok": false, "error": "unknown permission"]
  }
  DispatchQueue.main.async {
    if let permission = permission { PermissionGuide.show(for: permission) }
    if (permission == nil || permission == "accessibility") && !AXIsProcessTrusted() {
      let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
      _ = AXIsProcessTrustedWithOptions(opts)
    }
    if (permission == nil || permission == "screenRecording") && !CGPreflightScreenCaptureAccess() {
      _ = CGRequestScreenCaptureAccess()
    }
    // Input Monitoring only supports the optional Esc shortcut; never request it here.
  }
  return ["ok": true, "status": "requested",
          "accessibility": AXIsProcessTrusted(), "screenRecording": CGPreflightScreenCaptureAccess()]
}

// The gateway opens Settings after the socket reply. Never take focus from
// Settings, and don't require Accessibility to locate or operate its window.
private final class PermissionGuide: NSPanel {
  private static var current: PermissionGuide?
  private var timer: Timer?

  static func show(for permission: String) {
    current?.close()
    guard Bundle.main.bundleURL.pathExtension == "app" else { return }
    let zh = Locale.preferredLanguages.first?.hasPrefix("zh") == true
    let recording = permission == "screenRecording"
    let panel = PermissionGuide(contentRect: NSRect(x: 0, y: 0, width: 258, height: 158),
                                styleMask: [.titled, .closable, .nonactivatingPanel],
                                backing: .buffered, defer: false)
    current = panel
    panel.title = recording ? (zh ? "屏幕录制" : "Screen Recording")
                            : (zh ? "辅助功能" : "Accessibility")
    panel.isReleasedWhenClosed = false
    panel.isFloatingPanel = true
    panel.level = .floating
    panel.hidesOnDeactivate = false
    panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
    let strip = PermissionDragStrip(frame: NSRect(x: 15, y: 70, width: 228, height: 78))
    strip.configure()
    panel.contentView?.addSubview(strip)

    func label(_ text: String, y: CGFloat, primary: Bool = false) {
      let field = NSTextField(labelWithString: text)
      field.font = .systemFont(ofSize: primary ? 13 : 11, weight: primary ? .semibold : .regular)
      field.textColor = primary ? .labelColor : .secondaryLabelColor
      field.alignment = .center
      field.frame = NSRect(x: 4, y: y, width: 250, height: 18)
      panel.contentView?.addSubview(field)
    }
    label(zh ? "将上方图标拖入系统设置的权限列表" : "Drag the icon into the permission list", y: 45, primary: true)
    label(zh ? "已有 MultiCC Agent？直接打开开关" : "Already listed? Turn on MultiCC Agent.", y: 23)
    label(zh ? "拖不进去？点列表下方的「+」添加" : "Can’t drop it? Use + below the list.", y: 7)

    let deadline = ProcessInfo.processInfo.systemUptime + 180
    var placed = false
    panel.timer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak panel] _ in
      guard let panel = panel else { return }
      if ProcessInfo.processInfo.systemUptime >= deadline {
        panel.close()
        return
      }
      guard NSWorkspace.shared.frontmostApplication?.bundleIdentifier == "com.apple.systempreferences" else {
        if panel.isVisible { panel.orderOut(nil) }
        return
      }
      if recording ? CGPreflightScreenCaptureAccess() : AXIsProcessTrusted() {
        panel.close()
        return
      }
      if !placed {
        let screen = NSScreen.screens.first { $0.frame.contains(NSEvent.mouseLocation) } ?? NSScreen.main
        guard let area = screen?.visibleFrame else { return }
        panel.setFrameOrigin(NSPoint(x: area.minX + 12, y: area.midY - panel.frame.height / 2))
        placed = true
      }
      if !panel.isVisible { panel.orderFrontRegardless() }
    }
  }

  override func close() {
    timer?.invalidate()
    timer = nil
    if Self.current === self { Self.current = nil }
    super.close()
  }
}

private final class PermissionDragStrip: NSView, NSDraggingSource {
  private let icon = NSImageView(frame: NSRect(x: 14, y: 17, width: 52, height: 52))
  private var down: NSEvent?

  func configure() {
    wantsLayer = true
    layer?.cornerRadius = 10
    layer?.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.10).cgColor
    icon.image = NSWorkspace.shared.icon(forFile: Bundle.main.bundlePath)
    icon.imageScaling = .scaleProportionallyUpOrDown
    addSubview(icon)
    let name = NSTextField(labelWithString: "MultiCC Agent")
    name.font = .systemFont(ofSize: 10, weight: .medium)
    name.frame = NSRect(x: 0, y: 3, width: 84, height: 14)
    name.alignment = .center
    addSubview(name)
    for (symbol, x, size) in [("arrow.right", 99, 26), ("list.bullet.rectangle", 161, 42)] {
      let view = NSImageView(frame: NSRect(x: x, y: 42 - size / 2, width: size, height: size))
      view.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
      view.imageScaling = .scaleProportionallyUpOrDown
      view.contentTintColor = .controlAccentColor
      addSubview(view)
    }
    guard !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else { return }
    let ghost = NSImageView(frame: NSRect(x: 25, y: 27, width: 30, height: 30))
    ghost.image = icon.image
    ghost.wantsLayer = true
    addSubview(ghost)
    let move = CAKeyframeAnimation(keyPath: "transform.translation.x")
    move.values = [0, 0, 142, 142, 142]
    let fade = CAKeyframeAnimation(keyPath: "opacity")
    fade.values = [0, 1, 1, 0, 0]
    move.keyTimes = [0, 0.12, 0.62, 0.74, 1]
    fade.keyTimes = move.keyTimes
    let group = CAAnimationGroup()
    group.animations = [move, fade]
    group.duration = 2.4
    group.repeatCount = .infinity
    ghost.layer?.add(group, forKey: "drag")
  }

  override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
  override func hitTest(_ point: NSPoint) -> NSView? { frame.contains(point) ? self : nil }
  override func resetCursorRects() { addCursorRect(bounds, cursor: .openHand) }
  override func mouseDown(with event: NSEvent) { down = event }
  override func mouseUp(with event: NSEvent) { down = nil }
  override func mouseDragged(with event: NSEvent) {
    guard let start = down else { return }
    down = nil
    // Let Settings resolve the actual signed bundle, even outside /Applications.
    let item = NSDraggingItem(pasteboardWriter: Bundle.main.bundleURL as NSURL)
    let point = convert(start.locationInWindow, from: nil)
    item.setDraggingFrame(NSRect(x: point.x - 24, y: point.y - 24, width: 48, height: 48),
                          contents: icon.image)
    beginDraggingSession(with: [item], event: start, source: self)
  }

  func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
    [.copy, .link, .generic]
  }
}

// MARK: - Chrome remote-debugging approval via MultiCC Agent
// Runs inside MultiCC Agent so Accessibility attribution stays on the single
// signed .app rather than leaking onto multicc-gateway via multicc-cdpd/osascript.

private let CDP_DIALOG_MARKERS = ["remote debugging", "远程调试"]
private let CDP_ALLOW_LABELS = Set(["allow", "允许"])

private func cdpMatchingPids(processName: String) -> [pid_t] {
  let needle = processName.trimmingCharacters(in: .whitespacesAndNewlines)
  guard !needle.isEmpty else { return [] }
  let lower = needle.lowercased()
  let wantChrome = lower == "google chrome" || lower == "com.google.chrome"
  var pids: [pid_t] = []
  for app in NSWorkspace.shared.runningApplications {
    let nameMatch = app.localizedName?.lowercased() == lower
    let bundleMatch = app.bundleIdentifier?.lowercased() == lower
    let chromeMatch = wantChrome && app.bundleIdentifier == "com.google.Chrome"
    if nameMatch || bundleMatch || chromeMatch {
      pids.append(app.processIdentifier)
    }
  }
  return pids
}

private func cdpDialogChildren(_ el: AXUIElement) -> [AXUIElement] {
  var out = axChildren(el)
  if let sheets = axCopy(el, "AXSheets") as? [AXUIElement] {
    out.append(contentsOf: sheets)
  }
  return out
}

private func cdpDialogHasMarker(_ root: AXUIElement, deadline: Date) -> Bool {
  var stack: [(AXUIElement, Int)] = [(root, 0)]
  var seen = VisitSet()
  var visited = 0
  while let (el, depth) = stack.popLast() {
    guard seen.insert(el) else { continue }
    if Date() > deadline || visited >= 1500 { break }
    visited += 1
    axPrepare(el)
    let attrs = axBatch(el)
    for idx in [1, 2, 3] {
      if let text = axStr(attrs[idx])?.lowercased(),
         CDP_DIALOG_MARKERS.contains(where: { text.contains($0) }) {
        return true
      }
    }
    if depth < 12 {
      for child in cdpDialogChildren(el).prefix(200).reversed() {
        stack.append((child, depth + 1))
      }
    }
  }
  return false
}

private func cdpDialogFindAllowButton(_ root: AXUIElement, deadline: Date) -> AXUIElement? {
  var stack: [(AXUIElement, Int)] = [(root, 0)]
  var seen = VisitSet()
  var visited = 0
  while let (el, depth) = stack.popLast() {
    guard seen.insert(el) else { continue }
    if Date() > deadline || visited >= 1500 { break }
    visited += 1
    axPrepare(el)
    let attrs = axBatch(el)
    let role = axStr(attrs[0]) ?? ""
    let enabled = (attrs[7] as? NSNumber)?.boolValue ?? true
    if role == "AXButton" && enabled {
      let candidates = [axStr(attrs[1]), axStr(attrs[2])]
        .compactMap { $0?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
      if candidates.contains(where: { CDP_ALLOW_LABELS.contains($0) }) {
        return el
      }
    }
    if depth < 12 {
      for child in cdpDialogChildren(el).prefix(200).reversed() {
        stack.append((child, depth + 1))
      }
    }
  }
  return nil
}

func approveCdpDialog(_ req: [String: Any]) -> [String: Any] {
  if !AXIsProcessTrusted() {
    return refused("accessibility-not-granted", "grant Accessibility to MultiCC Agent", retrySafe: false)
  }
  let processName = ((req["process"] as? String) ?? "Google Chrome").trimmingCharacters(in: .whitespacesAndNewlines)
  guard !processName.isEmpty else {
    return ["ok": false, "error": "process must not be empty"]
  }
  let pids = cdpMatchingPids(processName: processName)
  if pids.isEmpty {
    return ["ok": true, "status": "no-dialog"]
  }
  let deadline = Date().addingTimeInterval(2.5)
  for pid in pids {
    if Date() > deadline { break }
    let app = AXUIElementCreateApplication(pid)
    axPrepare(app, 1)
    var windows: [AXUIElement] = []
    var winSeen = VisitSet()
    for attr in [kAXFocusedWindowAttribute, kAXMainWindowAttribute] {
      if let w = axElement(axCopy(app, attr)), !CFEqual(w, app), winSeen.insert(w) {
        windows.append(w)
      }
    }
    for w in (axCopy(app, kAXWindowsAttribute) as? [AXUIElement]) ?? [] {
      if !CFEqual(w, app), winSeen.insert(w) {
        windows.append(w)
      }
    }
    for w in windows {
      if Date() > deadline { break }
      axPrepare(w)
      var targets: [AXUIElement] = []
      var targetSeen = VisitSet()
      if let sheets = axCopy(w, "AXSheets") as? [AXUIElement] {
        for s in sheets where targetSeen.insert(s) { targets.append(s) }
      }
      for child in axChildren(w) {
        if axStr(axCopy(child, kAXRoleAttribute)) == "AXSheet", targetSeen.insert(child) {
          targets.append(child)
        }
      }
      let subrole = axStr(axCopy(w, kAXSubroleAttribute)) ?? ""
      if (subrole == "AXSystemDialog" || subrole == "AXDialog"), targetSeen.insert(w) {
        targets.append(w)
      }
      for target in targets {
        if Date() > deadline { break }
        guard cdpDialogHasMarker(target, deadline: deadline) else { continue }
        guard let button = cdpDialogFindAllowButton(target, deadline: deadline) else { continue }
        let pressResult = performDetached(button, kAXPressAction, grace: 1.5)
        if pressResult == nil || pressResult == .success {
          return ["ok": true, "status": "clicked", "process": processName, "pid": Int(pid)]
        }
        return ["ok": false, "error": "ax-press-failed: \(pressResult!.rawValue)"]
      }
    }
  }
  return ["ok": true, "status": "no-dialog"]
}
