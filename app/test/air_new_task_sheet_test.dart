import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:multicc_app/services/air_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/air/air_new_task_sheet.dart';
import 'package:multicc_app/widgets/air/air_panels.dart';
import 'package:multicc_app/widgets/air/air_task_config.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// 侧栏那颗「＋ 新任务」开的那一层（Web `air.html` 的 `#quick-task-dialog`）。
///
/// 这里盯的是「它装的到底是什么」：不是又一张自建表单，而是**目录首页那一个**
/// 统一输入框模块 —— 同一套胶囊（AI 配置 / 角色）、同一颗「创建并执行 ↑」。
/// 另外两件容易悄悄坏掉的事：这一层自己管「正在创建」（宿主的 setState 传不进来），
/// 以及收不收它取决于「人有没有被带进新任务」。
Future<SettingsService> _settings() async {
  SharedPreferences.setMockInitialValues({
    'multicc_host': 'http://localhost:3000',
  });
  return SettingsService.getInstance();
}

/// 线路面板要拉 Provider 池，角色面板要拉角色库 —— 这里一个都不打开，给个空壳
/// 就够（面板那边本来就用 try/catch 兜着）。
MockClient _client() => MockClient(
  (request) async => http.Response(
    jsonEncode({'ok': true, 'providers': <Object>[], 'presets': <Object>[]}),
    200,
    headers: {'content-type': 'application/json; charset=utf-8'},
  ),
);

Widget _host({
  required SettingsService settings,
  required AirNewTaskSubmit onSubmit,
  List<String> clis = const ['claude', 'codex'],
  AirService? service,
  String? Function()? errorText,
  bool Function()? capacityExceeded,
  TargetPlatform? platform,
}) => MaterialApp(
  theme: ThemeData(platform: platform),
  home: Builder(
    builder: (context) => Scaffold(
      body: Center(
        child: ElevatedButton(
          key: const ValueKey('open'),
          onPressed: () => showAirNewTaskSheet(
            context,
            directories: const [
              AirDirectory(id: 'd1', name: '工作目录 A', path: '/project/a'),
              AirDirectory(id: 'd2', name: '工作目录 B', path: '/project/b'),
            ],
            initialDirectoryId: 'd1',
            settings: settings,
            httpClient: _client(),
            clis: clis,
            onSubmit: onSubmit,
            service: service,
            errorText: errorText,
            capacityExceeded: capacityExceeded,
          ),
          child: const Text('打开'),
        ),
      ),
    ),
  ),
);

/// 什么都不做、直接说「成了」的提交口，返回上次交出去的正文与线路。
AirNewTaskSubmit _recorder(
  List<String> texts, {
  List<String>? directoryIds,
  bool landed = true,
  Future<void>? gate,
}) =>
    ({
      required String directoryId,
      required String text,
      required String cli,
      required AirTaskRuntime runtime,
      required List<AirRoleBinding> roles,
      String? assigneeEmployeeId,
      Map<String, dynamic>? unattended,
    }) async {
      directoryIds?.add(directoryId);
      texts.add(text);
      if (gate != null) await gate;
      return landed;
    };

