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
