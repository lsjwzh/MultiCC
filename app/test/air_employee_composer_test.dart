import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/services/air_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/air/air_panels.dart';
import 'package:multicc_app/widgets/air/air_task_config.dart';
import 'package:shared_preferences/shared_preferences.dart';

void main() {
  setUpAll(() => I18n.init('zh'));

  testWidgets('选员工后随任务提交，失败保留草稿并可取消指派', (tester) async {
    SharedPreferences.setMockInitialValues({'multicc_host': 'http://localhost:3000'});
    final settings = await SettingsService.getInstance();
    final requests = <String>[];
    final submitted = <String?>[];
    final client = MockClient((request) async {
      requests.add(request.url.path);
      return http.Response(jsonEncode({
        'ok': true,
        'employees': [
          {'id': 'emp_1', 'name': '小林', 'avatar': '🐱', 'title': '运营'},
        ],
      }), 200, headers: {'content-type': 'application/json; charset=utf-8'});
    });
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: AirQuickComposer(
      settings: settings, httpClient: client, clis: const ['claude'], busy: false,
      onSubmit: ({required String text, required String cli,
        required AirTaskRuntime runtime, required List<AirRoleBinding> roles,
        String? assigneeEmployeeId, Map<String, dynamic>? unattended}) async {
          submitted.add(assigneeEmployeeId);
          return false;
        },
    ))));
    await tester.pumpAndSettle();
    expect(requests, isNot(contains('/api/employees')));
    await tester.tap(find.byKey(const ValueKey('air-quick-employee')));
    await tester.pumpAndSettle();
    expect(requests.where((path) => path == '/api/employees').length, 1);
    await tester.tap(find.text('小林'));
    await tester.pumpAndSettle();
    expect(find.text('🐱 小林'), findsOneWidget);
    await tester.enterText(find.byType(TextField).first, '检查库存');
    await tester.tap(find.byKey(const ValueKey('air-quick-submit')));
    await tester.pumpAndSettle();
    expect(submitted, ['emp_1']);
    expect(find.text('🐱 小林'), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('air-quick-employee')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('不指派员工'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('air-quick-submit')));
    await tester.pumpAndSettle();
    expect(submitted, ['emp_1', null]);
    expect(tester.takeException(), isNull);
  });
}
