import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/screens/settings_screen.dart';
import 'package:multicc_app/screens/setup_screen.dart';
import 'package:multicc_app/services/connection_diagnostic_service.dart';
import 'package:multicc_app/services/connection_probe_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/air_tasks_view.dart';
import 'package:multicc_app/widgets/connection_diagnostic_banner.dart';
import 'package:multicc_app/widgets/server_switch_dialog.dart';
import 'package:shared_preferences/shared_preferences.dart';

http.Response _json(int status, Map<String, dynamic> body) => http.Response(
  jsonEncode(body),
  status,
  headers: {'content-type': 'application/json'},
);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUpAll(() async {
    SharedPreferences.setMockInitialValues(const {});
    await I18n.init('zh');
  });

  group('ConnectionDiagnosticService', () {
    test('detects invalid address and insecure public HTTP', () async {
      final svc = ConnectionDiagnosticService(
        dnsLookup: (_) async => throw StateError('must not lookup'),
      );
      addTearDown(svc.close);

      final invalid = await svc.diagnose(host: 'http://');
      expect(invalid.issue, DiagnosticIssueKind.invalidAddress);

      final insecure = await svc.diagnose(host: 'http://multicc.example.com');
      expect(insecure.issue, DiagnosticIssueKind.insecureAddress);
    });

    test('attributes system DNS failure when public DoH resolves host', () async {
      final svc = ConnectionDiagnosticService(
        dnsLookup: (_) async =>
            throw const SocketException('Failed host lookup: tunnel.nyat.app'),
        dohQuery: (_) async => const DohQueryResult(
          reachable: true,
          rcode: 0,
          addresses: ['114.114.114.114'],
          provider: '223.5.5.5',
        ),
        internetCheck: (_) async =>
            throw StateError('DoH already proved internet connectivity'),
      );
      addTearDown(svc.close);

      final report = await svc.diagnose(host: 'https://tunnel.nyat.app:12345');
      expect(report.issue, DiagnosticIssueKind.dnsSystemFailure);
      expect(report.dohIps, ['114.114.114.114']);
      expect(report.headline, contains('系统 DNS 解析失败'));
      expect(
        report.steps.any(
          (s) =>
              s.id == DiagnosticStepId.internet &&
              s.status == DiagnosticStepStatus.passed,
        ),
        isTrue,
      );
      expect(report.toCopyableText(), contains('114.114.114.114'));
    });

    test('attributes NXDOMAIN when both system DNS and DoH find no record', () async {
      final svc = ConnectionDiagnosticService(
        dnsLookup: (_) async =>
            throw const SocketException('Failed host lookup'),
        dohQuery: (_) async => const DohQueryResult(
          reachable: true,
          rcode: 3,
          provider: '223.5.5.5',
        ),
      );
      addTearDown(svc.close);

      final report = await svc.diagnose(host: 'https://missing.example.com');
      expect(report.issue, DiagnosticIssueKind.dnsNotFound);
      expect(report.headline, contains('域名不存在'));
    });

    test('attributes deviceOffline when DNS, DoH, and baseline all fail', () async {
      final svc = ConnectionDiagnosticService(
        dnsLookup: (_) async =>
            throw const SocketException('Failed host lookup'),
        dohQuery: (_) async => const DohQueryResult(reachable: false),
        internetCheck: (_) async => false,
      );
      addTearDown(svc.close);

      final report = await svc.diagnose(host: 'https://tunnel.example.com');
      expect(report.issue, DiagnosticIssueKind.deviceOffline);
      expect(report.headline, contains('没有网络连接'));
    });

    test('attributes dnsProxyFakeIp when Fake-IP resolved and TLS fails', () async {
      final svc = ConnectionDiagnosticService(
        dnsLookup: (_) async => [InternetAddress('198.18.0.42')],
        dohQuery: (_) async => const DohQueryResult(
          reachable: true,
          rcode: 0,
          addresses: ['47.100.1.2'],
          provider: '223.5.5.5',
        ),
        tcpConnect: (_, _, _) async {},
        tlsConnect: (_, _, _) async =>
            throw const HandshakeException('CERTIFICATE_VERIFY_FAILED'),
      );
      addTearDown(svc.close);

      final report = await svc.diagnose(host: 'https://tunnel.nyat.app');
      expect(report.fakeIpDetected, isTrue);
      expect(report.issue, DiagnosticIssueKind.dnsProxyFakeIp);
      expect(report.resolvedIps, ['198.18.0.42']);
      expect(report.dohIps, ['47.100.1.2']);
      expect(report.headline, contains('Fake-IP'));
    });

    test('reports healthy when Fake-IP resolved but all layers succeed', () async {
      final svc = ConnectionDiagnosticService(
        dnsLookup: (_) async => [InternetAddress('198.18.0.42')],
        dohQuery: (_) async => const DohQueryResult(
          reachable: true,
          rcode: 0,
          addresses: ['47.100.1.2'],
          provider: '223.5.5.5',
        ),
        tcpConnect: (_, _, _) async {},
        tlsConnect: (_, _, _) async {},
        httpClient: MockClient((req) async {
          if (req.url.path == '/api/server-info') {
            return _json(200, {
              'product': 'multicc',
              'appProtocolVersion': 1,
              'version': '2.50.23',
            });
          }
          return _json(200, {'status': 'ready'});
        }),
      );
      addTearDown(svc.close);

      final report = await svc.diagnose(host: 'https://tunnel.nyat.app');
      expect(report.isHealthy, isTrue);
      expect(report.fakeIpDetected, isTrue);
    });

    test('attributes ipv6RoutingIssue when IPv6 fails but IPv4 succeeds', () async {
      final svc = ConnectionDiagnosticService(
        dnsLookup: (_) async => [
          InternetAddress('2001:db8::1'),
          InternetAddress('47.100.1.2'),
        ],
        tcpConnect: (ip, _, _) async {
          if (ip.type == InternetAddressType.IPv6) {
            throw TimeoutException('v6 timeout');
          }
        },
      );
      addTearDown(svc.close);

      final report = await svc.diagnose(host: 'https://dualstack.example.com');
      expect(report.issue, DiagnosticIssueKind.ipv6RoutingIssue);
      expect(report.headline, contains('IPv6'));
    });

    test('separates LAN vs public TCP refused messages', () async {
      final refused = const SocketException(
        'Connection refused',
        osError: OSError('Connection refused', 61),
      );

      final lanSvc = ConnectionDiagnosticService(
        tcpConnect: (_, _, _) async => throw refused,
      );
      addTearDown(lanSvc.close);
      final lanReport = await lanSvc.diagnose(host: 'http://192.168.1.8:3000');
      expect(lanReport.issue, DiagnosticIssueKind.tcpRefused);
      expect(lanReport.isLanTarget, isTrue);
      expect(lanReport.headline, contains('局域网'));

      final pubSvc = ConnectionDiagnosticService(
        dnsLookup: (_) async => [InternetAddress('47.100.1.2')],
        tcpConnect: (_, _, _) async => throw refused,
      );
      addTearDown(pubSvc.close);
      final pubReport = await pubSvc.diagnose(host: 'https://tunnel.nyat.app');
      expect(pubReport.issue, DiagnosticIssueKind.tcpRefused);
      expect(pubReport.isLanTarget, isFalse);
      expect(pubReport.headline, contains('隧道可能已关闭'));
    });

    test('attributes TCP timeout on public host when internet is online', () async {
      final svc = ConnectionDiagnosticService(
        dnsLookup: (_) async => [InternetAddress('47.100.1.2')],
        tcpConnect: (_, _, _) async => throw TimeoutException('timed out'),
        internetCheck: (_) async => true,
      );
      addTearDown(svc.close);

      final report = await svc.diagnose(host: 'https://tunnel.nyat.app');
      expect(report.issue, DiagnosticIssueKind.tcpTimeout);
      expect(report.headline, contains('超时'));
    });

    test('attributes TLS certificate mismatch vs generic handshake error', () async {
      final certSvc = ConnectionDiagnosticService(
        dnsLookup: (_) async => [InternetAddress('47.100.1.2')],
        tcpConnect: (_, _, _) async {},
        tlsConnect: (_, _, _) async => throw const HandshakeException(
          'x509: certificate is valid for other.com, not tunnel.nyat.app',
        ),
      );
      addTearDown(certSvc.close);
      final certReport = await certSvc.diagnose(host: 'https://tunnel.nyat.app');
      expect(certReport.issue, DiagnosticIssueKind.tlsCertificateMismatch);

      final hsSvc = ConnectionDiagnosticService(
        dnsLookup: (_) async => [InternetAddress('47.100.1.2')],
        tcpConnect: (_, _, _) async {},
        tlsConnect: (_, _, _) async =>
            throw const HandshakeException('Connection terminated during handshake'),
      );
      addTearDown(hsSvc.close);
      final hsReport = await hsSvc.diagnose(host: 'https://tunnel.nyat.app');
      expect(hsReport.issue, DiagnosticIssueKind.tlsHandshakeFailed);
    });

    test('attributes HTTP 502/504 as upstreamGatewayError', () async {
      final svc = ConnectionDiagnosticService(
        dnsLookup: (_) async => [InternetAddress('47.100.1.2')],
        tcpConnect: (_, _, _) async {},
        tlsConnect: (_, _, _) async {},
        httpClient: MockClient((_) async => http.Response('Bad Gateway', 502)),
      );
      addTearDown(svc.close);

      final report = await svc.diagnose(host: 'https://tunnel.nyat.app');
      expect(report.issue, DiagnosticIssueKind.upstreamGatewayError);
      expect(report.httpStatusCode, 502);
      expect(report.headline, contains('502'));
    });

    test('attributes HTML response as captivePortal', () async {
      final svc = ConnectionDiagnosticService(
        dnsLookup: (_) async => [InternetAddress('47.100.1.2')],
        tcpConnect: (_, _, _) async {},
        tlsConnect: (_, _, _) async {},
        httpClient: MockClient(
          (_) async => http.Response(
            '<!DOCTYPE html><html><body>Wi-Fi Login</body></html>',
            200,
            headers: {'content-type': 'text/html; charset=utf-8'},
          ),
        ),
      );
      addTearDown(svc.close);

      final report = await svc.diagnose(host: 'https://tunnel.nyat.app');
      expect(report.issue, DiagnosticIssueKind.captivePortal);
    });

    test('attributes 401/403 as authFailed and /readyz 503 as serverBooting', () async {
      final authSvc = ConnectionDiagnosticService(
        tcpConnect: (_, _, _) async {},
        httpClient: MockClient((_) async => _json(401, {'error': 'denied'})),
      );
      addTearDown(authSvc.close);
      final authReport = await authSvc.diagnose(host: 'http://192.168.1.8:3000');
      expect(authReport.issue, DiagnosticIssueKind.authFailed);

      final bootSvc = ConnectionDiagnosticService(
        tcpConnect: (_, _, _) async {},
        httpClient: MockClient((req) async {
          if (req.url.path == '/api/server-info') {
            return _json(200, {'product': 'multicc', 'appProtocolVersion': 1});
          }
          return _json(503, {'status': 'not_ready'});
        }),
      );
      addTearDown(bootSvc.close);
      final bootReport = await bootSvc.diagnose(host: 'http://192.168.1.8:3000');
      expect(bootReport.issue, DiagnosticIssueKind.serverBooting);
    });
  });

  group('Diagnostic UI integration', () {
    testWidgets(
      'SetupScreen auto-diagnoses unreachable failure and opens details sheet',
      (tester) async {
        SharedPreferences.setMockInitialValues(const {});
        final settings = await SettingsService.getInstance();
        final probe = ConnectionProbeService(
          client: MockClient(
            (_) async => throw const SocketException('Failed host lookup'),
          ),
        );
        var diagCalls = 0;
        final diag = ConnectionDiagnosticService(
          dnsLookup: (_) async {
            diagCalls++;
            throw const SocketException('Failed host lookup');
          },
          dohQuery: (_) async => const DohQueryResult(
            reachable: true,
            rcode: 0,
            addresses: ['114.114.114.114'],
            provider: '223.5.5.5',
          ),
        );
        addTearDown(probe.close);
        addTearDown(diag.close);

        await tester.pumpWidget(
          MaterialApp(
            home: SetupScreen(
              settings: settings,
              probeService: probe,
              diagnosticService: diag,
            ),
          ),
        );

        final fields = find.byType(TextField);
        await tester.enterText(fields.first, 'https://tunnel.nyat.app');
        final connectBtn = find.text('验证并连接');
        await tester.ensureVisible(connectBtn);
        await tester.tap(connectBtn);
        await tester.pumpAndSettle();

        expect(diagCalls, 1);
        expect(
          find.byKey(const ValueKey('connection-diagnostic-card')),
          findsOneWidget,
        );
        expect(find.textContaining('系统 DNS 解析失败'), findsOneWidget);

        // Open details sheet and trigger re-run.
        final detailsBtn = find.byKey(
          const ValueKey('connection-diagnostic-details-btn'),
        );
        await tester.ensureVisible(detailsBtn);
        await tester.tap(detailsBtn);
        await tester.pumpAndSettle();

        expect(find.text(t('connDiagTitle')), findsOneWidget);
        expect(find.textContaining('114.114.114.114'), findsOneWidget);

        await tester.tap(
          find.byKey(const ValueKey('connection-diagnostic-rerun-btn')),
        );
        await tester.pumpAndSettle();
        expect(diagCalls, 2);
      },
    );

    testWidgets('ServerSwitchDialog auto-diagnoses unreachable target', (
      tester,
    ) async {
      SharedPreferences.setMockInitialValues(const {});
      final settings = await SettingsService.getInstance();
      await settings.save(host: 'https://old.example', token: 'tok');
      final probe = ConnectionProbeService(
        client: MockClient(
          (_) async => throw const SocketException('Failed host lookup'),
        ),
      );
      final diag = ConnectionDiagnosticService(
        dnsLookup: (_) async => [InternetAddress('198.18.0.15')],
        dohQuery: (_) async => const DohQueryResult(
          reachable: true,
          rcode: 0,
          addresses: ['47.100.1.2'],
          provider: '223.5.5.5',
        ),
        tcpConnect: (_, _, _) async {},
        tlsConnect: (_, _, _) async =>
            throw const HandshakeException('CERTIFICATE_VERIFY_FAILED'),
      );
      addTearDown(probe.close);
      addTearDown(diag.close);

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: ServerSwitchDialog(
              settings: settings,
              probe: probe,
              diagnosticService: diag,
            ),
          ),
        ),
      );

      await tester.enterText(
        find.byKey(const ValueKey('server-switch-host')),
        'https://tunnel.nyat.app',
      );
      await tester.tap(find.byKey(const ValueKey('server-switch-connect')));
      await tester.pumpAndSettle();

      expect(
        find.byKey(const ValueKey('connection-diagnostic-card')),
        findsOneWidget,
      );
      expect(find.text('疑似被手机代理 Fake-IP 拦截'), findsOneWidget);
    });

    testWidgets(
      'AirTasksView auto-diagnoses initial network failure and shows banner',
      (tester) async {
        SharedPreferences.setMockInitialValues(const {});
        final settings = await SettingsService.getInstance();
        await settings.save(host: 'https://tunnel.nyat.app', token: 'tok');
        final diag = ConnectionDiagnosticService(
          dnsLookup: (_) async =>
              throw const SocketException('Failed host lookup'),
          dohQuery: (_) async => const DohQueryResult(
            reachable: true,
            rcode: 0,
            addresses: ['114.114.114.114'],
            provider: '223.5.5.5',
          ),
        );
        final client = MockClient(
          (_) async => throw const SocketException('Failed host lookup'),
        );
        addTearDown(diag.close);
        addTearDown(client.close);

        await tester.pumpWidget(
          MaterialApp(
            home: AirTasksView(
              settings: settings,
              httpClient: client,
              diagnosticService: diag,
            ),
          ),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 200));

        expect(
          find.byKey(const ValueKey('connection-diagnostic-card')),
          findsOneWidget,
        );
        expect(find.text('系统 DNS 解析失败（公共 DNS 正常）'), findsOneWidget);
        await tester.pumpWidget(const SizedBox.shrink());
      },
    );

    testWidgets('SettingsScreen supports manual connection diagnostics', (
      tester,
    ) async {
      SharedPreferences.setMockInitialValues(const {});
      final settings = await SettingsService.getInstance();
      await settings.save(host: 'https://tunnel.nyat.app', token: 'tok');
      final diag = ConnectionDiagnosticService(
        dnsLookup: (_) async => [InternetAddress('47.100.1.2')],
        tcpConnect: (_, _, _) async {},
        tlsConnect: (_, _, _) async {},
        httpClient: MockClient((_) async => http.Response('Bad Gateway', 502)),
      );
      addTearDown(diag.close);

      await tester.pumpWidget(
        MaterialApp(
          home: SettingsScreen(
            settings: settings,
            panel: SettingsPanel.connection,
            diagnosticService: diag,
          ),
        ),
      );
      await tester.pumpAndSettle();

      final diagBtn = find.byKey(
        const ValueKey('settings-diagnose-connection'),
      );
      await tester.ensureVisible(diagBtn);
      await tester.tap(diagBtn);
      await tester.pumpAndSettle();

      expect(
        find.byKey(const ValueKey('connection-diagnostic-card')),
        findsOneWidget,
      );
      expect(find.textContaining('502'), findsOneWidget);
    });

    testWidgets('ConnectionDiagnosticCard renders running and retry states', (
      tester,
    ) async {
      var retried = false;
      await tester.pumpWidget(
        const MaterialApp(
          home: Scaffold(
            body: ConnectionDiagnosticCard(report: null, running: true),
          ),
        ),
      );
      expect(
        find.byKey(const ValueKey('connection-diagnostic-running')),
        findsOneWidget,
      );

      final report = ConnectionDiagnosticReport(
        targetHost: 'https://tunnel.nyat.app',
        isLanTarget: false,
        timestamp: DateTime(2026, 12, 27),
        issue: DiagnosticIssueKind.dnsSystemFailure,
        steps: const [
          DiagnosticStep(
            id: DiagnosticStepId.dns,
            status: DiagnosticStepStatus.failed,
            detail: 'Failed host lookup',
            latencyMs: 12,
          ),
        ],
      );

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: ConnectionDiagnosticCard(
              report: report,
              onRetry: () => retried = true,
            ),
          ),
        ),
      );
      await tester.tap(
        find.byKey(const ValueKey('connection-diagnostic-retry-btn')),
      );
      expect(retried, isTrue);
    });
  });
}
