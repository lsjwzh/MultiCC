import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:http/http.dart' as http;

import '../i18n.dart';
import 'connection_probe_service.dart';

/// Layered network stack steps executed by [ConnectionDiagnosticService].
enum DiagnosticStepId {
  address,
  dns,
  tcp,
  tls,
  http,
  internet,
}

enum DiagnosticStepStatus {
  passed,
  warning,
  failed,
  skipped,
}

/// Root-cause attribution derived from the layered probes.
enum DiagnosticIssueKind {
  healthy,
  invalidAddress,
  insecureAddress,
  deviceOffline,
  dnsSystemFailure,
  dnsNotFound,
  dnsProxyFakeIp,
  ipv6RoutingIssue,
  tcpRefused,
  tcpTimeout,
  tlsCertificateMismatch,
  tlsHandshakeFailed,
  captivePortal,
  upstreamGatewayError,
  serverBooting,
  authFailed,
  notMulticc,
  incompatible,
  unknown,
}

class DiagnosticStep {
  final DiagnosticStepId id;
  final DiagnosticStepStatus status;
  final String detail;
  final int? latencyMs;

  const DiagnosticStep({
    required this.id,
    required this.status,
    required this.detail,
    this.latencyMs,
  });

  String get label => switch (id) {
    DiagnosticStepId.address => t('connDiagStepAddress'),
    DiagnosticStepId.dns => t('connDiagStepDns'),
    DiagnosticStepId.tcp => t('connDiagStepTcp'),
    DiagnosticStepId.tls => t('connDiagStepTls'),
    DiagnosticStepId.http => t('connDiagStepHttp'),
    DiagnosticStepId.internet => t('connDiagStepInternet'),
  };

  String get statusLabel => switch (status) {
    DiagnosticStepStatus.passed => t('connDiagStatusPass'),
    DiagnosticStepStatus.warning => t('connDiagStatusWarn'),
    DiagnosticStepStatus.failed => t('connDiagStatusFail'),
    DiagnosticStepStatus.skipped => t('connDiagStatusSkip'),
  };
}

class DohQueryResult {
  /// Whether any DoH endpoint responded with a valid DNS JSON payload.
  final bool reachable;

  /// DNS RCODE (0 = NOERROR, 3 = NXDOMAIN). Null if DoH could not be reached.
  final int? rcode;

  /// Resolved IP strings (A / AAAA records).
  final List<String> addresses;

  /// Which DoH resolver answered (e.g. `223.5.5.5` or `1.1.1.1`).
  final String? provider;

  const DohQueryResult({
    required this.reachable,
    this.rcode,
    this.addresses = const [],
    this.provider,
  });

  bool get isNxdomain => reachable && rcode == 3;
}

class ConnectionDiagnosticReport {
  final String targetHost;
  final bool isLanTarget;
  final DateTime timestamp;
  final DiagnosticIssueKind issue;
  final List<DiagnosticStep> steps;
  final List<String> resolvedIps;
  final List<String> dohIps;
  final bool fakeIpDetected;
  final int? httpStatusCode;
  final String? rawError;

  const ConnectionDiagnosticReport({
    required this.targetHost,
    required this.isLanTarget,
    required this.timestamp,
    required this.issue,
    required this.steps,
    this.resolvedIps = const [],
    this.dohIps = const [],
    this.fakeIpDetected = false,
    this.httpStatusCode,
    this.rawError,
  });

  bool get isHealthy => issue == DiagnosticIssueKind.healthy;

  String get headline {
    final code = httpStatusCode?.toString() ?? '5xx';
    return switch (issue) {
      DiagnosticIssueKind.healthy => t('connDiagIssueHealthyTitle'),
      DiagnosticIssueKind.invalidAddress => t('connDiagIssueInvalidAddressTitle'),
      DiagnosticIssueKind.insecureAddress => t('connDiagIssueInsecureAddressTitle'),
      DiagnosticIssueKind.deviceOffline => t('connDiagIssueDeviceOfflineTitle'),
      DiagnosticIssueKind.dnsSystemFailure => t('connDiagIssueDnsSystemFailureTitle'),
      DiagnosticIssueKind.dnsNotFound => t('connDiagIssueDnsNotFoundTitle'),
      DiagnosticIssueKind.dnsProxyFakeIp => t('connDiagIssueDnsProxyFakeIpTitle'),
      DiagnosticIssueKind.ipv6RoutingIssue => t('connDiagIssueIpv6RoutingTitle'),
      DiagnosticIssueKind.tcpRefused => isLanTarget
          ? t('connDiagIssueTcpRefusedLanTitle')
          : t('connDiagIssueTcpRefusedPublicTitle'),
      DiagnosticIssueKind.tcpTimeout => isLanTarget
          ? t('connDiagIssueTcpTimeoutLanTitle')
          : t('connDiagIssueTcpTimeoutPublicTitle'),
      DiagnosticIssueKind.tlsCertificateMismatch =>
        t('connDiagIssueTlsCertMismatchTitle'),
      DiagnosticIssueKind.tlsHandshakeFailed =>
        t('connDiagIssueTlsHandshakeTitle'),
      DiagnosticIssueKind.captivePortal => t('connDiagIssueCaptivePortalTitle'),
      DiagnosticIssueKind.upstreamGatewayError =>
        t('connDiagIssueUpstreamGatewayTitle', {'code': code}),
      DiagnosticIssueKind.serverBooting => t('connDiagIssueServerBootingTitle'),
      DiagnosticIssueKind.authFailed => t('connDiagIssueAuthFailedTitle'),
      DiagnosticIssueKind.notMulticc => t('connDiagIssueNotMulticcTitle'),
      DiagnosticIssueKind.incompatible => t('connDiagIssueIncompatibleTitle'),
      DiagnosticIssueKind.unknown => t('connDiagIssueUnknownTitle'),
    };
  }

