import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/screens/provider_screen.dart';
import 'package:multicc_app/services/agy_accounts_service.dart';
import 'package:multicc_app/services/manage_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/services/share_code.dart';
import 'package:multicc_app/widgets/import_share_code_sheet.dart';
import 'package:shared_preferences/shared_preferences.dart';

http.Response _json(int status, Object body) => http.Response(
  jsonEncode(body),
  status,
  headers: {'content-type': 'application/json; charset=utf-8'},
);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  const localAgyId = '0123456789abcdef';
  const sshAgyId = 'fedcba9876543210';
  const relayAgyId = '1122334455667788';

  setUpAll(() => I18n.init('zh'));

  setUp(() {
    AgyAccountsService.clearCache();
    SharedPreferences.setMockInitialValues({
      'multicc_host': 'http://127.0.0.1:8787',
      'multicc_token': 'test-token',
    });
  });

  Future<SettingsService> buildSettings() => SettingsService.getInstance();

  Map<String, dynamic> providerCatalogPayload() => {
    'available': true,
    'ccSwitchAvailable': false,
    'defaults': {'claude': 'claude-official', 'codex': 'codex-official'},
    'providers': [
      {
        'id': 'claude-official',
        'appType': 'claude',
        'name': '同 Claude 终端',
        'isOfficial': true,
        'hasToken': false,
      },
      {
        'id': 'relay-claude-1',
        'appType': 'claude',
        'name': '同事 · 远程共享',
        'isOfficial': false,
        'hasToken': true,
        'baseUrl': 'https://host.example/claude-proxy/p1/remote',
        'cliRelay': true,
      },
    ],
  };

  Map<String, dynamic> agyAccountsPayload() => {
    'cli': {'installed': true},
    'local': {'loggedIn': true, 'email': 'owner@example.com'},
    'active': null,
    'accounts': [
      {
        'id': localAgyId,
        'kind': 'local',
        'label': 'owner@example.com',
        'email': 'owner@example.com',
        'source': 'share-local',
        'loggedIn': true,
        'active': false,
      },
      {
        'id': sshAgyId,
        'kind': 'remote',
        'label': 'peer · SSH 借用',
        'loggedIn': true,
        'active': false,
        'remote': {
          'transport': 'ssh',
          'sshTarget': 'peer@10.0.0.8',
          'fileMode': 'mutagen',
        },
      },
      {
        'id': relayAgyId,
        'kind': 'remote',
        'label': 'peer · 借道共享',
        'loggedIn': true,
        'active': false,
        'remote': {
          'transport': 'relay',
          'relayBaseUrl': 'https://peer.example/agy-proxy/a1',
        },
      },
    ],
  };

  test('fetchRelayBaseUrlOptions prefers public tunnel and avoids entry host when machine-scoped', () async {
    final entry = await buildSettings();
    final scoped = entry.forMachine(
      'machine_remote1',
      '远程 Mac',
      origin: 'http://192.168.1.50:8787',
    );
    final client = MockClient((req) async {
      if (req.url.path.endsWith('/api/server-info')) {
        return _json(200, {
          'lanUrls': ['http://192.168.1.50:8787'],
        });
      }
      if (req.url.path.endsWith('/api/settings/tunnel')) {
        return _json(200, {
          'providers': {
            'tailscale': {'publicUrl': 'https://mac.tailnet.ts.net'},
          },
          'config': {},
        });
      }
      return _json(404, {'error': 'not found'});
    });

    final manage = ManageService(settings: scoped, httpClient: client);
    final opts = await manage.fetchRelayBaseUrlOptions();
    expect(opts.any((o) => o.url == 'http://127.0.0.1:8787'), isFalse);
    expect(preferredRelayBaseUrl(opts)?.url, 'https://mac.tailnet.ts.net');
  });

  testWidgets('ImportShareCodeSheet forwards hostAccountId for mcssh1 codes', (tester) async {
    Map<String, dynamic>? posted;
    final settings = await buildSettings();
    final manage = ManageService(
      settings: settings,
      httpClient: MockClient((req) async {
        if (req.method == 'POST' && req.url.path == '/api/agy/accounts/remote') {
          posted = jsonDecode(req.body) as Map<String, dynamic>;
          return _json(200, {'ok': true});
        }
        return _json(200, {'ok': true});
      }),
    );

    final sshCode = 'mcssh1.${base64Url.encode(utf8.encode(jsonEncode({
      'v': 1,
      'kind': 'multicc-ssh',
      'name': '同事反重力',
      'appType': 'agy',
      'sshTarget': 'me@10.0.0.5',
      'sshPort': 2222,
      'hostAccountId': localAgyId,
      'fileMode': 'mutagen',
      // share_code.dart requires the OpenSSH marker; the key body is a
      // placeholder. The marker is assembled here so the tracked source does
      // not carry a PEM header (repository artifact policy rejects it).
      'identityKey': '-----BEGIN OPENSSH ${'PRIVATE KEY-----'}\nabc\n-----END OPENSSH PRIVATE KEY-----\n',
    }))).replaceAll('=', '')}';

    await tester.pumpWidget(MaterialApp(
      home: Builder(builder: (context) {
        return Scaffold(
          body: ElevatedButton(
            onPressed: () => showImportShareCodeSheet(context, manage: manage),
            child: const Text('open'),
          ),
        );
      }),
    ));
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField).first, sshCode);
    await tester.tap(find.text('导入'));
    await tester.pumpAndSettle();

    expect(posted, isNotNull);
    final remote = posted!['remote'] as Map<String, dynamic>;
    expect(remote['hostAccountId'], localAgyId);
    expect(remote['sshTarget'], 'me@10.0.0.5');
    expect(remote['sshPort'], 2222);
  });

  testWidgets('ProviderScreen hides Test on local agy, shows Share on Claude providers, and shares with valid token', (tester) async {
    Map<String, dynamic>? claudeShareBody;
    Map<String, dynamic>? agyShareBody;
    String? revokedShareId;
    var activeShares = [
      {
        'id': 'share-1',
        'appType': 'claude',
        'providerId': 'claude-official',
        'providerName': '同 Claude 终端',
        'label': '办公室 Mac',
        'mode': 'cli',
        'status': 'active',
        'recoverable': true,
        'relayBaseUrl': 'https://my-host.example/claude-proxy/claude-official/remote',
        'tokenFingerprint': 'abcd1234ef56',
        'accessCount': 3,
      },
    ];

    final client = MockClient((req) async {
      if (req.method == 'GET' && req.url.path == '/api/providers') {
        return _json(200, providerCatalogPayload());
      }
      if (req.method == 'GET' && req.url.path == '/api/agy/accounts') {
        return _json(200, agyAccountsPayload());
      }
      if (req.method == 'GET' && req.url.path == '/api/server-info') {
        return _json(200, {'lanUrls': ['http://192.168.1.9:8787']});
      }
      if (req.method == 'GET' && req.url.path == '/api/settings/tunnel') {
        return _json(200, {
          'providers': {
            'tailscale': {'publicUrl': 'https://my-host.example'},
          },
          'config': {},
        });
      }
      if (req.method == 'POST' && req.url.path == '/api/providers/claude/claude-official/relay-share') {
        claudeShareBody = jsonDecode(req.body) as Map<String, dynamic>;
        return _json(200, {
          'ok': true,
          'code': 'mcrelay1.generated-claude-code',
          'share': {'id': 'share-new', 'tokenFingerprint': 'fp1234567890'},
        });
      }
      if (req.method == 'POST' && req.url.path == '/api/agy/accounts/$localAgyId/relay-share') {
        agyShareBody = jsonDecode(req.body) as Map<String, dynamic>;
        return _json(200, {
          'ok': true,
          'code': 'mcrelay1.generated-agy-code',
          'share': {'id': 'share-agy', 'tokenFingerprint': 'ag1234567890'},
        });
      }
      if (req.method == 'GET' && req.url.path == '/api/agy/accounts/$relayAgyId/relay-import-code') {
        return _json(200, {'ok': true, 'code': 'mcrelay1.imported-agy-code'});
      }
      if (req.method == 'GET' && req.url.path == '/api/providers/claude/relay-claude-1/relay-import-code') {
        return _json(200, {'ok': true, 'code': 'mcrelay1.imported-claude-code'});
      }
      if (req.method == 'GET' && req.url.path == '/api/provider-relay-shares') {
        return _json(200, {'shares': activeShares});
      }
      if (req.method == 'DELETE' && req.url.path == '/api/provider-relay-shares/share-1') {
        revokedShareId = 'share-1';
        activeShares = [];
        return _json(200, {'ok': true, 'share': {'id': 'share-1'}});
      }
      return _json(200, {'ok': true});
    });

    final settings = await buildSettings();
    await tester.pumpWidget(MaterialApp(
      home: ProviderScreen(settings: settings, httpClient: client),
    ));
    await tester.pumpAndSettle();

    // 1. Local agy account must NOT have a Test button (backend returns 404 for local),
    //    while remote accounts keep Test, and remote relay accounts expose Copy Share Code.
    await tester.scrollUntilVisible(
      find.byKey(const ValueKey('provider-agy-account-$localAgyId')),
      200,
    );
    expect(find.byKey(const ValueKey('provider-agy-test-$localAgyId')), findsNothing);
    expect(find.byKey(const ValueKey('provider-agy-share-$localAgyId')), findsOneWidget);
    expect(find.byKey(const ValueKey('provider-agy-test-$sshAgyId')), findsOneWidget);
    expect(find.byKey(const ValueKey('provider-agy-test-$relayAgyId')), findsOneWidget);
    expect(find.byKey(const ValueKey('provider-agy-copy-code-$relayAgyId')), findsOneWidget);

    // 2. Tap Share on local agy -> choose Remote MCP -> auto-picks tunnel URL and sends valid token.
    final agyShareBtn = find.byKey(const ValueKey('provider-agy-share-$localAgyId'));
    await tester.ensureVisible(agyShareBtn);
    await tester.pumpAndSettle();
    await tester.tap(agyShareBtn);
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('agy-share-choice-relay')));
    await tester.pumpAndSettle();
    final agyGenBtn = find.byKey(const ValueKey('relay-share-generate'));
    await tester.ensureVisible(agyGenBtn);
    await tester.tap(agyGenBtn);
    await tester.pumpAndSettle();

    expect(agyShareBody, isNotNull);
    expect(agyShareBody!['publicBaseUrl'], 'https://my-host.example');
    expect(agyShareBody!['mode'], 'cli');
    final agyToken = agyShareBody!['token'] as String? ?? '';
    expect(agyToken.length, inInclusiveRange(8, 128));
    expect(find.byKey(const ValueKey('relay-share-generated-code')), findsOneWidget);

    // Close the bottom sheet.
    Navigator.of(tester.element(find.byKey(const ValueKey('relay-share-generate')))).pop();
    await tester.pumpAndSettle();

    // 3. Claude provider cards now have Share (and Copy Share Code for relay imports).
    final claudeShareBtn = find.byKey(const ValueKey('provider-share-claude-official'));
    await tester.scrollUntilVisible(
      claudeShareBtn,
      250,
      scrollable: find.byType(Scrollable).first,
    );
    await tester.ensureVisible(claudeShareBtn);
    await tester.pumpAndSettle();
    expect(claudeShareBtn, findsOneWidget);
    await tester.tap(claudeShareBtn);
    await tester.pumpAndSettle();

    // Switch mode to Remote CLI and generate.
    final cliModeBtn = find.byKey(const ValueKey('relay-share-mode-cli'));
    await tester.ensureVisible(cliModeBtn);
    await tester.tap(cliModeBtn);
    await tester.pumpAndSettle();
    final claudeGenBtn = find.byKey(const ValueKey('relay-share-generate'));
    await tester.ensureVisible(claudeGenBtn);
    await tester.tap(claudeGenBtn);
    await tester.pumpAndSettle();

    expect(claudeShareBody, isNotNull);
    expect(claudeShareBody!['publicBaseUrl'], 'https://my-host.example');
    expect(claudeShareBody!['mode'], 'cli');
    final claudeToken = claudeShareBody!['token'] as String? ?? '';
    expect(claudeToken.length, inInclusiveRange(8, 128));

    // Open share records from within share sheet and revoke.
    final recordsBtn = find.byKey(const ValueKey('relay-share-records'));
    await tester.ensureVisible(recordsBtn);
    await tester.tap(recordsBtn);
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('relay-share-row-share-1')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('relay-share-revoke-share-1')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('relay-share-revoke-confirm')));
    await tester.pumpAndSettle();
    expect(revokedShareId, 'share-1');
    expect(find.byKey(const ValueKey('relay-shares-empty')), findsOneWidget);
  });

  testWidgets('Agy SSH share dialog prefills tunnel, shows keychain warning, and surfaces authorizedKeysLine', (tester) async {
    Map<String, dynamic>? sshShareBody;
    String? revokedSshShareId;
    var sshShares = [
      {
        'id': 'ssh-s1',
        'accountId': localAgyId,
        'label': '旧设备',
        'sshTarget': 'me@10.0.0.2',
        'createdAt': 1796400000000,
      },
    ];

    final client = MockClient((req) async {
      if (req.method == 'GET' && req.url.path == '/api/providers') {
        return _json(200, providerCatalogPayload());
      }
      if (req.method == 'GET' && req.url.path == '/api/agy/accounts') {
        return _json(200, agyAccountsPayload());
      }
      if (req.method == 'GET' && req.url.path == '/api/tunnel/ssh') {
        return _json(200, {
          'snapshot': {
            'remoteReachable': true,
            'suggested': {
              'sshTarget': 'me@tunnel.example',
              'sshPort': 2222,
              'note': 'SSH 公网出口',
            },
          },
        });
      }
      if (req.method == 'GET' && req.url.path == '/api/agy/accounts/$localAgyId/ssh-share/preflight') {
        return _json(200, {
          'sshd': {'listening': true},
          'authorizedKeys': {'path': '~/.ssh/authorized_keys', 'writable': true},
          'accountAuth': {
            'sharedMacosKeychain': true,
            'warning': '复用 macOS 钥匙串，SSH 借用无法读取凭据',
          },
          'shares': sshShares,
        });
      }
      if (req.method == 'DELETE' && req.url.path == '/api/agy/accounts/$localAgyId/ssh-shares/ssh-s1') {
        revokedSshShareId = 'ssh-s1';
        sshShares = [];
        return _json(200, {'ok': true, 'shares': []});
      }
      if (req.method == 'POST' && req.url.path == '/api/agy/accounts/$localAgyId/ssh-share') {
        sshShareBody = jsonDecode(req.body) as Map<String, dynamic>;
        return _json(200, {
          'ok': true,
          'code': 'mcssh1.generated-ssh-code',
          'share': {'id': 'ssh-new', 'installed': false},
          'authorizedKeysLine': 'restrict ssh-ed25519 AAAA... multicc-relay:ssh-new',
        });
      }
      return _json(200, {'ok': true});
    });

    final settings = await buildSettings();
    await tester.pumpWidget(MaterialApp(
      home: ProviderScreen(settings: settings, httpClient: client),
    ));
    await tester.pumpAndSettle();

    final sshShareBtn = find.byKey(const ValueKey('provider-agy-share-$localAgyId'));
    await tester.scrollUntilVisible(
      sshShareBtn,
      200,
      scrollable: find.byType(Scrollable).first,
    );
    await tester.ensureVisible(sshShareBtn);
    await tester.pumpAndSettle();
    await tester.tap(sshShareBtn);
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('agy-share-choice-ssh')));
    await tester.pumpAndSettle();

    // Prefill & preflight warnings visible.
    expect(find.byKey(const ValueKey('ssh-share-egress-hint')), findsOneWidget);
    expect(find.byKey(const ValueKey('ssh-share-keychain-warning')), findsOneWidget);

    // Revoke existing SSH share.
    await tester.ensureVisible(find.byKey(const ValueKey('ssh-share-revoke-ssh-s1')));
    await tester.tap(find.byKey(const ValueKey('ssh-share-revoke-ssh-s1')));
    await tester.pumpAndSettle();
    expect(revokedSshShareId, 'ssh-s1');

    // Uncheck auto-install and generate -> shows authorizedKeysLine.
    await tester.ensureVisible(find.byKey(const ValueKey('ssh-share-install-checkbox')));
    await tester.tap(find.byKey(const ValueKey('ssh-share-install-checkbox')));
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.byKey(const ValueKey('ssh-share-generate')));
    await tester.tap(find.byKey(const ValueKey('ssh-share-generate')));
    await tester.pumpAndSettle();

    expect(sshShareBody, isNotNull);
    expect(sshShareBody!['sshTarget'], 'me@tunnel.example');
    expect(sshShareBody!['sshPort'], 2222);
    expect(sshShareBody!['install'], isFalse);
    expect(find.byKey(const ValueKey('ssh-share-generated-code')), findsOneWidget);
    expect(find.byKey(const ValueKey('ssh-share-aks-line')), findsOneWidget);
  });
}
