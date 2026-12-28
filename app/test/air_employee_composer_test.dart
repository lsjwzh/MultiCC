import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/services/air_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/screens/air_employees_screen.dart';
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

  testWidgets('员工详情从服务端读取分页并打开任意页任务', (tester) async {
    SharedPreferences.setMockInitialValues({'multicc_host': 'http://localhost:3000'});
    final settings = await SettingsService.getInstance();
    final pages = <int>[], opened = <String>[];
    var released = 0;
    var failPageTwo = true;
    final client = MockClient((request) async {
      Map<String, dynamic> body;
      if (request.url.path == '/api/employees') {
        body = {'ok': true, 'employees': [{'id':'emp_1','name':'小林'}]};
      } else if (request.url.path == '/api/employees/emp_1') {
        body = {'ok':true,'employee':{'id':'emp_1','name':'小林'},'memory':{'entries':[]},'suggestions':[],
          'activeLeases':[{'resourceKey':'vmos:test','taskId':'task-old','migrationProtected':true}]};
      } else if (request.url.path == '/api/employees/emp_1/locks/release') {
        released++; body = {'ok':true};
      } else if (request.url.path == '/api/air/page') {
        expect(request.url.queryParameters['assignee'], 'emp_1');
        expect(request.url.queryParameters['status'], 'all');
        final page = int.parse(request.url.queryParameters['page']!); pages.add(page);
        if (page == 2 && failPageTwo) {
          failPageTwo = false;
          return http.Response(jsonEncode({'ok':false,'error':'page unavailable'}), 503);
        }
        body = {'ok':true,'page':page,'pages':2,'total':21,'tasks':[
          {'id':'task-$page','title':'第$page 页任务','dirId':'d','status':'active'}]};
      } else { throw StateError('Unexpected ${request.url}'); }
      return http.Response(jsonEncode(body), 200, headers:{'content-type':'application/json; charset=utf-8'});
    });
    await tester.pumpWidget(MaterialApp(home: AirEmployeesScreen(settings:settings, httpClient:client,
      onOpenTask:(task) async => opened.add(task.id))));
    await tester.pumpAndSettle();
    await tester.tap(find.text('小林')); await tester.pumpAndSettle();
    final next = find.byKey(const ValueKey('air-employee-tasks-page-next'));
    await tester.ensureVisible(next); await tester.pumpAndSettle();
    expect(find.textContaining('名下任务 (21)'), findsOneWidget);
    await tester.tap(next); await tester.pumpAndSettle();
    expect(find.textContaining('读取失败'), findsOneWidget);
    await tester.tap(find.text('重试')); await tester.pumpAndSettle();
    final task = find.text('第2 页任务'); await tester.ensureVisible(task); await tester.pumpAndSettle();
    await tester.tap(task); await tester.pumpAndSettle();
    expect(pages, [1, 2, 2]); expect(opened, ['task-2']);
    final release = find.text('强制释放锁'); await tester.ensureVisible(release); await tester.pumpAndSettle();
    expect(find.textContaining('释放前请确认旧进程已停止'), findsOneWidget);
    await tester.tap(release); await tester.pumpAndSettle();
    expect(find.textContaining('请先确认持有该设备的旧进程已停止'), findsOneWidget);
    await tester.tap(find.text('取消').last); await tester.pumpAndSettle(); expect(released, 0);
    await tester.tap(release); await tester.pumpAndSettle();
    await tester.tap(find.descendant(of: find.byType(AlertDialog), matching: find.text('强制释放锁')));
    await tester.pumpAndSettle(); expect(released, 1);
  });

  testWidgets('切换员工后旧任务分页响应不会覆盖当前详情', (tester) async {
    SharedPreferences.setMockInitialValues({'multicc_host': 'http://localhost:3000'});
    final settings = await SettingsService.getInstance();
    final oldPage = Completer<http.Response>();
    http.Response response(Map<String, dynamic> value) => http.Response(jsonEncode(value), 200,
      headers: {'content-type':'application/json; charset=utf-8'});
    final client = MockClient((request) async {
      if (request.url.path == '/api/employees') {
        return response({'ok':true, 'employees':[
          {'id':'emp_1','name':'员工一'}, {'id':'emp_2','name':'员工二'}]});
      }
      if (request.url.path.startsWith('/api/employees/')) {
        return response({'ok':true, 'employee':{'id':request.url.pathSegments.last,'name':'档案'},
          'memory':{'entries':[]},'suggestions':[],'activeLeases':[]});
      }
      final id = request.url.queryParameters['assignee'];
      if (id == 'emp_1') { return oldPage.future; }
      return response({'ok':true,'page':1,'pages':1,'total':1,'tasks':[
        {'id':'second','title':'第二位任务','dirId':'d','status':'active'}]});
    });
    await tester.pumpWidget(MaterialApp(home: AirEmployeesScreen(settings:settings, httpClient:client)));
    await tester.pumpAndSettle(); await tester.tap(find.text('员工一')); await tester.pumpAndSettle();
    expect(find.text('加载中…'), findsWidgets);
    await tester.tap(find.text('返回员工列表')); await tester.pumpAndSettle();
    await tester.tap(find.text('员工二')); await tester.pumpAndSettle();
    oldPage.complete(response({'ok':true,'page':1,'pages':1,'total':1,'tasks':[
      {'id':'stale','title':'过期任务','dirId':'d','status':'active'}]}));
    await tester.pumpAndSettle();
    expect(find.text('第二位任务'), findsOneWidget); expect(find.text('过期任务'), findsNothing);
  });

  for (final language in ['zh', 'en']) {
    testWidgets('员工编辑默认只显示基本字段并保留已有密钥和设备配置 ($language)', (tester) async {
      I18n.switchLang(language);
      addTearDown(() => I18n.switchLang('zh'));
      SharedPreferences.setMockInitialValues({'multicc_host': 'http://localhost:3000'});
      final settings = await SettingsService.getInstance();
      Map<String, dynamic>? update;
      final client = MockClient((request) async {
        Map<String, dynamic> body;
        if (request.method == 'PATCH') {
          update = jsonDecode(request.body) as Map<String, dynamic>;
          body = {'ok': true, 'employee': {'id': 'emp_1'}};
        } else if (request.url.path == '/api/employees') {
          body = {'ok':true, 'employees':[{'id':'emp_1', 'name':'小林'}]};
        } else if (request.url.path == '/api/employees/emp_1') {
          body = {'ok':true, 'employee':{'id':'emp_1','name':'小林','version':3,
            'secretsPolicy':'allowlist','allowedSecrets':['EXAMPLE_KEY'],
            'resourceLocks':[{'key':'vmos:test','holdOnWaiting':true,'ttlMinutes':20}]},
            'memory':{'entries':[]},'suggestions':[],'activeLeases':[]};
        } else {
          body = {'ok':true,'page':1,'pages':1,'total':0,'tasks':[]};
        }
        return http.Response(jsonEncode(body), 200, headers:{'content-type':'application/json; charset=utf-8'});
      });
      await tester.pumpWidget(MaterialApp(home: AirEmployeesScreen(settings:settings, httpClient:client)));
      await tester.pumpAndSettle();
      await tester.tap(find.text('小林')); await tester.pumpAndSettle();
      expect(find.text(t('airEmpLocksTitle')), findsNothing);
      await tester.tap(find.text(t('airEmpEdit'))); await tester.pumpAndSettle();
      // 默认可见：名称、工作指令，以及 MultiCC 原生的默认 CLI + 默认线路（Provider，下拉含智能选线）。
      expect(find.byType(TextFormField), findsNWidgets(2));
      expect(find.text(t('airEmpName')), findsOneWidget);
      expect(find.text(t('airEmpPrompt')), findsOneWidget);
      expect(find.text(t('airEmpRuntimeCli')), findsOneWidget);
      expect(find.text(t('airEmpRuntimeProvider')), findsOneWidget);
      expect(find.text(t('airEmpRuntimeSmart')), findsOneWidget);
      final more = find.text(t('airEmpMoreSettings'));
      await tester.tap(more); await tester.pumpAndSettle();
      expect(find.text(t('airEmpSkillsPolicy')), findsOneWidget);
      expect(find.text(t('airEmpAllowedSkills')), findsNothing);
      expect(find.text(t('airEmpSecretsUnavailable')), findsNothing);
      expect(find.text(t('airEmpSecretsPolicy')), findsNothing);
      expect(find.text(t('airEmpAllowedSecrets')), findsNothing);
      expect(find.textContaining('vmos:test'), findsNothing);
      await tester.tap(more); await tester.pumpAndSettle();
      await tester.tap(find.text(t('airEmpSave'))); await tester.pumpAndSettle();
      expect(update?['expectedVersion'], 3);
      expect(update!.containsKey('secretsPolicy'), isFalse);
      expect(update!.containsKey('allowedSecrets'), isFalse);
      expect(update!.containsKey('resourceLocks'), isFalse);
      // 未设默认 CLI 时不传 runtime，后端保留存档值。
      expect(update!.containsKey('runtime'), isFalse);
    });
  }
}
