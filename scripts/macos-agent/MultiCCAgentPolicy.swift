import Foundation
import AppKit
import CoreGraphics
import ApplicationServices
import CommonCrypto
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

func readSecretValue(named secretName: String, atPath path: String) -> SecretLoadResult {
  guard isValidSecretName(secretName) else {
    return .err("bad-arguments", "secretName must match ^[A-Za-z0-9_.-]{1,64}$")
  }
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

func loadSecretValue(named secretName: String) -> SecretLoadResult {
  return readSecretValue(named: secretName, atPath: resolveSecretsPath())
}

// MARK: - RFC 4648 Base32 & RFC 6238 TOTP

enum TotpAlgorithm: String {
  case sha1 = "SHA1"
  case sha256 = "SHA256"
  case sha512 = "SHA512"

  var ccAlgorithm: CCHmacAlgorithm {
    switch self {
    case .sha1: return CCHmacAlgorithm(kCCHmacAlgSHA1)
    case .sha256: return CCHmacAlgorithm(kCCHmacAlgSHA256)
    case .sha512: return CCHmacAlgorithm(kCCHmacAlgSHA512)
    }
  }

  var digestLength: Int {
    switch self {
    case .sha1: return Int(CC_SHA1_DIGEST_LENGTH)
    case .sha256: return Int(CC_SHA256_DIGEST_LENGTH)
    case .sha512: return Int(CC_SHA512_DIGEST_LENGTH)
    }
  }
}

struct TotpConfig {
  let key: [UInt8]
  let digits: Int
  let period: UInt64
  let algorithm: TotpAlgorithm
}

enum TotpParseResult {
  case ok(TotpConfig)
  case err(String, String)
}

enum SecretPayloadResult {
  case ok(value: String, isTotp: Bool)
  case err(String, String)
}

func decodeBase32(_ input: String) -> [UInt8]? {
  var output: [UInt8] = []
  var buffer: UInt32 = 0
  var bitsLeft = 0
  var dataChars = 0
  var seenPadding = false

  for byte in input.utf8 {
    // Ignore spaces, tabs, newlines, and dashes.
    if byte == 0x20 || byte == 0x09 || byte == 0x0A || byte == 0x0D || byte == 0x2D {
      continue
    }
    if byte == 0x3D { // '='
      seenPadding = true
      continue
    }
    if seenPadding {
      return nil
    }
    let val: UInt32
    if byte >= 0x41 && byte <= 0x5A { // A-Z
      val = UInt32(byte - 0x41)
    } else if byte >= 0x61 && byte <= 0x7A { // a-z
      val = UInt32(byte - 0x61)
    } else if byte >= 0x32 && byte <= 0x37 { // 2-7
      val = UInt32(byte - 0x32 + 26)
    } else {
      return nil
    }
    dataChars += 1
    buffer = (buffer << 5) | val
    bitsLeft += 5
    if bitsLeft >= 8 {
      bitsLeft -= 8
      output.append(UInt8((buffer >> UInt32(bitsLeft)) & 0xFF))
    }
  }

  // RFC 4648 forbids 1, 3, or 6 trailing Base32 symbols in an 8-symbol quantum.
  let rem = dataChars % 8
  if dataChars == 0 || rem == 1 || rem == 3 || rem == 6 || output.isEmpty {
    return nil
  }
  return output
}

func isOtpauthTotpUri(_ value: String) -> Bool {
  return value.trimmingCharacters(in: .whitespacesAndNewlines)
    .lowercased()
    .hasPrefix("otpauth://totp/")
}

func parseTotpConfig(_ raw: String) -> TotpParseResult {
  let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
  if trimmed.isEmpty {
    return .err("totp-invalid-seed", "invalid TOTP Base32 seed")
  }

  if isOtpauthTotpUri(trimmed) {
    let withoutFrag = trimmed.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? trimmed
    guard let qIdx = withoutFrag.firstIndex(of: "?") else {
      return .err("totp-invalid-uri", "invalid otpauth TOTP URI")
    }
    let queryStr = String(withoutFrag[withoutFrag.index(after: qIdx)...])
    if queryStr.isEmpty {
      return .err("totp-invalid-uri", "invalid otpauth TOTP URI")
    }

    var secretParam: String?
    var digits = 6
    var period: UInt64 = 30
    var algorithm: TotpAlgorithm = .sha1

    for part in queryStr.split(separator: "&", omittingEmptySubsequences: true) {
      let kv = part.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
      guard kv.count == 2 else { continue }
      let key = (String(kv[0]).removingPercentEncoding ?? String(kv[0])).lowercased()
      let val = String(kv[1]).removingPercentEncoding ?? String(kv[1])
      switch key {
      case "secret":
        secretParam = val
      case "digits":
        guard let d = Int(val), d >= 6, d <= 8 else {
          return .err("totp-invalid-params", "TOTP digits must be between 6 and 8")
        }
        digits = d
      case "period":
        guard let p = UInt64(val), p >= 1, p <= 300 else {
          return .err("totp-invalid-params", "TOTP period must be between 1 and 300 seconds")
        }
        period = p
      case "algorithm":
        switch val.uppercased() {
        case "SHA1", "SHA-1": algorithm = .sha1
        case "SHA256", "SHA-256": algorithm = .sha256
        case "SHA512", "SHA-512": algorithm = .sha512
        default:
          return .err("totp-unsupported-algorithm", "unsupported TOTP algorithm")
        }
      default:
        break
      }
    }

    guard let rawSeed = secretParam, !rawSeed.isEmpty else {
      return .err("totp-invalid-uri", "otpauth TOTP URI missing secret parameter")
    }
    guard let keyBytes = decodeBase32(rawSeed) else {
      return .err("totp-invalid-seed", "invalid TOTP Base32 seed")
    }
    return .ok(TotpConfig(key: keyBytes, digits: digits, period: period, algorithm: algorithm))
  }

  guard let keyBytes = decodeBase32(trimmed) else {
    return .err("totp-invalid-seed", "invalid TOTP Base32 seed")
  }
  return .ok(TotpConfig(key: keyBytes, digits: 6, period: 30, algorithm: .sha1))
}

func computeTotpCode(key: [UInt8], digits: Int, period: UInt64, algorithm: TotpAlgorithm, timestamp: UInt64) -> String {
  var counterBE = (timestamp / period).bigEndian
  let digestLen = algorithm.digestLength
  var digest = [UInt8](repeating: 0, count: digestLen)
  key.withUnsafeBytes { keyPtr in
    withUnsafeBytes(of: &counterBE) { msgPtr in
      CCHmac(algorithm.ccAlgorithm, keyPtr.baseAddress, key.count, msgPtr.baseAddress, 8, &digest)
    }
  }
  let offset = Int(digest[digestLen - 1] & 0x0F)
  let binary: UInt32 =
    (UInt32(digest[offset] & 0x7F) << 24) |
    (UInt32(digest[offset + 1]) << 16) |
    (UInt32(digest[offset + 2]) << 8) |
    UInt32(digest[offset + 3])
  var modulus: UInt32 = 1
  for _ in 0..<digits { modulus *= 10 }
  let code = binary % modulus
  return String(format: "%0*u", digits, code)
}

func generateTotp(from raw: String, timestamp: UInt64? = nil) -> SecretLoadResult {
  switch parseTotpConfig(raw) {
  case .err(let code, let msg):
    return .err(code, msg)
  case .ok(let cfg):
    let ts = timestamp ?? UInt64(max(0, Int64(Date().timeIntervalSince1970)))
    let code = computeTotpCode(
      key: cfg.key,
      digits: cfg.digits,
      period: cfg.period,
      algorithm: cfg.algorithm,
      timestamp: ts
    )
    return .ok(code)
  }
}

func resolveSecretPayload(rawValue: String, forceTotp: Bool, timestamp: UInt64? = nil) -> SecretPayloadResult {
  let useTotp = forceTotp || isOtpauthTotpUri(rawValue)
  if !useTotp {
    return .ok(value: rawValue, isTotp: false)
  }
  switch generateTotp(from: rawValue, timestamp: timestamp) {
  case .ok(let code): return .ok(value: code, isTotp: true)
  case .err(let code, let msg): return .err(code, msg)
  }
}

func secretInjectionResponse(secretName: String, totp: Bool, length: Int, element: String? = nil) -> [String: Any] {
  // Never echo or log the secret value, seed, URI, or generated OTP code.
  var res: [String: Any] = ["ok": true, "secret": secretName, "totp": totp, "length": length]
  if let el = element {
    res["element"] = el
  }
  return res
}

func handleTypeSecret(_ req: [String: Any], session: String) -> [String: Any] {
  guard let secretName = req["secretName"] as? String else {
    return refused("bad-arguments", "secretName is required")
  }
  let requestedTotp = (req["totp"] as? Bool) ?? false
  let rawSecretValue: String
  switch loadSecretValue(named: secretName) {
  case .ok(let v): rawSecretValue = v
  case .err(let code, let msg): return refused(code, msg, retrySafe: false)
  }
  let secretValue: String
  let isTotp: Bool
  switch resolveSecretPayload(rawValue: rawSecretValue, forceTotp: requestedTotp) {
  case .ok(let v, let t):
    secretValue = v
    isTotp = t
  case .err(let code, let msg):
    return refused(code, msg, retrySafe: false)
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
    return secretInjectionResponse(secretName: secretName, totp: isTotp, length: secretValue.count)
  }
}

func handleSetSecret(_ req: [String: Any], session: String) -> [String: Any] {
  guard let secretName = req["secretName"] as? String else {
    return refused("bad-arguments", "secretName is required")
  }
  let requestedTotp = (req["totp"] as? Bool) ?? false
  let rawSecretValue: String
  switch loadSecretValue(named: secretName) {
  case .ok(let v): rawSecretValue = v
  case .err(let code, let msg): return refused(code, msg, retrySafe: false)
  }
  let secretValue: String
  let isTotp: Bool
  switch resolveSecretPayload(rawValue: rawSecretValue, forceTotp: requestedTotp) {
  case .ok(let v, let t):
    secretValue = v
    isTotp = t
  case .err(let code, let msg):
    return refused(code, msg, retrySafe: false)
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
      return secretInjectionResponse(secretName: secretName, totp: isTotp, length: secretValue.count, element: el.id)
    }
  }
}

