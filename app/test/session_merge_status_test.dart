import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:multicc_app/services/session_service.dart';
import 'package:multicc_app/services/settings_service.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  Future<SettingsService> settings() async {
    SharedPreferences.setMockInitialValues({
      'multicc_host': 'http://server.example',
      'multicc_token': '',
    });
    return SettingsService.getInstance();
  }

  test('merge status can request a fresh probe', () async {
    final seen = <Uri>[];
    final service = SessionService(
      settings: await settings(),
      httpClient: MockClient((request) async {
        seen.add(request.url);
        return http.Response(
          jsonEncode({'mergeReady': false, 'dirty': false}),
          200,
          headers: {'content-type': 'application/json'},
        );
      }),
    );

    await service.fetchMergeStatus('session-1', refresh: true);

    expect(seen, hasLength(1));
    expect(seen.single.path, '/api/sessions/session-1/merge-status');
    expect(seen.single.queryParameters, {'refresh': '1'});
  });

  test(
    'merge status can opt into the cached probe for lightweight callers',
    () async {
      final seen = <Uri>[];
      final service = SessionService(
        settings: await settings(),
        httpClient: MockClient((request) async {
          seen.add(request.url);
          return http.Response('{}', 200);
        }),
      );

      await service.fetchMergeStatus('session-1', refresh: false);

      expect(seen.single.queryParameters, isEmpty);
    },
  );
}