  String get suggestion {
    final code = httpStatusCode?.toString() ?? '401/403';
    return switch (issue) {
      DiagnosticIssueKind.healthy => t('connDiagIssueHealthyHint'),
      DiagnosticIssueKind.invalidAddress => t('connDiagIssueInvalidAddressHint'),
      DiagnosticIssueKind.insecureAddress => t('connDiagIssueInsecureAddressHint'),
      DiagnosticIssueKind.deviceOffline => t('connDiagIssueDeviceOfflineHint'),
      DiagnosticIssueKind.dnsSystemFailure => t('connDiagIssueDnsSystemFailureHint'),
      DiagnosticIssueKind.dnsNotFound => t('connDiagIssueDnsNotFoundHint'),
      DiagnosticIssueKind.dnsProxyFakeIp => t('connDiagIssueDnsProxyFakeIpHint'),
      DiagnosticIssueKind.ipv6RoutingIssue => t('connDiagIssueIpv6RoutingHint'),
      DiagnosticIssueKind.tcpRefused => isLanTarget
          ? t('connDiagIssueTcpRefusedLanHint')
          : t('connDiagIssueTcpRefusedPublicHint'),
      DiagnosticIssueKind.tcpTimeout => isLanTarget
          ? t('connDiagIssueTcpTimeoutLanHint')
          : t('connDiagIssueTcpTimeoutPublicHint'),
      DiagnosticIssueKind.tlsCertificateMismatch =>
        t('connDiagIssueTlsCertMismatchHint'),
      DiagnosticIssueKind.tlsHandshakeFailed =>
        t('connDiagIssueTlsHandshakeHint'),
      DiagnosticIssueKind.captivePortal => t('connDiagIssueCaptivePortalHint'),
      DiagnosticIssueKind.upstreamGatewayError =>
        t('connDiagIssueUpstreamGatewayHint'),
      DiagnosticIssueKind.serverBooting => t('connDiagIssueServerBootingHint'),
      DiagnosticIssueKind.authFailed =>
        t('connDiagIssueAuthFailedHint', {'code': code}),
      DiagnosticIssueKind.notMulticc => t('connDiagIssueNotMulticcHint'),
      DiagnosticIssueKind.incompatible => t('connDiagIssueIncompatibleHint'),
      DiagnosticIssueKind.unknown => t('connDiagIssueUnknownHint'),
    };
  }

  String toCopyableText() {
    final buf = StringBuffer()
      ..writeln('MultiCC Connection Diagnostics')
      ..writeln('Time: ${timestamp.toIso8601String()}')
      ..writeln('Target: $targetHost (LAN: $isLanTarget)')
      ..writeln('Issue: ${issue.name} — $headline')
      ..writeln('Suggestion: $suggestion');
    if (resolvedIps.isNotEmpty) {
      buf.writeln('System DNS IPs: ${resolvedIps.join(', ')}');
    }
    if (dohIps.isNotEmpty) {
      buf.writeln('DoH IPs: ${dohIps.join(', ')}');
    }
    if (fakeIpDetected) {
      buf.writeln('Fake-IP detected: true (198.18.0.0/15)');
    }
    if (httpStatusCode != null) {
      buf.writeln('HTTP Status: $httpStatusCode');
    }
    buf.writeln('Steps:');
    for (final step in steps) {
      final ms = step.latencyMs != null ? ' [${step.latencyMs}ms]' : '';
      buf.writeln('  - ${step.id.name}: ${step.status.name}$ms — ${step.detail}');
    }
    if (rawError != null && rawError!.isNotEmpty) {
      buf.writeln('Raw error: $rawError');
    }
    return buf.toString().trimRight();
  }
}

typedef DnsLookupFn = Future<List<InternetAddress>> Function(String host);
typedef DohQueryFn = Future<DohQueryResult> Function(String host);
typedef TcpConnectFn =
    Future<void> Function(InternetAddress address, int port, Duration timeout);
typedef TlsConnectFn =
    Future<void> Function(String host, int port, Duration timeout);
typedef InternetCheckFn = Future<bool> Function(Duration timeout);

/// Layered connection diagnostics using pure `dart:io` + `package:http`.
///
/// Probes bottom-up (Address -> DNS/Fake-IP/DoH -> TCP/IPv4-IPv6 -> TLS ->
/// MultiCC HTTP endpoints -> Internet baseline on failure) and attributes the
/// failure to a concrete root cause with actionable user guidance.
class ConnectionDiagnosticService {
  final DnsLookupFn _dnsLookup;
  final DohQueryFn? _dohQueryOverride;
  final TcpConnectFn _tcpConnect;
  final TlsConnectFn _tlsConnect;
  final InternetCheckFn? _internetCheckOverride;
  final http.Client _httpClient;
  final bool _ownsHttpClient;
  final Duration stepTimeout;