// MARK: - Deterministic TOTP & Security Self-Tests

func runTotpSelfTests() -> [String: Any] {
  var checks: [[String: Any]] = []
  var passed = 0

  func record(_ name: String, _ ok: Bool, detail: String? = nil) {
    if ok { passed += 1 }
    var entry: [String: Any] = ["name": name, "passed": ok]
    if let d = detail { entry["detail"] = d }
    checks.append(entry)
  }

  // 1. Official RFC 6238 SHA-1 test vectors (key = "12345678901234567890")
  let sha1Key = Array("12345678901234567890".utf8)
  let sha1Vectors: [(String, UInt64, String)] = [
    ("rfc6238_sha1_t59", 59, "94287082"),
    ("rfc6238_sha1_t1111111109", 1_111_111_109, "07081804"),
    ("rfc6238_sha1_t1234567890", 1_234_567_890, "89005924"),
  ]
  for (name, ts, expected) in sha1Vectors {
    let actual = computeTotpCode(key: sha1Key, digits: 8, period: 30, algorithm: .sha1, timestamp: ts)
    record(name, actual == expected)
  }

  // 2. Official RFC 6238 SHA-256 test vector (32-byte key) at T=59 -> "46119246"
  let sha256Key = Array("12345678901234567890123456789012".utf8)
  let sha256Actual = computeTotpCode(key: sha256Key, digits: 8, period: 30, algorithm: .sha256, timestamp: 59)
  record("rfc6238_sha256_t59", sha256Actual == "46119246")

  // 3. Official RFC 6238 SHA-512 test vector (64-byte key) at T=59 -> "90693936"
  let sha512Key = Array("1234567890123456789012345678901234567890123456789012345678901234".utf8)
  let sha512Actual = computeTotpCode(key: sha512Key, digits: 8, period: 30, algorithm: .sha512, timestamp: 59)
  record("rfc6238_sha512_t59", sha512Actual == "90693936")

  // 4. Raw Base32 (case-insensitive, spaces/dashes, optional padding) + otpauth://totp/ URI parsing
  let sha1Base32Formatted = "gezd-gnbv gy3t-qojq gezd-gnbv gy3t-qojq"
  var rawBase32Ok = false
  if case .ok(let code) = generateTotp(from: sha1Base32Formatted, timestamp: 59), code == "287082" {
    rawBase32Ok = true
  }
  record("base32_flexible_raw_seed", rawBase32Ok)

  let uriSha1 = "otpauth://totp/Example:alice@example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Example&algorithm=SHA1&digits=8&period=30"
  let uriSha256 = "otpauth://totp/Example:bob@example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZA%3D%3D%3D%3D&algorithm=SHA256&digits=8&period=30"
  var uriOk = false
  if case .ok(let c1, let t1) = resolveSecretPayload(rawValue: uriSha1, forceTotp: false, timestamp: 59),
     case .ok(let c2, let t2) = resolveSecretPayload(rawValue: uriSha256, forceTotp: false, timestamp: 59),
     t1, t2, c1 == "94287082", c2 == "46119246" {
    uriOk = true
  }
  record("otpauth_uri_parsing", uriOk)

  // 5. Malformed Base32 & unsupported algorithm redaction (errors must never leak seed/URI)
  let badSeed = "BAD!SEED!9999!SENTINEL"
  let badUri = "otpauth://totp/Test?secret=GEZDGNBVGY3TQOJQ&algorithm=MD5&issuer=SECRET_URI_SENTINEL"
  var redactionOk = false
  if case .err(let c1, let m1) = generateTotp(from: badSeed, timestamp: 59),
     case .err(let c2, let m2) = generateTotp(from: badUri, timestamp: 59) {
    let combined1 = "\(c1) \(m1)"
    let combined2 = "\(c2) \(m2)"
    redactionOk = !combined1.contains(badSeed) &&
                  !combined1.contains("SENTINEL") &&
                  !combined2.contains("GEZDGNBV") &&
                  !combined2.contains("SECRET_URI_SENTINEL") &&
                  !combined2.contains("otpauth://")
  }
  record("malformed_base32_redaction", redactionOk)

  // 6. Symlink vault refusal (readSecretValue must reject symlinked secrets.json)
  let tmpDir = NSTemporaryDirectory() + "multicc-totp-selftest-\(UUID().uuidString)"
  var symlinkOk = false
  do {
    try FileManager.default.createDirectory(atPath: tmpDir, withIntermediateDirectories: true)
    let realVault = "\(tmpDir)/secrets.json"
    let linkVault = "\(tmpDir)/secrets-link.json"
    let payload = "[{\"name\":\"DEMO_2FA\",\"value\":\"GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ\"}]"
    try payload.write(toFile: realVault, atomically: true, encoding: .utf8)
    try FileManager.default.createSymbolicLink(atPath: linkVault, withDestinationPath: realVault)

    var regularReadOk = false
    if case .ok(let v) = readSecretValue(named: "DEMO_2FA", atPath: realVault),
       v == "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ" {
      regularReadOk = true
    }
    var symlinkRefused = false
    if case .err(let code, _) = readSecretValue(named: "DEMO_2FA", atPath: linkVault),
       code == "secret-symlink-refused" {
      symlinkRefused = true
    }
    symlinkOk = regularReadOk && symlinkRefused
  } catch {
    symlinkOk = false
  }
  try? FileManager.default.removeItem(atPath: tmpDir)
  record("symlink_vault_refusal", symlinkOk)

  // 7. Response redaction check (JSON contains neither seed nor generated OTP code)
  var responseRedactedOk = false
  if case .ok(let code, let isTotp) = resolveSecretPayload(rawValue: uriSha1, forceTotp: true, timestamp: 59) {
    let resp = secretInjectionResponse(secretName: "DEMO_2FA", totp: isTotp, length: code.count)
    if let jsonData = try? JSONSerialization.data(withJSONObject: resp, options: [.sortedKeys]),
       let jsonStr = String(data: jsonData, encoding: .utf8) {
      responseRedactedOk =
        (resp["ok"] as? Bool == true) &&
        (resp["totp"] as? Bool == true) &&
        (resp["length"] as? Int == 8) &&
        !jsonStr.contains("GEZDGNBV") &&
        !jsonStr.contains(uriSha1) &&
        !jsonStr.contains(code)
    }
  }
  record("response_redaction", responseRedactedOk)

  let total = checks.count
  return [
    "ok": passed == total,
    "passed": passed,
    "total": total,
    "checks": checks,
  ]
}

