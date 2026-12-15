import Foundation
import AppKit
import CoreGraphics
import ApplicationServices
import Darwin

// MARK: - External Policy Guard (P1-5)

struct DesktopPolicy {
  var allowedApps: [String] = []
  var blockedApps: [String] = []
  var blockedOps: [String] = []
  var yieldOnMouseMove: Bool = true
  var autoOverlay: Bool = false
}

func desktopPolicyPath() -> String {
  if let env = ProcessInfo.processInfo.environment["MULTICC_DESKTOP_POLICY_PATH"], !env.isEmpty {
    return env
  }
  return "\(home)/.multicc/desktop-policy.json"
}

func loadDesktopPolicy() -> DesktopPolicy {
  let path = desktopPolicyPath()
  guard FileManager.default.fileExists(atPath: path),
        let data = try? Data(contentsOf: URL(fileURLWithPath: path)),
        let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else {
    return DesktopPolicy()
  }
  var p = DesktopPolicy()
  if let arr = obj["allowedApps"] as? [String] { p.allowedApps = arr }
  if let arr = obj["blockedApps"] as? [String] { p.blockedApps = arr }
  if let arr = obj["blockedOps"] as? [String] { p.blockedOps = arr }
  if let v = obj["yieldOnMouseMove"] as? Bool { p.yieldOnMouseMove = v }
  if let v = obj["autoOverlay"] as? Bool { p.autoOverlay = v }
  return p
}