  ConnectionDiagnosticService({
    DnsLookupFn? dnsLookup,
    DohQueryFn? dohQuery,
    TcpConnectFn? tcpConnect,
    TlsConnectFn? tlsConnect,
    InternetCheckFn? internetCheck,
    http.Client? httpClient,
    this.stepTimeout = const Duration(seconds: 3),
  }) : _dnsLookup = dnsLookup ?? _defaultDnsLookup,
       _dohQueryOverride = dohQuery,
       _tcpConnect = tcpConnect ?? _defaultTcpConnect,
       _tlsConnect = tlsConnect ?? _defaultTlsConnect,
       _internetCheckOverride = internetCheck,
       _httpClient = httpClient ?? http.Client(),
       _ownsHttpClient = httpClient == null;

  void close() {
    if (_ownsHttpClient) _httpClient.close();
  }

  /// Returns true if [address] is in RFC 2544 `198.18.0.0/15`, the standard
  /// Fake-IP pool used by Clash / Mihomo / Shadowrocket / Surge / sing-box.
  static bool isFakeIp(InternetAddress address) {
    if (address.type != InternetAddressType.IPv4) return false;
    final b = address.rawAddress;
    return b.length == 4 && b[0] == 198 && (b[1] == 18 || b[1] == 19);
  }

  static bool isPrivateHost(String host) {
    final normalized = host.toLowerCase();
    if (normalized == 'localhost' || normalized.endsWith('.local')) return true;
    final address = InternetAddress.tryParse(normalized);
    if (address == null) return false;
    if (address.isLoopback || address.isLinkLocal) return true;
    final bytes = address.rawAddress;
    if (address.type == InternetAddressType.IPv4 && bytes.length == 4) {
      return bytes[0] == 10 ||
          (bytes[0] == 172 && bytes[1] >= 16 && bytes[1] <= 31) ||
          (bytes[0] == 192 && bytes[1] == 168) ||
          (bytes[0] == 100 && bytes[1] >= 64 && bytes[1] <= 127);
    }
    return bytes.length == 16 && (bytes[0] & 0xfe) == 0xfc;
  }

  static Uri? normalizeOrigin(String value) {
    var input = value.trim();
    if (input.isEmpty) return null;
    if (!input.contains('://')) input = 'http://$input';
    Uri uri;
    try {
      uri = Uri.parse(input);
    } catch (_) {
      return null;
    }
    if ((uri.scheme != 'http' && uri.scheme != 'https') ||
        uri.host.isEmpty ||
        uri.userInfo.isNotEmpty ||
        uri.query.isNotEmpty ||
        uri.fragment.isNotEmpty ||
        (uri.path.isNotEmpty && uri.path != '/')) {
      return null;
    }
    return uri.replace(path: '', query: null, fragment: null);
  }

