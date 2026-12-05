import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/services/agy_accounts_service.dart';
import 'package:multicc_app/services/manage_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/import_share_code_sheet.dart';
import 'package:shared_preferences/shared_preferences.dart';

http.Response _json(int status, Object body) => http.Response(
  jsonEncode(body),
  status,
  headers: {'content-type': 'application/json; charset=utf-8'},
);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  const accountId = '0123456789abcdef';

  setUpAll(() => I18n.init('zh'));

  setUp(() {
    AgyAccountsService.clearCache();
    SharedPreferences.setMockInitialValues({
      'multicc_host': 'http://127.0.0.1:8787',
      'multicc_token': 'test-token',
    });
  });

  Future<SettingsService> buildSettings() => SettingsService.getInstance();

  Map<String, dynamic> state({String? created}) => {
    'cli': {'installed': true},
    'local': {'loggedIn': true, 'email': 'local@example.com'},
    'active': null,
    'accounts': const [],
    if (created != null)
      'created': {'id': created, 'label': '反重力账号'},
  };

  test('new agy login flow surfaces createdId and posts the callback', () async {
    final calls = <String>[];
    final client = MockClient((req) async {
      calls.add('${req.method} ${req.url.path}');
      if (req.method == 'POST' && req.url.path == '/api/agy/accounts') {
        return _json(200, state(created: accountId));
      }
      if (req.url.path == '/api/agy/accounts/$accountId/remote-login') {
        return _json(200, {'state': 'pending', 'oauthUrl': 'https://accounts.google.com/x'});
      }
      if (req.url.path == '/api/agy/accounts/$accountId/remote-login-callback') {
        return _json(200, {'state': 'complete', 'email': 'local@example.com'});
      }
      if (req.url.path == '/api/agy/accounts/$accountId/remote-login-status') {
        return _json(200, {'state': 'complete', 'email': 'local@example.com'});
      }
      return _json(200, {'ok': true});
    });
    final svc = AgyAccountsService(settings: await buildSettings(), httpClient: client);

    final created = await svc.createAccount(label: '反重力账号');
    expect(created.createdId, accountId);

    final start = await svc.startRemoteLogin(accountId);
    expect(start['oauthUrl'], 'https://accounts.google.com/x');

    await svc.submitRemoteLogin(accountId, 'http://localhost:1455/?code=abc');
    final status = await svc.remoteLoginStatus(accountId);
    expect(status['state'], 'complete');
    expect(
      calls,
      containsAll(<String>[
        'POST /api/agy/accounts',
        'POST /api/agy/accounts/$accountId/remote-login',
        'POST /api/agy/accounts/$accountId/remote-login-callback',
        'GET /api/agy/accounts/$accountId/remote-login-status',
      ]),
    );
  });

  test('importLocal tags the source and share generation hits each endpoint', () async {
    final bodies = <String, String>{};
    final client = MockClient((req) async {
      if (req.url.path == '/api/agy/accounts/import') {
        bodies['import'] = req.body;
        return _json(200, state(created: accountId));
      }
      if (req.url.path == '/api/agy/accounts/$accountId/relay-share') {
        bodies['relay'] = req.body;
        return _json(200, {'code': 'mcrelay1.x', 'baseUrl': 'https://host'});
      }
      if (req.url.path == '/api/agy/accounts/$accountId/ssh-share') {
        bodies['ssh'] = req.body;
        return _json(200, {'code': 'mcssh1.x'});
      }
      return _json(200, {'ok': true});
    });
    final svc = AgyAccountsService(settings: await buildSettings(), httpClient: client);

    await svc.importLocal(source: 'share-local');
    expect(jsonDecode(bodies['import']!)['source'], 'share-local');

    final relay = await svc.relayShare(accountId, publicBaseUrl: 'https://host');
    expect(relay['code'], 'mcrelay1.x');
    final relayBody = jsonDecode(bodies['relay']!) as Map<String, dynamic>;
    expect(relayBody['publicBaseUrl'], 'https://host');
    expect(relayBody['mode'], 'cli');
    final relayToken = relayBody['token'] as String? ?? '';
    expect(relayToken.length, inInclusiveRange(8, 128));
    expect(RegExp(r'^[\x21-\x7e]+$').hasMatch(relayToken), isTrue);

    final ssh = await svc.sshShare(accountId, sshTarget: 'me@10.0.0.5', fileMode: 'mutagen');
    expect(ssh['code'], 'mcssh1.x');
    expect(jsonDecode(bodies['ssh']!)['sshTarget'], 'me@10.0.0.5');
  });

  testWidgets('two import entries share one parser and point at the other entry', (tester) async {
    final settings = await buildSettings();
    final manage = ManageService(settings: settings, httpClient: MockClient((req) async {
      return _json(200, {'ok': true});
    }));
    await tester.pumpWidget(MaterialApp(
      home: Builder(builder: (context) {
        return Scaffold(
          body: Center(
            child: ElevatedButton(
              onPressed: () => showImportShareCodeSheet(context, manage: manage, expected: 'relay'),
              child: const Text('open'),
            ),
          ),
        );
      }),
    ));
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    expect(find.text('导入 Remote MCP 分享码'), findsOneWidget);

    final sshCode = 'mcssh1.${base64Url.encode(utf8.encode('{}'))}';
    await tester.enterText(find.byType(TextField).first, sshCode);
    await tester.tap(find.text('导入'));
    await tester.pumpAndSettle();
    expect(find.textContaining('请改用「导入 Mutagen 分享码」'), findsOneWidget);
  });
}