// MARK: - Non-Destructive CGVirtualDisplay Runtime Probe

func probeVirtualDisplay() -> [String: Any] {
  let classes: [String: Bool] = [
    "CGVirtualDisplay": NSClassFromString("CGVirtualDisplay") != nil,
    "CGVirtualDisplayDescriptor": NSClassFromString("CGVirtualDisplayDescriptor") != nil,
    "CGVirtualDisplaySettings": NSClassFromString("CGVirtualDisplaySettings") != nil,
    "CGVirtualDisplayMode": NSClassFromString("CGVirtualDisplayMode") != nil,
  ]
  let supported = vd_is_supported() != 0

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
      ])
    }
  }

  #if arch(arm64)
  let arch = "arm64"
  #elseif arch(x86_64)
  let arch = "x86_64"
  #else
  let arch = "unknown"
  #endif

  return [
    "ok": true,
    "supported": supported,
    "classes": classes,
    "activeDisplayCount": Int(activeCount),
    "displays": displays,
    "macOSVersion": ProcessInfo.processInfo.operatingSystemVersionString,
    "arch": arch,
    "nonDestructive": true,
  ]
}

// MARK: - StateAct Finish Gate: verify op (P2-6)

func handleVerify(_ req: [String: Any]) -> [String: Any] {
  let frontAppExpect = (req["frontApp"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
  let titleExpect = (req["windowTitleContains"] as? String)
  let elemQuery = (req["elementQuery"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
  let filePath = (req["fileExists"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
  let timeoutMs = max(0, min(15_000, intExact(req["timeoutMs"]) ?? Int(num(req["timeoutMs"]) ?? 0)))
  let pollMs = max(25, min(500, intExact(req["pollMs"]) ?? 60))

  func evaluateOnce() -> (allPassed: Bool, checks: [[String: Any]]) {
    var checks: [[String: Any]] = []
    var allPassed = true

    let front = NSWorkspace.shared.frontmostApplication
    let frontName = front?.localizedName ?? ""
    let frontBundle = front?.bundleIdentifier ?? ""

    if let expected = frontAppExpect, !expected.isEmpty {
      let needle = expected.lowercased()
      let bLast = frontBundle.lowercased().split(separator: ".").last.map(String.init) ?? ""
      var matched = frontBundle.lowercased() == needle ||
                    frontName.lowercased() == needle ||
                    bLast == needle ||
                    frontName.lowercased().contains(needle)
      if !matched, let fPid = front?.processIdentifier {
        for cand in expandAppCandidates(expected) {
          if let rPid = resolveApp(cand), rPid == fPid {
            matched = true
            break
          }
        }
      }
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
      ? (expandAppCandidates(frontAppExpect!).lazy.compactMap { resolveApp($0) }.first ?? front?.processIdentifier)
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

    return (allPassed, checks)
  }

  let start = Date()
  var (allPassed, checks) = evaluateOnce()
  if checks.isEmpty {
    return refused("bad-arguments", "verify requires at least one of: frontApp, windowTitleContains, elementQuery, fileExists")
  }

  if !allPassed && timeoutMs > 0 {
    let deadline = start.addingTimeInterval(Double(timeoutMs) / 1000.0)
    while !allPassed && Date() < deadline {
      if control.isHalted { break }
      let remainingMs = Int((deadline.timeIntervalSinceNow * 1000.0).rounded())
      if remainingMs <= 0 { break }
      usleep(UInt32(min(pollMs, max(1, remainingMs)) * 1000))
      if control.isHalted { break }
      (allPassed, checks) = evaluateOnce()
    }
  }

  var reply: [String: Any] = ["ok": true, "passed": allPassed, "checks": checks]
  if timeoutMs > 0 {
    reply["elapsedMs"] = Int((Date().timeIntervalSince(start) * 1000.0).rounded())
  }
  return reply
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