Future<void> _open(WidgetTester tester) async {
  await tester.pumpAndSettle();
  await tester.tap(find.byKey(const ValueKey('open')));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('容量错误显示在仍打开的新任务弹层内，草稿保留并可查看清理入口', (tester) async {
    final settings = await _settings();
    final client = MockClient(
      (request) async => http.Response(
        jsonEncode({
          'ok': true,
          'count': 1024,
          'limit': 1024,
          'tasks': <Object>[],
        }),
        200,
        headers: {'content-type': 'application/json; charset=utf-8'},
      ),
    );
    await tester.pumpWidget(
      _host(
        settings: settings,
        service: AirService(settings: settings, httpClient: client),
        onSubmit: _recorder(<String>[], landed: false),
        errorText: () => const AirTaskCapacityException().toString(),
        capacityExceeded: () => true,
      ),
    );
    await _open(tester);
    await tester.enterText(
      find.byKey(const ValueKey('air-quick-input')),
      '仍要创建的任务',
    );
    await tester.tap(find.byKey(const ValueKey('air-quick-submit')));
    await tester.pumpAndSettle();
    expect(find.textContaining('已达到 1024 个任务'), findsOneWidget);
    expect(find.text('查看安全清理清单 / 自行管理任务'), findsOneWidget);
    expect(
      tester
          .widget<TextField>(find.byKey(const ValueKey('air-quick-input')))
          .controller!
          .text,
      '仍要创建的任务',
    );
    expect(find.byType(BottomSheet), findsOneWidget);
  });
  testWidgets('开的是统一输入框模块，不是另一张表单', (tester) async {
    final settings = await _settings();
    await tester.pumpWidget(
      _host(settings: settings, onSubmit: _recorder(<String>[])),
    );
    await _open(tester);

    expect(find.text('新任务'), findsOneWidget);
    expect(find.text('NEW TASK'), findsOneWidget);
    // 建在哪个目录：默认当前目录，但不是只读路径，用户可以切换。
    expect(
      find.byKey(const ValueKey('air-new-task-directory')),
      findsOneWidget,
    );
    expect(find.text('工作目录 A'), findsOneWidget);
    expect(find.text('/project/a'), findsOneWidget);

    // 关键：装的就是目录首页那一个模块，AI 配置和角色各一颗胶囊。
    expect(find.byType(AirQuickComposer), findsOneWidget);
    expect(find.byKey(const ValueKey('air-quick-input')), findsOneWidget);
    expect(find.byKey(const ValueKey('air-quick-cli')), findsNothing);
    expect(find.byKey(const ValueKey('air-quick-ai')), findsOneWidget);
    expect(find.byKey(const ValueKey('air-quick-role')), findsOneWidget);
    expect(find.byKey(const ValueKey('air-quick-unattended')), findsOneWidget);
    // 提交还是那一颗「创建并执行」——不是「创建任务」。这一段话会被执行。
    expect(find.text('创建并执行 ↑'), findsOneWidget);
    // 旧表单那几样都不该再出现。
    expect(find.text('任务名称'), findsNothing);
    expect(find.text('模型（可选）'), findsNothing);
    expect(find.text('角色上下文（可选）'), findsNothing);
    expect(tester.takeException(), isNull);
  });

  testWidgets('点开就能直接写字：弹层里那一份抢焦点', (tester) async {
    final settings = await _settings();
    await tester.pumpWidget(
      _host(settings: settings, onSubmit: _recorder(<String>[])),
    );
    await _open(tester);
    expect(
      tester
          .widget<TextField>(find.byKey(const ValueKey('air-quick-input')))
          .autofocus,
      isTrue,
    );
  });

  testWidgets('收起键盘保留新任务草稿，也能重新聚焦', (tester) async {
    final settings = await _settings();
    await tester.pumpWidget(
      _host(settings: settings, onSubmit: _recorder(<String>[])),
    );
    await _open(tester);

    final input = find.byKey(const ValueKey('air-quick-input'));
    await tester.enterText(input, '仍需继续编辑的草稿');
    final field = tester.widget<TextField>(input);
    expect(field.focusNode!.hasFocus, isTrue);

    await tester.tap(find.byKey(const ValueKey('air-quick-hide-keyboard')));
    await tester.pumpAndSettle();
    expect(field.focusNode!.hasFocus, isFalse);
    expect(field.controller!.text, '仍需继续编辑的草稿');
    expect(find.byType(BottomSheet), findsOneWidget);

    await tester.tap(input);
    await tester.pump();
    expect(field.focusNode!.hasFocus, isTrue);
    expect(tester.takeException(), isNull);
  });

  testWidgets('iOS 点击弹层标题收起键盘，保留草稿并可继续编辑', (tester) async {
    final settings = await _settings();
    await tester.pumpWidget(_host(
      settings: settings,
      onSubmit: _recorder(<String>[]),
      platform: TargetPlatform.iOS,
    ));
    await _open(tester);
    final input = find.byKey(const ValueKey('air-quick-input'));
    await tester.enterText(input, '保留这份草稿');
    final field = tester.widget<TextField>(input);
    expect(field.focusNode!.hasFocus, isTrue);

    await tester.tap(find.text('NEW TASK'));
    await tester.pumpAndSettle();
    expect(field.focusNode!.hasFocus, isFalse);
    expect(field.controller!.text, '保留这份草稿');
    expect(find.byType(BottomSheet), findsOneWidget);

    await tester.tap(input);
    await tester.pump();
    expect(field.focusNode!.hasFocus, isTrue);
  });

  testWidgets('iOS 拖动弹层收起无人值守输入框的键盘并保留内容', (tester) async {
    tester.view.physicalSize = const Size(800, 550);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    final settings = await _settings();
    await tester.pumpWidget(_host(
      settings: settings,
      onSubmit: _recorder(<String>[]),
      platform: TargetPlatform.iOS,
    ));
    await _open(tester);
    await tester.enterText(find.byKey(const ValueKey('air-quick-input')), '任务草稿');
    await tester.tap(find.byKey(const ValueKey('air-quick-unattended')));
    await tester.pumpAndSettle();
    final goal = find.byKey(const ValueKey('air-quick-unattended-goal'));
    await tester.ensureVisible(goal);
    await tester.enterText(goal, '保留目标');
    await tester.pump();
    final goalFocus = tester.widget<EditableText>(
      find.descendant(of: goal, matching: find.byType(EditableText)),
    ).focusNode;
    expect(goalFocus.hasFocus, isTrue);

    final scroll = find.ancestor(of: goal, matching: find.byType(SingleChildScrollView)).first;
    final scrollRect = tester.getRect(scroll);
    await tester.dragFrom(Offset(scrollRect.left + 8, scrollRect.center.dy), const Offset(0, -150));
    await tester.pumpAndSettle();
    expect(tester.widget<TextField>(goal).controller!.text, '保留目标');
    expect(goalFocus.hasFocus, isFalse);
    expect(find.byType(BottomSheet), findsOneWidget);
  });

  /// 同一份模块在目录首页是常驻的：页面一进来就弹键盘会顶掉滚动位置，而它本来
  /// 就在最上面 —— 够不着才需要打字。焦点这一点是两处唯一的差别，单独盯住。
  testWidgets('目录首页那一份不抢焦点', (tester) async {
    final settings = await _settings();
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: AirQuickComposer(
            settings: settings,
            clis: const ['claude'],
            busy: false,
            onSubmit:
                ({
                  required String text,
                  required String cli,
                  required AirTaskRuntime runtime,
                  required List<AirRoleBinding> roles,
                  String? assigneeEmployeeId,
                  Map<String, dynamic>? unattended,
                }) async => true,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();
    expect(
      tester
          .widget<TextField>(find.byKey(const ValueKey('air-quick-input')))
          .autofocus,
      isFalse,
    );
  });

  testWidgets('目录首页贴底输入框收起键盘后保留草稿', (tester) async {
    final settings = await _settings();
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: AirQuickComposer(
            settings: settings,
            clis: const ['claude'],
            busy: false,
            docked: true,
            onSubmit:
                ({
                  required String text,
                  required String cli,
                  required AirTaskRuntime runtime,
                  required List<AirRoleBinding> roles,
                  String? assigneeEmployeeId,
                  Map<String, dynamic>? unattended,
                }) async => true,
          ),
        ),
      ),
    );
    await tester.tap(find.byKey(const ValueKey('air-quick-input')));
    await tester.pump();
    final input = find.byKey(const ValueKey('air-quick-input'));
    await tester.enterText(input, '首页草稿');
    final field = tester.widget<TextField>(input);
    expect(field.focusNode!.hasFocus, isTrue);

    await tester.tap(find.byKey(const ValueKey('air-quick-hide-keyboard')));
    await tester.pumpAndSettle();
    expect(field.focusNode!.hasFocus, isFalse);
    expect(field.controller!.text, '首页草稿');
    expect(find.byKey(const ValueKey('air-quick-submit')), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('交出去的是那段话和当前线路，成了这一层自己收掉', (tester) async {
    final settings = await _settings();
    final texts = <String>[];
    final directoryIds = <String>[];
    await tester.pumpWidget(
      _host(
        settings: settings,
        onSubmit: _recorder(texts, directoryIds: directoryIds),
      ),
    );
    await _open(tester);

    await tester.tap(find.byKey(const ValueKey('air-new-task-directory')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('工作目录 B').last);
    await tester.pumpAndSettle();
    expect(find.text('/project/b'), findsOneWidget);

    await tester.enterText(
      find.byKey(const ValueKey('air-quick-input')),
      '把登录页的错误提示改清楚',
    );
    await tester.tap(find.byKey(const ValueKey('air-quick-submit')));
    await tester.pumpAndSettle();

    expect(texts, ['把登录页的错误提示改清楚']);
    expect(directoryIds, ['d2']);
    // 人已经被带进新任务了：这一层收起来，别压在聊天页上面。
    expect(find.byKey(const ValueKey('air-quick-input')), findsNothing);
  });

  testWidgets('创建过程中整层自己进「正在创建…」—— 宿主管不到这一层', (tester) async {
    final settings = await _settings();
    // 提交卡在半路，好让「正在创建」这一帧留得住。
    final gate = Completer<void>();
    await tester.pumpWidget(
      _host(
        settings: settings,
        onSubmit: _recorder(<String>[], gate: gate.future),
      ),
    );
    await _open(tester);
    await tester.enterText(
      find.byKey(const ValueKey('air-quick-input')),
      '跑一遍全量测试',
    );
    await tester.tap(find.byKey(const ValueKey('air-quick-submit')));
    // 不能用 pumpAndSettle：那个 future 还挂着，而这里要看的就是挂着的这一帧。
    await tester.pump();

    expect(find.text('正在创建…'), findsOneWidget);
    expect(
      tester
          .widget<TextField>(find.byKey(const ValueKey('air-quick-input')))
          .enabled,
      isFalse,
      reason: '创建中不该还能改正文',
    );

    gate.complete();
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('air-quick-input')), findsNothing);
  });

  testWidgets('没建起来就留着这一层，草稿还在——重试是原样再点一次', (tester) async {
    final settings = await _settings();
    await tester.pumpWidget(
      _host(settings: settings, onSubmit: _recorder(<String>[], landed: false)),
    );
    await _open(tester);
    await tester.enterText(
      find.byKey(const ValueKey('air-quick-input')),
      '这段还没交出去',
    );
    await tester.tap(find.byKey(const ValueKey('air-quick-submit')));
    await tester.pumpAndSettle();

    expect(find.byKey(const ValueKey('air-quick-input')), findsOneWidget);
    expect(
      tester
          .widget<TextField>(find.byKey(const ValueKey('air-quick-input')))
          .controller
          ?.text,
      '这段还没交出去',
    );
    // 按钮回到能再点的样子，不是一直卡在「正在创建…」。
    expect(find.text('创建并执行 ↑'), findsOneWidget);
    expect(find.byKey(const ValueKey('air-quick-submit')), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('关掉就收回去，什么都不提交', (tester) async {
    final settings = await _settings();
    final texts = <String>[];
    await tester.pumpWidget(
      _host(settings: settings, onSubmit: _recorder(texts)),
    );
    await _open(tester);
    await tester.enterText(
      find.byKey(const ValueKey('air-quick-input')),
      '写了一半又不想建了',
    );
    await tester.tap(find.byKey(const ValueKey('air-new-task-close')));
    await tester.pumpAndSettle();

    expect(find.byKey(const ValueKey('air-quick-input')), findsNothing);
    expect(texts, isEmpty);
  });
}