private func appMatchesList(_ list: [String], bundleId: String?, name: String?) -> Bool {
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

func policyBlocked(_ message: String) -> [String: Any] {
  ["ok": false, "outcome": "refused", "dispatched": "none", "retrySafe": false,
   "reason": "policy-blocked", "error": "policy-blocked", "message": message]
}

func checkDesktopPolicy(op: String, targetPid: pid_t?, policy: DesktopPolicy) -> [String: Any]? {
  let opLower = op.lowercased()
  if policy.blockedOps.contains(where: { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == opLower }) {
    return policyBlocked("operation '\(op)' is blocked by desktop-policy.json")
  }
  if policy.blockedApps.isEmpty && policy.allowedApps.isEmpty { return nil }
  let pid = targetPid ?? focusedAppPid()
  let app = pid.flatMap { NSRunningApplication(processIdentifier: $0) }
  let bundleId = app?.bundleIdentifier
  let appName = app?.localizedName
  if !policy.blockedApps.isEmpty && appMatchesList(policy.blockedApps, bundleId: bundleId, name: appName) {
    return policyBlocked("target app '\(appName ?? bundleId ?? "unknown")' is blocked by desktop-policy.json")
  }
  if !policy.allowedApps.isEmpty && !appMatchesList(policy.allowedApps, bundleId: bundleId, name: appName) {
    return policyBlocked("target app '\(appName ?? bundleId ?? "unknown")' is not in desktop-policy.json allowedApps")
  }
  return nil
}

// MARK: - Zero-Context Secrets Vault (P1-5)

func isValidSecretName(_ name: String) -> Bool {
  guard !name.isEmpty && name.count <= 64 else { return false }
  for scalar in name.unicodeScalars {
    let v = scalar.value
    let ok = (v >= 0x41 && v <= 0x5A) || (v >= 0x61 && v <= 0x7A) ||
             (v >= 0x30 && v <= 0x39) || v == 0x5F || v == 0x2E || v == 0x2D
    if !ok { return false }
  }
  return true
}

func resolveSecretsPath() -> String {
  let env = ProcessInfo.processInfo.environment
  if let explicit = env["MULTICC_SECRETS_FILE"], !explicit.isEmpty { return explicit }
  if let dataDir = env["MULTICC_DATA_DIR"], !dataDir.isEmpty { return "\(dataDir)/secrets.json" }
  return "\(home)/.multicc/secrets.json"
}

enum SecretLoadResult {
  case ok(String)
  case err(String, String)
}

func loadSecretValue(named secretName: String) -> SecretLoadResult {
  guard isValidSecretName(secretName) else {
    return .err("bad-arguments", "secretName must match ^[A-Za-z0-9_.-]{1,64}$")
  }
  let path = resolveSecretsPath()
  var st = stat()
  guard lstat(path, &st) == 0 else {
    return .err("secret-not-found", "secrets store not found")
  }
  let ftype = st.st_mode & S_IFMT
  if ftype == S_IFLNK {
    return .err("secret-symlink-refused", "refusing symlink secrets store")
  }
  if ftype != S_IFREG {
    return .err("secret-invalid-store", "secrets store is not a regular file")
  }
  let url = URL(fileURLWithPath: path)
  if let vals = try? url.resourceValues(forKeys: [.isSymbolicLinkKey]), vals.isSymbolicLink == true {
    return .err("secret-symlink-refused", "refusing symlink secrets store")
  }
  guard let data = try? Data(contentsOf: url),
        let arr = (try? JSONSerialization.jsonObject(with: data)) as? [[String: Any]] else {
    return .err("secret-invalid-store", "could not parse secrets.json array")
  }
  for item in arr {
    if (item["name"] as? String) == secretName, let val = item["value"] as? String {
      return .ok(val)
    }
  }
  return .err("secret-not-found", "secret '\(secretName)' not found")
}

func handleTypeSecret(_ req: [String: Any], session: String) -> [String: Any] {
  guard let secretName = req["secretName"] as? String else {
    return refused("bad-arguments", "secretName is required")
  }
  let secretValue: String
  switch loadSecretValue(named: secretName) {
  case .ok(let v): secretValue = v
  case .err(let code, let msg): return refused(code, msg, retrySafe: false)
  }
  guard secretValue.count <= 4000 else {
    return refused("bad-arguments", "secret exceeds 4000 characters", retrySafe: false)
  }
  let bgPid = num(req["pid"]).map { pid_t($0) }
  var target = bgPid ?? focusedAppPid()
  var pair: (Snapshot, Elem)?
  if req["on"] != nil || req["query"] != nil {
    guard let found = elementFromRequest(req, session: session) else {
      return refused("not-found", "no such snapshot or element; run see first")
    }
    pair = found; target = found.0.pid
  }
  return withMutation(req, session: session, target: target, kind: .keyboard) {
    if let (snap, el) = pair {
      switch resolveLive(snap, el) {
      case .stale(let why): return refused("stale", "\(why); run see again")
      case .ok(let e, _):
        snap.consumed = true
        AXUIElementSetAttributeValue(e, kAXFocusedAttribute as CFString, kCFBooleanTrue)
        usleep(80_000)
      }
    }
    if !typeText(secretValue, pid: bgPid) {
      return ["ok": false, "outcome": "partial", "dispatched": "dispatched", "retrySafe": false,
              "reason": control.isHalted ? (control.currentHaltReason ?? "user-stopped") : "user-active",
              "error": "secret typing interrupted or target changed"]
    }
    // Never echo or log the secret value.
    return ["ok": true, "secret": secretName, "length": secretValue.count]
  }
}

func handleSetSecret(_ req: [String: Any], session: String) -> [String: Any] {
  guard let secretName = req["secretName"] as? String else {
    return refused("bad-arguments", "secretName is required")
  }
  let secretValue: String
  switch loadSecretValue(named: secretName) {
  case .ok(let v): secretValue = v
  case .err(let code, let msg): return refused(code, msg, retrySafe: false)
  }
  guard secretValue.count <= 20000 else {
    return refused("bad-arguments", "secret exceeds 20000 characters", retrySafe: false)
  }
  guard let (snap, el) = elementFromRequest(req, session: session) else {
    return refused("not-found", "no such snapshot or element; run see first")
  }
  return withMutation(req, session: session, target: snap.pid, kind: .keyboard) {
    switch resolveLive(snap, el) {
    case .stale(let why): return refused("stale", "\(why); run see again")
    case .ok(let e, _):
      var settable: DarwinBoolean = false
      guard AXUIElementIsAttributeSettable(e, kAXValueAttribute as CFString, &settable) == .success, settable.boolValue else {
        return refused("unsupported", "value is not settable here; focus and use type-secret instead")
      }
      snap.consumed = true
      let err = AXUIElementSetAttributeValue(e, kAXValueAttribute as CFString, secretValue as CFString)
      if err != .success { return indeterminate("ax_value", "AX set-secret returned \(err.rawValue)") }
      // Never echo or log the secret value.
      return ["ok": true, "secret": secretName, "length": secretValue.count, "element": el.id]
    }
  }
}

// MARK: - StateAct Finish Gate: verify op (P2-6)

func handleVerify(_ req: [String: Any]) -> [String: Any] {
  let frontAppExpect = (req["frontApp"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
  let titleExpect = (req["windowTitleContains"] as? String)
  let elemQuery = (req["elementQuery"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
  let filePath = (req["fileExists"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)

  var checks: [[String: Any]] = []
  var allPassed = true

  let front = NSWorkspace.shared.frontmostApplication
  let frontName = front?.localizedName ?? ""
  let frontBundle = front?.bundleIdentifier ?? ""

  if let expected = frontAppExpect, !expected.isEmpty {
    let needle = expected.lowercased()
    let bLast = frontBundle.lowercased().split(separator: ".").last.map(String.init) ?? ""
    let matched = frontBundle.lowercased() == needle ||
                  frontName.lowercased() == needle ||
                  bLast == needle ||
                  frontName.lowercased().contains(needle)
    if !matched { allPassed = false }
    checks.append([
      "check": "frontApp",
      "expected": expected,
      "actualApp": frontName,
      "actualBundle": frontBundle,
      "passed": matched,
    ])
  }

  let targetPid: pid_t? = (frontAppExpect != nil && !frontAppExpect!.isEmpty)
    ? (resolveApp(frontAppExpect) ?? front?.processIdentifier)
    : focusedAppPid()

  if let expectedTitle = titleExpect, !expectedTitle.isEmpty {
    var actualTitle = ""
    if AXIsProcessTrusted(), let pid = targetPid {
      let app = AXUIElementCreateApplication(pid)
      axPrepare(app, 1)
      if let win = appWindow(app) {
        axPrepare(win)
        actualTitle = axStr(axCopy(win, kAXTitleAttribute)) ?? ""
      }
    }
    let matched = actualTitle.lowercased().contains(expectedTitle.lowercased())
    if !matched { allPassed = false }
    checks.append([
      "check": "windowTitleContains",
      "expected": expectedTitle,
      "actualTitle": actualTitle,
      "passed": matched,
    ])
  }

  if let q = elemQuery, !q.isEmpty {
    var matched = false
    var matchedLabel = ""
    var matchedId = ""
    if AXIsProcessTrusted(), let pid = targetPid {
      let app = AXUIElementCreateApplication(pid)
      axPrepare(app, 1)
      let win = appWindow(app)
      if let win = win { axPrepare(win) }
      let (elems, _) = walk(win ?? app, Limits(), includeText: true)
      if let found = matchQuery(q, elems) {
        matched = true
        matchedId = found.id
        matchedLabel = found.desc ?? found.title ?? found.value ?? ""
      }
    }
    if !matched { allPassed = false }
    var entry: [String: Any] = [
      "check": "elementQuery",
      "query": q,
      "passed": matched,
    ]
    if matched {
      entry["element"] = matchedId
      entry["label"] = matchedLabel
    }
    checks.append(entry)
  }

  if let path = filePath, !path.isEmpty {
    let exists = FileManager.default.fileExists(atPath: path)
    if !exists { allPassed = false }
    checks.append([
      "check": "fileExists",
      "path": path,
      "passed": exists,
    ])
  }

  if checks.isEmpty {
    return refused("bad-arguments", "verify requires at least one of: frontApp, windowTitleContains, elementQuery, fileExists")
  }
  return ["ok": true, "passed": allPassed, "checks": checks]
}

// MARK: - Virtual Display Ops (P1-4a)

private func cStringFromFixed(_ tuple: Any) -> String {
  let mirror = Mirror(reflecting: tuple)
  var bytes: [CChar] = []
  for child in mirror.children {
    if let c = child.value as? CChar {
      if c == 0 { break }
      bytes.append(c)
    }
  }
  bytes.append(0)
  return String(cString: bytes)
}

func handleVirtualDisplayCreate(_ req: [String: Any]) -> [String: Any] {
  let width = Int32(max(320, min(7680, Int(num(req["width"]) ?? 1440))))
  let height = Int32(max(240, min(4320, Int(num(req["height"]) ?? 900))))
  let ppi = Int32(max(72, min(400, Int(num(req["ppi"]) ?? 144))))
  let name = (req["name"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "MultiCC Virtual"

  var info = MCVirtualDisplayInfo()
  let rc = name.withCString { cName in
    MCVirtualDisplayCreate(width, height, ppi, cName, &info)
  }
  if rc == -1 {
    return ["ok": false, "error": "unsupported", "supported": false]
  }
  if rc != 0 {
    return ["ok": false, "error": "virtual-display-create-failed", "supported": true]
  }
  let createdName = cStringFromFixed(info.name)
  return [
    "ok": true,
    "supported": true,
    "displayId": Int(info.displayId),
    "width": Int(info.width),
    "height": Int(info.height),
    "ppi": Int(info.ppi),
    "name": createdName.isEmpty ? name : createdName,
  ]
}

func handleVirtualDisplayList() -> [String: Any] {
  var ownedBuf = [MCVirtualDisplayInfo](repeating: MCVirtualDisplayInfo(), count: 16)
  let ownedCount = Int(MCVirtualDisplayList(&ownedBuf, 16))
  var virtualIds = Set<UInt32>()
  var virtualList: [[String: Any]] = []
  for i in 0..<ownedCount {
    let item = ownedBuf[i]
    virtualIds.insert(item.displayId)
    virtualList.append([
      "displayId": Int(item.displayId),
      "width": Int(item.width),
      "height": Int(item.height),
      "ppi": Int(item.ppi),
      "name": cStringFromFixed(item.name),
      "isVirtual": true,
    ])
  }

  var activeIds = [CGDirectDisplayID](repeating: 0, count: 32)
  var activeCount: UInt32 = 0
  var displays: [[String: Any]] = []
  let mainId = CGMainDisplayID()
  if CGGetActiveDisplayList(32, &activeIds, &activeCount) == .success {
    for i in 0..<Int(activeCount) {
      let did = activeIds[i]
      let b = CGDisplayBounds(did)
      displays.append([
        "displayId": Int(did),
        "bounds": [Int(b.minX.rounded()), Int(b.minY.rounded()), Int(b.width.rounded()), Int(b.height.rounded())],
        "isMain": did == mainId,
        "isVirtual": virtualIds.contains(did),
      ])
    }
  }

  return [
    "ok": true,
    "supported": MCVirtualDisplaySupported() != 0,
    "virtualDisplays": virtualList,
    "displays": displays,
  ]
}

func handleVirtualDisplayDestroy(_ req: [String: Any]) -> [String: Any] {
  let targetId = UInt32(max(0, Int(num(req["displayId"]) ?? 0)))
  let destroyed = Int(MCVirtualDisplayDestroy(targetId))
  var res: [String: Any] = ["ok": true, "destroyed": destroyed]
  if targetId > 0 { res["displayId"] = Int(targetId) }
  return res
}