  /// Runs a full bottom-up diagnostic check against [host].
  Future<ConnectionDiagnosticReport> diagnose({
    required String host,
    String token = '',
  }) async {
    final now = DateTime.now();
    final steps = <DiagnosticStep>[];
    final origin = normalizeOrigin(host);
    if (origin == null) {
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.address,
          status: DiagnosticStepStatus.failed,
          detail: 'Invalid URL: ${host.trim()}',
        ),
      );
      return ConnectionDiagnosticReport(
        targetHost: host.trim(),
        isLanTarget: false,
        timestamp: now,
        issue: DiagnosticIssueKind.invalidAddress,
        steps: steps,
      );
    }

    final targetUrl = origin.toString().replaceFirst(RegExp(r'/$'), '');
    final isLan = isPrivateHost(origin.host);
    final port = origin.hasPort
        ? origin.port
        : (origin.scheme == 'https' ? 443 : 80);

    if (origin.scheme == 'http' && !isLan) {
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.address,
          status: DiagnosticStepStatus.failed,
          detail: 'Plain HTTP rejected for public host ${origin.host}',
        ),
      );
      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: false,
        timestamp: now,
        issue: DiagnosticIssueKind.insecureAddress,
        steps: steps,
      );
    }

    steps.add(
      DiagnosticStep(
        id: DiagnosticStepId.address,
        status: DiagnosticStepStatus.passed,
        detail: '${origin.scheme.toUpperCase()} ${origin.host}:$port',
      ),
    );

    // ── Step 2: DNS resolution (+ Fake-IP detection & DoH cross-check) ──────
    final literalIp = InternetAddress.tryParse(origin.host);
    var resolvedAddresses = <InternetAddress>[];
    var resolvedIpStrings = <String>[];
    var dohIps = <String>[];
    var fakeIpDetected = false;
    var dohProvedInternet = false;
    String? dnsError;

    if (literalIp != null) {
      resolvedAddresses = [literalIp];
      resolvedIpStrings = [literalIp.address];
      fakeIpDetected = isFakeIp(literalIp);
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.dns,
          status: fakeIpDetected
              ? DiagnosticStepStatus.warning
              : DiagnosticStepStatus.passed,
          detail: fakeIpDetected
              ? 'IP ${literalIp.address} (Fake-IP 198.18.0.0/15)'
              : 'Direct IP ${literalIp.address}',
          latencyMs: 0,
        ),
      );
    } else {
      final sw = Stopwatch()..start();
      try {
        resolvedAddresses = await _dnsLookup(origin.host).timeout(stepTimeout);
        sw.stop();
        resolvedIpStrings = resolvedAddresses.map((a) => a.address).toList();
        fakeIpDetected = resolvedAddresses.any(isFakeIp);
      } catch (e) {
        sw.stop();
        dnsError = _compactError(e);
      }

      if (resolvedAddresses.isEmpty) {
        // System DNS failed — cross-check with IP-literal DoH for public hosts.
        DohQueryResult? doh;
        if (!isLan) {
          doh = await _runDohQuery(origin.host);
          dohIps = doh.addresses;
          dohProvedInternet = doh.reachable;
        }
        final detailParts = <String>[
          dnsError ?? 'No DNS records returned',
          if (doh != null && doh.addresses.isNotEmpty)
            'DoH (${doh.provider ?? 'public'}) -> ${doh.addresses.take(3).join(', ')}'
          else if (doh != null && doh.isNxdomain)
            'DoH (${doh.provider ?? 'public'}) -> NXDOMAIN'
          else if (doh != null && !doh.reachable)
            'DoH unreachable',
        ];
        steps.add(
          DiagnosticStep(
            id: DiagnosticStepId.dns,
            status: DiagnosticStepStatus.failed,
            detail: detailParts.join(' · '),
            latencyMs: sw.elapsedMilliseconds,
          ),
        );

        final online = await _recordInternetStep(
          steps,
          alreadyOnline: dohProvedInternet,
          onlineNote: doh?.provider != null
              ? 'DoH ${doh!.provider} reachable'
              : null,
        );

        final DiagnosticIssueKind issue;
        if (!isLan && !online) {
          issue = DiagnosticIssueKind.deviceOffline;
        } else if (doh != null && doh.isNxdomain) {
          issue = DiagnosticIssueKind.dnsNotFound;
        } else {
          issue = DiagnosticIssueKind.dnsSystemFailure;
        }

        return ConnectionDiagnosticReport(
          targetHost: targetUrl,
          isLanTarget: isLan,
          timestamp: now,
          issue: issue,
          steps: steps,
          resolvedIps: resolvedIpStrings,
          dohIps: dohIps,
          rawError: dnsError,
        );
      }

      // System DNS succeeded. If Fake-IP was detected on a public domain, also
      // query DoH so the report shows the real IP alongside the Fake-IP.
      if (fakeIpDetected && !isLan) {
        final doh = await _runDohQuery(origin.host);
        dohIps = doh.addresses;
        dohProvedInternet = doh.reachable;
      }

      final dnsDetail = <String>[
        resolvedIpStrings.take(3).join(', '),
        if (fakeIpDetected) 'Fake-IP 198.18.0.0/15',
        if (dohIps.isNotEmpty) 'DoH: ${dohIps.take(2).join(', ')}',
      ].join(' · ');

      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.dns,
          status: fakeIpDetected
              ? DiagnosticStepStatus.warning
              : DiagnosticStepStatus.passed,
          detail: dnsDetail,
          latencyMs: sw.elapsedMilliseconds,
        ),
      );
    }

    // ── Step 3: TCP connect (with IPv6 vs IPv4 fallback comparison) ─────────
    final primaryIp = resolvedAddresses.first;
    final ipv4Fallback = primaryIp.type == InternetAddressType.IPv6
        ? resolvedAddresses
            .where((a) => a.type == InternetAddressType.IPv4)
            .firstOrNull
        : null;

    final tcpSw = Stopwatch()..start();
    Object? tcpError;
    try {
      await _tcpConnect(primaryIp, port, stepTimeout);
      tcpSw.stop();
    } catch (e) {
      tcpSw.stop();
      tcpError = e;
    }

    if (tcpError != null) {
      // If IPv6 failed, check whether IPv4 actually works.
      if (ipv4Fallback != null) {
        final v4Sw = Stopwatch()..start();
        try {
          await _tcpConnect(ipv4Fallback, port, stepTimeout);
          v4Sw.stop();
          steps.add(
            DiagnosticStep(
              id: DiagnosticStepId.tcp,
              status: DiagnosticStepStatus.warning,
              detail:
                  'IPv6 ${primaryIp.address}:$port failed (${_compactError(tcpError)}), '
                  'but IPv4 ${ipv4Fallback.address}:$port connected (${v4Sw.elapsedMilliseconds}ms)',
              latencyMs: tcpSw.elapsedMilliseconds,
            ),
          );
          return ConnectionDiagnosticReport(
            targetHost: targetUrl,
            isLanTarget: isLan,
            timestamp: now,
            issue: DiagnosticIssueKind.ipv6RoutingIssue,
            steps: steps,
            resolvedIps: resolvedIpStrings,
            dohIps: dohIps,
            fakeIpDetected: fakeIpDetected,
            rawError: _compactError(tcpError),
          );
        } catch (_) {
          v4Sw.stop();
        }
      }

      final compactTcpErr = _compactError(tcpError);
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.tcp,
          status: DiagnosticStepStatus.failed,
          detail: '${primaryIp.address}:$port · $compactTcpErr',
          latencyMs: tcpSw.elapsedMilliseconds,
        ),
      );

      final refused = _isConnectionRefused(tcpError);
      final netUnreachable = _isNetworkUnreachable(tcpError);
      final online = refused
          ? true // Connection refused proves the route/host responded with RST.
          : await _recordInternetStep(steps, alreadyOnline: dohProvedInternet);

      final DiagnosticIssueKind issue;
      if (fakeIpDetected && !isLan) {
        issue = DiagnosticIssueKind.dnsProxyFakeIp;
      } else if ((!isLan && !online) || (netUnreachable && !online)) {
        issue = DiagnosticIssueKind.deviceOffline;
      } else if (refused) {
        issue = DiagnosticIssueKind.tcpRefused;
      } else {
        issue = DiagnosticIssueKind.tcpTimeout;
      }

      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: isLan,
        timestamp: now,
        issue: issue,
        steps: steps,
        resolvedIps: resolvedIpStrings,
        dohIps: dohIps,
        fakeIpDetected: fakeIpDetected,
        rawError: compactTcpErr,
      );
    }

    steps.add(
      DiagnosticStep(
        id: DiagnosticStepId.tcp,
        status: DiagnosticStepStatus.passed,
        detail: '${primaryIp.address}:$port',
        latencyMs: tcpSw.elapsedMilliseconds,
      ),
    );

    // ── Step 4: TLS handshake (HTTPS only) ──────────────────────────────────
    if (origin.scheme == 'https') {
      final tlsSw = Stopwatch()..start();
      try {
        await _tlsConnect(origin.host, port, stepTimeout);
        tlsSw.stop();
        steps.add(
          DiagnosticStep(
            id: DiagnosticStepId.tls,
            status: DiagnosticStepStatus.passed,
            detail: 'HTTPS TLS OK (${origin.host})',
            latencyMs: tlsSw.elapsedMilliseconds,
          ),
        );
      } catch (e) {
        tlsSw.stop();
        final compactTlsErr = _compactError(e);
        steps.add(
          DiagnosticStep(
            id: DiagnosticStepId.tls,
            status: DiagnosticStepStatus.failed,
            detail: compactTlsErr,
            latencyMs: tlsSw.elapsedMilliseconds,
          ),
        );
        final issue = fakeIpDetected && !isLan
            ? DiagnosticIssueKind.dnsProxyFakeIp
            : _isCertMismatch(e)
            ? DiagnosticIssueKind.tlsCertificateMismatch
            : DiagnosticIssueKind.tlsHandshakeFailed;
        return ConnectionDiagnosticReport(
          targetHost: targetUrl,
          isLanTarget: isLan,
          timestamp: now,
          issue: issue,
          steps: steps,
          resolvedIps: resolvedIpStrings,
          dohIps: dohIps,
          fakeIpDetected: fakeIpDetected,
          rawError: compactTlsErr,
        );
      }
    } else {
      steps.add(
        const DiagnosticStep(
          id: DiagnosticStepId.tls,
          status: DiagnosticStepStatus.skipped,
          detail: 'Plain HTTP',
        ),
      );
    }

    // ── Step 5: HTTP / MultiCC identity & readiness ─────────────────────────
    final headers = <String, String>{'Accept': 'application/json'};
    final trimmedToken = token.trim();
    if (trimmedToken.isNotEmpty) headers['X-Access-Token'] = trimmedToken;

    final httpSw = Stopwatch()..start();
    http.Response identity;
    try {
      identity = await _httpClient
          .get(origin.resolve('/api/server-info'), headers: headers)
          .timeout(stepTimeout + const Duration(seconds: 1));
    } catch (e) {
      httpSw.stop();
      final compactErr = _compactError(e);
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.http,
          status: DiagnosticStepStatus.failed,
          detail: '/api/server-info · $compactErr',
          latencyMs: httpSw.elapsedMilliseconds,
        ),
      );
      final DiagnosticIssueKind issue;
      if (fakeIpDetected && !isLan) {
        issue = DiagnosticIssueKind.dnsProxyFakeIp;
      } else if (_isCertMismatch(e)) {
        issue = DiagnosticIssueKind.tlsCertificateMismatch;
      } else if (e is HandshakeException || e is TlsException) {
        issue = DiagnosticIssueKind.tlsHandshakeFailed;
      } else if (_isConnectionRefused(e)) {
        issue = DiagnosticIssueKind.tcpRefused;
      } else if (e is TimeoutException) {
        issue = DiagnosticIssueKind.tcpTimeout;
      } else {
        issue = DiagnosticIssueKind.unknown;
      }
      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: isLan,
        timestamp: now,
        issue: issue,
        steps: steps,
        resolvedIps: resolvedIpStrings,
        dohIps: dohIps,
        fakeIpDetected: fakeIpDetected,
        rawError: compactErr,
      );
    }

    final status = identity.statusCode;
    final bodyText = utf8.decode(identity.bodyBytes, allowMalformed: true);
    final contentType = (identity.headers['content-type'] ?? '').toLowerCase();

    if (status == 401 || status == 403) {
      httpSw.stop();
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.http,
          status: DiagnosticStepStatus.failed,
          detail: '/api/server-info -> HTTP $status',
          latencyMs: httpSw.elapsedMilliseconds,
        ),
      );
      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: isLan,
        timestamp: now,
        issue: DiagnosticIssueKind.authFailed,
        steps: steps,
        resolvedIps: resolvedIpStrings,
        dohIps: dohIps,
        fakeIpDetected: fakeIpDetected,
        httpStatusCode: status,
      );
    }

    if (status == 502 || status == 504 || status == 503) {
      httpSw.stop();
      final isBootingJson = status == 503 && _looksLikeMulticcNotReady(bodyText);
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.http,
          status: DiagnosticStepStatus.failed,
          detail: '/api/server-info -> HTTP $status',
          latencyMs: httpSw.elapsedMilliseconds,
        ),
      );
      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: isLan,
        timestamp: now,
        issue: isBootingJson
            ? DiagnosticIssueKind.serverBooting
            : DiagnosticIssueKind.upstreamGatewayError,
        steps: steps,
        resolvedIps: resolvedIpStrings,
        dohIps: dohIps,
        fakeIpDetected: fakeIpDetected,
        httpStatusCode: status,
      );
    }

    if (_looksLikeHtml(contentType, bodyText)) {
      httpSw.stop();
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.http,
          status: DiagnosticStepStatus.failed,
          detail: '/api/server-info -> HTTP $status (HTML)',
          latencyMs: httpSw.elapsedMilliseconds,
        ),
      );
      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: isLan,
        timestamp: now,
        issue: DiagnosticIssueKind.captivePortal,
        steps: steps,
        resolvedIps: resolvedIpStrings,
        dohIps: dohIps,
        fakeIpDetected: fakeIpDetected,
        httpStatusCode: status,
      );
    }

    if (status != 200) {
      httpSw.stop();
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.http,
          status: DiagnosticStepStatus.failed,
          detail: '/api/server-info -> HTTP $status',
          latencyMs: httpSw.elapsedMilliseconds,
        ),
      );
      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: isLan,
        timestamp: now,
        issue: status >= 500
            ? DiagnosticIssueKind.upstreamGatewayError
            : DiagnosticIssueKind.notMulticc,
        steps: steps,
        resolvedIps: resolvedIpStrings,
        dohIps: dohIps,
        fakeIpDetected: fakeIpDetected,
        httpStatusCode: status,
      );
    }

    Map<String, dynamic> decoded;
    try {
      final raw = jsonDecode(bodyText);
      if (raw is! Map) throw const FormatException();
      decoded = raw.cast<String, dynamic>();
    } catch (_) {
      httpSw.stop();
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.http,
          status: DiagnosticStepStatus.failed,
          detail: '/api/server-info -> HTTP 200 (non-JSON)',
          latencyMs: httpSw.elapsedMilliseconds,
        ),
      );
      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: isLan,
        timestamp: now,
        issue: DiagnosticIssueKind.notMulticc,
        steps: steps,
        resolvedIps: resolvedIpStrings,
        dohIps: dohIps,
        fakeIpDetected: fakeIpDetected,
        httpStatusCode: status,
      );
    }

    final isMarkedHost = decoded['product'] == 'multicc';
    final isLegacyHost =
        decoded['ip'] != null &&
        decoded['port'] is num &&
        decoded.containsKey('authRequired') &&
        decoded.containsKey('startedAt');
    if (!isMarkedHost && !isLegacyHost) {
      httpSw.stop();
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.http,
          status: DiagnosticStepStatus.failed,
          detail: '/api/server-info -> unrecognized JSON',
          latencyMs: httpSw.elapsedMilliseconds,
        ),
      );
      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: isLan,
        timestamp: now,
        issue: DiagnosticIssueKind.notMulticc,
        steps: steps,
        resolvedIps: resolvedIpStrings,
        dohIps: dohIps,
        fakeIpDetected: fakeIpDetected,
        httpStatusCode: status,
      );
    }

    final protocol = (decoded['appProtocolVersion'] as num?)?.toInt();
    if (protocol != null &&
        protocol != ConnectionProbeService.supportedProtocol) {
      httpSw.stop();
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.http,
          status: DiagnosticStepStatus.failed,
          detail: 'Protocol v$protocol != v${ConnectionProbeService.supportedProtocol}',
          latencyMs: httpSw.elapsedMilliseconds,
        ),
      );
      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: isLan,
        timestamp: now,
        issue: DiagnosticIssueKind.incompatible,
        steps: steps,
        resolvedIps: resolvedIpStrings,
        dohIps: dohIps,
        fakeIpDetected: fakeIpDetected,
        httpStatusCode: status,
      );
    }

    // Check /readyz
    try {
      final readiness = await _httpClient
          .get(origin.resolve('/readyz'), headers: headers)
          .timeout(stepTimeout + const Duration(seconds: 1));
      httpSw.stop();
      if (readiness.statusCode == 503) {
        steps.add(
          DiagnosticStep(
            id: DiagnosticStepId.http,
            status: DiagnosticStepStatus.warning,
            detail: '/readyz -> HTTP 503 (booting)',
            latencyMs: httpSw.elapsedMilliseconds,
          ),
        );
        return ConnectionDiagnosticReport(
          targetHost: targetUrl,
          isLanTarget: isLan,
          timestamp: now,
          issue: DiagnosticIssueKind.serverBooting,
          steps: steps,
          resolvedIps: resolvedIpStrings,
          dohIps: dohIps,
          fakeIpDetected: fakeIpDetected,
          httpStatusCode: 503,
        );
      }
      if (readiness.statusCode == 502 || readiness.statusCode == 504) {
        steps.add(
          DiagnosticStep(
            id: DiagnosticStepId.http,
            status: DiagnosticStepStatus.failed,
            detail: '/readyz -> HTTP ${readiness.statusCode}',
            latencyMs: httpSw.elapsedMilliseconds,
          ),
        );
        return ConnectionDiagnosticReport(
          targetHost: targetUrl,
          isLanTarget: isLan,
          timestamp: now,
          issue: DiagnosticIssueKind.upstreamGatewayError,
          steps: steps,
          resolvedIps: resolvedIpStrings,
          dohIps: dohIps,
          fakeIpDetected: fakeIpDetected,
          httpStatusCode: readiness.statusCode,
        );
      }
      if (readiness.statusCode != 200) {
        steps.add(
          DiagnosticStep(
            id: DiagnosticStepId.http,
            status: DiagnosticStepStatus.failed,
            detail: '/readyz -> HTTP ${readiness.statusCode}',
            latencyMs: httpSw.elapsedMilliseconds,
          ),
        );
        return ConnectionDiagnosticReport(
          targetHost: targetUrl,
          isLanTarget: isLan,
          timestamp: now,
          issue: DiagnosticIssueKind.unknown,
          steps: steps,
          resolvedIps: resolvedIpStrings,
          dohIps: dohIps,
          fakeIpDetected: fakeIpDetected,
          httpStatusCode: readiness.statusCode,
        );
      }
    } catch (e) {
      httpSw.stop();
      final compactErr = _compactError(e);
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.http,
          status: DiagnosticStepStatus.failed,
          detail: '/readyz · $compactErr',
          latencyMs: httpSw.elapsedMilliseconds,
        ),
      );
      return ConnectionDiagnosticReport(
        targetHost: targetUrl,
        isLanTarget: isLan,
        timestamp: now,
        issue: DiagnosticIssueKind.unknown,
        steps: steps,
        resolvedIps: resolvedIpStrings,
        dohIps: dohIps,
        fakeIpDetected: fakeIpDetected,
        rawError: compactErr,
      );
    }

    final version = decoded['version']?.toString();
    steps.add(
      DiagnosticStep(
        id: DiagnosticStepId.http,
        status: DiagnosticStepStatus.passed,
        detail: version != null && version.isNotEmpty
            ? 'MultiCC v$version (/readyz 200)'
            : 'MultiCC (/readyz 200)',
        latencyMs: httpSw.elapsedMilliseconds,
      ),
    );

    return ConnectionDiagnosticReport(
      targetHost: targetUrl,
      isLanTarget: isLan,
      timestamp: now,
      issue: DiagnosticIssueKind.healthy,
      steps: steps,
      resolvedIps: resolvedIpStrings,
      dohIps: dohIps,
      fakeIpDetected: fakeIpDetected,
      httpStatusCode: 200,
    );
  }

  Future<bool> _recordInternetStep(
    List<DiagnosticStep> steps, {
    required bool alreadyOnline,
    String? onlineNote,
  }) async {
    if (alreadyOnline) {
      steps.add(
        DiagnosticStep(
          id: DiagnosticStepId.internet,
          status: DiagnosticStepStatus.passed,
          detail: onlineNote ?? 'Public internet reachable',
        ),
      );
      return true;
    }
    final sw = Stopwatch()..start();
    final online = await _checkInternet(const Duration(seconds: 2));
    sw.stop();
    steps.add(
      DiagnosticStep(
        id: DiagnosticStepId.internet,
        status: online
            ? DiagnosticStepStatus.passed
            : DiagnosticStepStatus.failed,
        detail: online
            ? 'Public internet reachable'
            : 'Cannot reach 223.5.5.5 or 1.1.1.1',
        latencyMs: sw.elapsedMilliseconds,
      ),
    );
    return online;
  }

  Future<DohQueryResult> _runDohQuery(String host) async {
    if (_dohQueryOverride != null) {
      try {
        return await _dohQueryOverride(host).timeout(stepTimeout);
      } catch (_) {
        return const DohQueryResult(reachable: false);
      }
    }
    // Race two IP-literal DoH endpoints (Alibaba CN + Cloudflare Global) so
    // the query bypasses broken system DNS both inside and outside China.
    final endpoints = <(String, Uri, Map<String, String>)>[
      (
        '223.5.5.5',
        Uri.https('223.5.5.5', '/resolve', {'name': host, 'type': 'A'}),
        const {'Accept': 'application/dns-json'},
      ),
      (
        '1.1.1.1',
        Uri.https('1.1.1.1', '/dns-query', {'name': host, 'type': 'A'}),
        const {'Accept': 'application/dns-json'},
      ),
    ];

    final completer = Completer<DohQueryResult>();
    var remaining = endpoints.length;
    DohQueryResult? fallback;

    for (final (provider, uri, headers) in endpoints) {
      unawaited(
        _querySingleDoh(provider, uri, headers)
            .then((result) {
              if (completer.isCompleted) return;
              if (result.reachable &&
                  (result.addresses.isNotEmpty || result.isNxdomain)) {
                completer.complete(result);
                return;
              }
              if (result.reachable) fallback ??= result;
            })
            .catchError((_) {})
            .whenComplete(() {
              remaining--;
              if (remaining == 0 && !completer.isCompleted) {
                completer.complete(
                  fallback ?? const DohQueryResult(reachable: false),
                );
              }
            }),
      );
    }

    return completer.future.timeout(
      stepTimeout,
      onTimeout: () => fallback ?? const DohQueryResult(reachable: false),
    );
  }

  Future<DohQueryResult> _querySingleDoh(
    String provider,
    Uri uri,
    Map<String, String> headers,
  ) async {
    final res = await _httpClient
        .get(uri, headers: headers)
        .timeout(const Duration(milliseconds: 2500));
    if (res.statusCode != 200) {
      return const DohQueryResult(reachable: false);
    }
    final decoded = jsonDecode(utf8.decode(res.bodyBytes));
    if (decoded is! Map<String, dynamic>) {
      return const DohQueryResult(reachable: false);
    }
    final rcode = (decoded['Status'] as num?)?.toInt();
    final answers = decoded['Answer'];
    final ips = <String>[];
    if (answers is List) {
      for (final item in answers) {
        if (item is! Map) continue;
        final type = (item['type'] as num?)?.toInt();
        final data = item['data']?.toString().trim() ?? '';
        // Type 1 = A (IPv4), Type 28 = AAAA (IPv6)
        if ((type == 1 || type == 28) && InternetAddress.tryParse(data) != null) {
          ips.add(data);
        }
      }
    }
    return DohQueryResult(
      reachable: true,
      rcode: rcode,
      addresses: ips,
      provider: provider,
    );
  }

  Future<bool> _checkInternet(Duration timeout) async {
    if (_internetCheckOverride != null) {
      try {
        return await _internetCheckOverride(timeout).timeout(timeout);
      } catch (_) {
        return false;
      }
    }
    final probes = [
      InternetAddress('223.5.5.5'),
      InternetAddress('1.1.1.1'),
    ];
    final completer = Completer<bool>();
    var remaining = probes.length;
    for (final ip in probes) {
      unawaited(
        _tcpConnect(ip, 443, timeout)
            .then((_) {
              if (!completer.isCompleted) completer.complete(true);
            })
            .catchError((_) {})
            .whenComplete(() {
              remaining--;
              if (remaining == 0 && !completer.isCompleted) {
                completer.complete(false);
              }
            }),
      );
    }
    return completer.future.timeout(timeout, onTimeout: () => false);
  }

  static Future<List<InternetAddress>> _defaultDnsLookup(String host) =>
      InternetAddress.lookup(host);

  static Future<void> _defaultTcpConnect(
    InternetAddress address,
    int port,
    Duration timeout,
  ) async {
    final socket = await Socket.connect(address, port, timeout: timeout);
    socket.destroy();
  }

  static Future<void> _defaultTlsConnect(
    String host,
    int port,
    Duration timeout,
  ) async {
    final socket = await SecureSocket.connect(host, port, timeout: timeout);
    await socket.close();
  }

  static bool _isConnectionRefused(Object error) {
    if (error is SocketException) {
      final code = error.osError?.errorCode;
      // 61 = ECONNREFUSED on macOS/iOS, 111 = Linux/Android, 10061 = Windows
      if (code == 61 || code == 111 || code == 10061) return true;
      final msg = '${error.message} ${error.osError?.message ?? ''}'
          .toLowerCase();
      if (msg.contains('refused')) return true;
    }
    return error.toString().toLowerCase().contains('connection refused');
  }

  static bool _isNetworkUnreachable(Object error) {
    if (error is SocketException) {
      final code = error.osError?.errorCode;
      // 50/51 = ENETDOWN/ENETUNREACH (macOS/iOS), 100/101 (Linux/Android)
      if (code == 50 || code == 51 || code == 100 || code == 101) return true;
    }
    final msg = error.toString().toLowerCase();
    return msg.contains('network is unreachable') ||
        msg.contains('network is down') ||
        msg.contains('no route to host');
  }

  static bool _isCertMismatch(Object error) {
    final msg = error.toString().toLowerCase();
    return msg.contains('certificate_verify_failed') ||
        msg.contains('certificate') ||
        msg.contains('hostname') ||
        msg.contains('x509') ||
        msg.contains('self signed') ||
        msg.contains('bad_certificate');
  }

  static bool _looksLikeHtml(String contentType, String body) {
    if (contentType.contains('text/html')) return true;
    final trimmed = body.trimLeft().toLowerCase();
    return trimmed.startsWith('<!doctype html') ||
        trimmed.startsWith('<html') ||
        trimmed.startsWith('<head') ||
        trimmed.startsWith('<title');
  }

  static bool _looksLikeMulticcNotReady(String body) {
    try {
      final decoded = jsonDecode(body);
      if (decoded is Map) {
        return decoded['status'] == 'not_ready' ||
            decoded['product'] == 'multicc';
      }
    } catch (_) {}
    return false;
  }

  static String _compactError(Object error) {
    final text = error.toString().replaceAll('\n', ' ').trim();
    return text.length > 140 ? '${text.substring(0, 140)}…' : text;
  }
}
