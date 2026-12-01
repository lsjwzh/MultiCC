import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/services/air_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/theme.dart';
import 'package:multicc_app/widgets/air/air_console.dart';
import 'package:multicc_app/widgets/workspace_navigation_drawer.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// 控制台现在是 Air 首页主区里的一页正文（`AirConsoleBody`），不是一条自己 push
/// 的路由：没有 Scaffold，也没有自己的 AppBar。数据仍然只有两份 —— `/api/air`
/// 那份快照（任务 + 目录）和 `/api/cron`。
///
/// 这一页的形状照 Web 新的「目录首页、任务优先」方向：跨目录任务流（需要你处理 /
/// 正在运行 / 最近使用）→ 工作目录（可长按拖拽排序）→ AI Assistant → 底部「更多」
/// （五格统计 → 小字 → 点开哪一格就在原地长出来的清单 → 工具格）。统计与工具默认
/// 收起：第一眼是任务与目录，不是一堵数字墙。
MockClient _client(
  List<String> requests, {
  List<Map<String, dynamic>>? tasks,
  List<Map<String, dynamic>>? schedules,
  int directories = 2,
  bool schedulesFail = false,
  List<String> searchHits = const [],
  bool searchFails = false,
  bool Function()? auxConfigured,
  Map<String, dynamic>? cliAvailability,
  bool installSpecsFail = false,
  List<String>? todos,
  List<String>? ignored,
  List<String>? dirOrder,
  bool dirOrderFails = false,
  List<String>? uiLayoutBodies,
  List<String>? achieved,
  List<Map<String, dynamic>>? employees,
}) => MockClient((request) async {
  const headers = {'content-type': 'application/json; charset=utf-8'};
  final path = request.url.path;
  // 记录带查询串的完整路径：控制台那一份检索是**跨目录**的，它不传 dirId 这件事
  // 只能从请求本身看出来（见「服务端命中」那条用例）。
  requests.add(request.url.query.isEmpty ? path : '$path?${request.url.query}');
  if (path == '/api/employees') {
    return http.Response(jsonEncode({'ok': true, 'employees': employees ?? []}),
        200, headers: headers);
  }
  // 目录顺序与 Web 共用服务端 ui-layout.json。控制台起页读一次，拖拽时写一次。
  if (path == '/api/ui-layout') {
    return http.Response(
      jsonEncode({
        'ok': true,
        'layout': {
          'dirOrder': dirOrder ?? const <String>[],
          'sessionOrder': const <String, List<String>>{},
        },
      }),
      200,
      headers: headers,
    );
  }
  if (path == '/api/ui-layout/dir-order') {
    uiLayoutBodies?.add(request.body);
    if (dirOrderFails) return http.Response('nope', 500);
    final next = ((jsonDecode(request.body) as Map)['order'] as List)
        .cast<String>();
    dirOrder = next;
    return http.Response(
      jsonEncode({
        'ok': true,
        'layout': {
          'dirOrder': next,
          'sessionOrder': const <String, List<String>>{},
        },
      }),
      200,
      headers: headers,
    );
  }
  if (path == '/api/cron') {
    if (schedulesFail) return http.Response('nope', 500);
    return http.Response(
      jsonEncode(schedules ?? const []),
      200,
      headers: headers,
    );
  }
  // 首启配置卡的那一眼：`/api/aux/config` 里有没有 providerId。默认「已配置」
  // —— 除了专测那张卡的用例，其余用例都不该被它打扰。
  if (path == '/api/aux/config') {
    return http.Response(
      jsonEncode({
        'protocol': 'anthropic',
        'providerId': (auxConfigured?.call() ?? true) ? 'p1' : '',
        'model': 'glm-4-flash',
        'cliAvailability':
            cliAvailability ?? const {'claude': true, 'codex': true},
        'protocols': const [],
        'providersByProtocol': const {'anthropic': [], 'openai': []},
      }),
      200,
      headers: headers,
    );
  }
  // 一个 CLI 都没装时卡片要给出的官方安装命令（取法与 Web 一致：display || command）。
  if (path == '/api/cli/install-specs') {
    if (installSpecsFail) {
      return http.Response(jsonEncode({'ok': false}), 500, headers: headers);
    }
    return http.Response(
      jsonEncode({
        'ok': true,
        'specs': const {
          'claude': {'command': 'npm i -g @anthropic-ai/claude-code'},
          'codex': {'command': 'npm i -g @openai/codex'},
        },
      }),
      200,
      headers: headers,
    );
  }
  // 手动待办：toggle 改的是同一份清单，下一次快照就带着它（同服务端 todos.js）。
  if (path == '/api/air/todos/toggle') {
    final id = '${(jsonDecode(request.body) as Map)['taskId']}';
    final list = todos ?? <String>[];
    list.contains(id) ? list.remove(id) : list.add(id);
    return http.Response(
      jsonEncode({'ok': true, 'taskIds': list}),
      200,
      headers: headers,
    );
  }
  // 手动忽略：回执带「这次是忽略还是取消」+ 两份独立清单（同服务端契约）。
  if (path == '/api/air/todos/ignore') {
    final id = '${(jsonDecode(request.body) as Map)['taskId']}';
    final ignoredList = ignored ?? <String>[];
    final nowIgnored = !ignoredList.contains(id);
    if (nowIgnored) {
      ignoredList.add(id);
    } else {
      ignoredList.remove(id);
    }
    return http.Response(
      jsonEncode({
        'ok': true,
        'ignored': nowIgnored,
        'kind': nowIgnored ? 'error' : null,
        'taskIds': ignoredList,
        'todos': todos ?? <String>[],
      }),
      200,
      headers: headers,
    );
  }
  // 标记达成：只接受成功且还在「需要交互」的任务（同服务端契约）。
  if (path == '/api/air/tasks/mark-achieved') {
    final id = '${(jsonDecode(request.body) as Map)['taskId']}';
    achieved?.add(id);
    return http.Response(
      jsonEncode({'ok': true, 'taskId': id, 'goalState': 'achieved'}),
      200,
      headers: headers,
    );
  }
  // 远端工作区是快照自带的一趟，跟目录一起铺进列表。
  if (path == '/api/external-fleets') {
    return http.Response(
      jsonEncode({'ok': true, 'fleets': const []}),
      200,
      headers: headers,
    );
  }
  // 全文检索（`air-directory-search.js`）：任务板一份、对话正文一份。
  if (path == '/api/task-board/search' || path == '/api/search/messages') {
    if (searchFails) return http.Response('nope', 500);
    return http.Response(
      jsonEncode({
        'ok': true,
        'results': [
          for (final id in searchHits)
            path == '/api/task-board/search'
                ? {'taskId': id}
                : {
                    'taskIds': [id],
                  },
        ],
      }),
      200,
      headers: headers,
    );
  }
  return http.Response(
    jsonEncode({
      'ok': true,
      'clis': const ['claude'],
      'directories': [
        for (var i = 1; i <= directories; i++)
          {'id': 'd$i', 'name': '工作目录 ${i == 1 ? 'A' : 'B'}', 'path': '/p/$i'},
      ],
      'tasks': tasks ?? _baseTasks,
      'taskTodos': todos ?? const <String>[],
      'taskTodoIgnored': ignored ?? const <String>[],
    }),
    200,
    headers: headers,
  );
});

/// 四条任务，四种处境：
///   t1 等我回答 · t2 出错（两条都要我动手，t2 更新得更晚）·
///   t3 空闲（不进「等我处理」，也不在跑）· t4 已归档（默认筛选里不出现）。
const List<Map<String, dynamic>> _baseTasks = [
  {
    'id': 't1',
    'dirId': 'd1',
    'title': '登录页面',
    'status': 'active',
    'recordType': 'planned',
    'workflowStage': 'inbox',
    'runState': 'waiting',
    'updatedAt': 1700000000000,
    'resource': {'residency': 'planned', 'lease': 'idle', 'reason': null},
  },
  {
    'id': 't2',
    'dirId': 'd1',
    'title': '支付回调',
    'status': 'active',
    'runState': 'error',
    'updatedAt': 1700000100000,
    'resource': {'residency': 'resident', 'lease': 'idle'},
  },
  {
    'id': 't3',
    'dirId': 'd2',
    'title': '整理文档',
    'status': 'active',
    'runState': 'idle',
    'updatedAt': 1700000200000,
    'resource': {'residency': 'planned', 'lease': 'idle'},
  },
  {
    'id': 't4',
    'dirId': 'd2',
    'title': '旧任务',
    'status': 'archived',
    'runState': null,
    'updatedAt': 1700000300000,
    'resource': {'residency': 'retained', 'lease': 'idle'},
  },
];

/// 五格数字各要吃一份不同的料：一条在跑（r1，落在 d1）、一条空闲（t3，落在
/// d2）、一条今天跑完（n1）、一条很久以前就跑完的（n2，不该算进「今日完成」），
/// 外加基础夹具那四条。算出来是：
///   进行中 4（t1 t2 t3 r1）· 等我处理 2（t1 t2）· 异常 1（t2）· 今日完成 1（n1）·
///   全部 4 / 共 7 条记录。
List<Map<String, dynamic>> _fiveTileTasks() => [
  ..._baseTasks,
  {
    'id': 'r1',
    'dirId': 'd1',
    'title': '在跑的活',
    'status': 'active',
    'runState': 'running',
    'updatedAt': 1700000400000,
    'resource': {'residency': 'materialized', 'lease': 'running'},
  },
  {
    'id': 'n1',
    'dirId': 'd1',
    'title': '今天跑完的',
    'status': 'done',
    'runState': 'done',
    'updatedAt': DateTime.now().millisecondsSinceEpoch,
    'resource': const {'residency': 'planned', 'lease': 'idle'},
  },
  {
    'id': 'n2',
    'dirId': 'd2',
    'title': '很久以前跑完的',
    'status': 'done',
    'runState': 'done',
    'updatedAt': 1600000000000,
    'resource': const {'residency': 'planned', 'lease': 'idle'},
  },
];

Future<SettingsService> _settings({
  Map<String, Object> extra = const {},
}) async {
  SharedPreferences.setMockInitialValues({
    'multicc_host': 'http://localhost:3000',
    ...extra,
  });
  return SettingsService.getInstance();
}

/// 控制台这一页很高（读数带 + 小字 + 展开的清单 + 工作目录 + AI + 工具格），默认
/// 800×600 的画布会把下面的分区挤出渲染树，点击就落空了。给测试一块够高的画布。
void _tallCanvas(WidgetTester tester, {Size size = const Size(900, 3200)}) {
  tester.view.devicePixelRatio = 1;
  tester.view.physicalSize = size;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);
}

/// 装上控制台。回调默认都是空实现，用例只传自己关心的那几个。
Widget _console({
  required SettingsService settings,
  required http.Client client,
  ValueChanged<AirTask>? onOpenTask,
  VoidCallback? onOpenLibrary,
  ValueChanged<String>? onSelectDirectory,
  ValueChanged<WorkspaceDestination>? onOpenDestination,
  VoidCallback? onOpenMemory,
  VoidCallback? onOpenTaskgraph,
  Future<void> Function()? onOpenAiAssistant,
  VoidCallback? onOpenSchedules,
}) => MaterialApp(
  home: Scaffold(
    body: AirConsoleBody(
      settings: settings,
      httpClient: client,
      onOpenTask: onOpenTask ?? (_) {},
      onOpenLibrary: onOpenLibrary ?? () {},
      onSelectDirectory: onSelectDirectory ?? (_) {},
      onOpenDestination: onOpenDestination ?? (_) {},
      onOpenMemory: onOpenMemory ?? () {},
      onOpenTaskgraph: onOpenTaskgraph ?? () {},
      onOpenAiAssistant: onOpenAiAssistant,
      onOpenSchedules: onOpenSchedules,
    ),
  ),
);

Finder _tile(String id) => find.byKey(ValueKey('air-console-tile-$id'));

/// 一格里的那个数字（标签和小字都不是纯数字，所以精确匹配数字不会撞上）。
Finder _tileValue(String id, String value) =>
    find.descendant(of: _tile(id), matching: find.text(value));

/// 统计格、背景小字和工具格都收在底部「更多」里；点开它，那些入口才进渲染树。
Future<void> _expandMore(WidgetTester tester) async {
  if (find
      .byKey(const ValueKey('air-console-more-body'))
      .evaluate()
      .isNotEmpty) {
    return;
  }
  await tester.ensureVisible(find.byKey(const ValueKey('air-console-more')));
  await tester.pumpAndSettle();
  await tester.tap(find.byKey(const ValueKey('air-console-more')));
  await tester.pumpAndSettle();
}

/// 展开某一格。清单默认是收起的 —— 控制台第一眼只看数字。
Future<void> _openTile(WidgetTester tester, String id) async {
  await _expandMore(tester);
  // 「更多」在整页列表的底部：手机画布上它可能还没滚进视口，先滚到再点。
  await tester.ensureVisible(_tile(id));
  await tester.pumpAndSettle();
  await tester.tap(_tile(id));
  await tester.pumpAndSettle();
}

/// 格的选中态只体现在边框和底色上（没有别的 widget 可断言），所以这里读边框。
Color _tileBorder(WidgetTester tester, String id) {
  final ink = tester.widget<InkWell>(_tile(id));
  final card = ink.child! as Container;
  final border = (card.decoration! as BoxDecoration).border! as Border;
  return border.top.color;
}

Finder _row(String id) => find.byKey(ValueKey('air-console-task-$id'));

/// 在「全部」那一格的搜索框里打字。检索是防抖的（180ms），这一跳要跑过它，服务端
/// 那一步才会真的发出去；结果回来之前列表先按本地标题筛过一遍，所以两头都稳。
Future<void> _type(WidgetTester tester, String text) async {
  await tester.enterText(
    find.byKey(const ValueKey('air-console-search')),
    text,
  );
  await tester.pump(const Duration(milliseconds: 250));
  await tester.pumpAndSettle();
}

/// 检索那一跳的请求路径。查询串是 URL 编码过的（中文会变成 %E7%…），所以期望值
/// 也走同一套编码，别在断言里手写中文字面量。
String _searchPath(String path, String query) =>
    Uri(path: path, queryParameters: {'q': query, 'limit': '20'}).toString();

/// 从某一格的下拉里选一项。菜单是覆盖层，所以同名的字会出现两次 —— 选 `.last`
/// 那一份（覆盖层排在主树之后）。
Future<void> _pick(WidgetTester tester, String pickerId, String label) async {
  await tester.tap(find.byKey(ValueKey(pickerId)));
  await tester.pumpAndSettle();
  await tester.tap(find.text(label).last);
  await tester.pumpAndSettle();
}

void main() {
  // 状态徽标、格上的词都来自 i18n 词典（注册表只给 key），不加载就只有 key。
  setUpAll(() => I18n.init('zh'));

  testWidgets('执行人筛选包含当前快照以外和已归档的员工', (tester) async {
    _tallCanvas(tester);
    final requests = <String>[];
    final settings = await _settings();
    await tester.pumpWidget(_console(
      settings: settings,
      client: _client(requests, tasks: [], employees: [
        {'id': 'emp_old', 'name': '旧员工', 'avatar': '🐈', 'archivedAt': 42},
      ]),
    ));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');
    await tester.tap(find.byKey(const ValueKey('air-console-assignee')));
    await tester.pumpAndSettle();
    expect(find.text('🐈 旧员工'), findsOneWidget);
    expect(requests, contains('/api/employees?includeArchived=1'));
    await tester.tap(find.text('🐈 旧员工').last);
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
  });

  testWidgets('五张统计格数的是同一份判定：谁在跑、谁在等我、今天跑完了什么', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final requests = <String>[];
    final client = _client(
      requests,
      tasks: _fiveTileTasks(),
      schedules: const [
        {'id': 'c1', 'name': '每日巡检', 'cron': '0 9 * * *', 'enabled': true},
        {'id': 'c2', 'name': '周报', 'cron': '0 9 * * 1', 'enabled': false},
        {'id': 'c3', 'name': '备份', 'cron': '0 3 * * *', 'enabled': true},
      ],
    );

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    // 「更多」默认收起：第一眼是任务流与目录，不是一堵数字/清单墙。
    expect(find.byKey(const ValueKey('air-console-more-body')), findsNothing);
    expect(_row('t1'), findsNothing);
    await _expandMore(tester);

    // 两份数据各拉一次，控制台不自己造统计口径；第三趟只问首启卡该不该亮
    // （aux 配没配），不参与任何一个数字。目录顺序另有一趟 ui-layout。
    expect(requests.map((path) => Uri.parse(path).path), [
      '/api/ui-layout',
      '/api/employees',
      '/api/air/sync',
      '/api/air',
      '/api/external-fleets',
      '/api/cron',
      '/api/aux/config',
    ]);

    // 「进行中」只认注册表说在转的那一个状态：r1 在跑，t1/t2/t3 都不在跑。
    // 统计与工具收进了「更多」，展开后仍照旧工作。
    expect(_tileValue('running', '1'), findsOneWidget);
    expect(find.text('1 个目录正在跑'), findsOneWidget);
    // 「等我处理」与「异常」是两格：等我处理是全部要人接手的（t1 等回答、t2
    // 出错），异常只是其中出错的那一部分。
    expect(_tileValue('needsMe', '2'), findsOneWidget);
    expect(find.text('等待回答或卡在资源上'), findsOneWidget);
    expect(_tileValue('error', '1'), findsOneWidget);
    expect(find.text('执行出错，需要处理或重试'), findsOneWidget);
    // 「今日完成」按最后一次更新落在今天本地零点之后算：n1 是刚刚，n2 是几年前。
    expect(_tileValue('today', '1'), findsOneWidget);
    // 「全部」数是**未归档**的条数，小字里另外报整份记录的总数 —— 两个数说的不是
    // 一件事，所以都得写出来。
    expect(_tileValue('all', '4'), findsOneWidget);
    expect(find.text('未归档 · 共 7 条记录，可搜索'), findsOneWidget);

    // 目录数与定时任务数降成一行小字：它们是背景信息，不占读数带。
    expect(find.text('2 个项目'), findsOneWidget);
    expect(find.text('定时任务 2/3 条启用'), findsOneWidget);

    // 展开「更多」不等于展开某一格：清单仍然收起。
    expect(find.byKey(const ValueKey('air-console-collapse')), findsNothing);
    expect(_row('t1'), findsNothing);

    // AI Assistant 是控制台的一级入口，不再要求先钻进设置中心。
    await tester.tap(find.byKey(const ValueKey('air-console-ai-assistant')));
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('点一格展开它自己的清单，再点同一格收起；选中态落在边框上', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final opened = <String>[];
    final client = _client(<String>[]);

    await tester.pumpWidget(
      _console(
        settings: settings,
        client: client,
        onOpenTask: (task) => opened.add(task.id),
      ),
    );
    await tester.pumpAndSettle();
    await _expandMore(tester);

    expect(_tileBorder(tester, 'needsMe'), AppColors.line);

    // 「等我处理」那一格：清单就是上面那个数字用的同一份数组，所以数字和清单不会
    // 分叉；这一格也没有搜索条和删除键 —— 那两样只属于「全部」。
    await _openTile(tester, 'needsMe');
    expect(_tileBorder(tester, 'needsMe'), AppColors.accent);
    expect(find.text('ACROSS ALL WORKSPACES'), findsOneWidget);
    expect(_row('t1'), findsOneWidget, reason: 't1 在等我回答');
    expect(_row('t2'), findsOneWidget, reason: 't2 出错，也在等我处理');
    expect(find.byKey(const ValueKey('air-console-search')), findsNothing);
    expect(find.byKey(const ValueKey('air-console-delete-t1')), findsNothing);
    expect(find.text('2 条'), findsOneWidget);

    // 再点同一格收起。
    await _openTile(tester, 'needsMe');
    expect(find.byKey(const ValueKey('air-console-collapse')), findsNothing);
    expect(_tileBorder(tester, 'needsMe'), AppColors.line);

    // 换一格只换内容，位置还在读数带正下方。
    await _openTile(tester, 'error');
    expect(_row('t2'), findsOneWidget);
    expect(_row('t1'), findsNothing);

    // 「全部」那一格才有控制条。
    await _openTile(tester, 'all');
    expect(
      find.byKey(const ValueKey('air-console-search')),
      findsOneWidget,
      reason: '换格只换标题和清单，控制条只属于「全部」',
    );
    expect(find.byKey(const ValueKey('air-console-scope')), findsOneWidget);
    expect(find.byKey(const ValueKey('air-console-status')), findsOneWidget);
    expect(find.byKey(const ValueKey('air-console-dir')), findsOneWidget);
    expect(find.byKey(const ValueKey('air-console-delete-t1')), findsOneWidget);

    // 收起键是这一格的整页出口之一。
    await tester.tap(find.byKey(const ValueKey('air-console-collapse')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('air-console-collapse')), findsNothing);

    // 点一行交给宿主开那条任务。
    await _openTile(tester, 'needsMe');
    await tester.tap(_row('t1'));
    await tester.pumpAndSettle();
    expect(opened, ['t1']);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('分区的先后：任务流 → 我有哪些目录 → 更多里的工具格', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final client = _client(<String>[]);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();

    // 拿 eyebrow 定位（「工作目录」这几个字别处也有，用标题会撞上）。
    double sectionY(String eyebrow) => tester.getTopLeft(find.text(eyebrow)).dy;
    expect(
      sectionY('TASK FIRST'),
      lessThan(sectionY('WORK DIRECTORIES')),
      reason: '上半区先回答「有什么在等我」，目录在它后面',
    );
    expect(
      find.text('SYSTEM TOOLS'),
      findsNothing,
      reason: '工具格收在「更多」里，没展开就不该在首屏',
    );
    await _expandMore(tester);
    expect(
      sectionY('WORK DIRECTORIES'),
      lessThan(sectionY('SYSTEM TOOLS')),
      reason: '工具格仍在最后',
    );
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('任务流：等我处理 / 正在运行 / 最近使用，等我处理最老的在前且不重复', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final opened = <String>[];
    final client = _client(<String>[], tasks: _fiveTileTasks());

    await tester.pumpWidget(
      _console(
        settings: settings,
        client: client,
        onOpenTask: (task) => opened.add(task.id),
      ),
    );
    await tester.pumpAndSettle();

    Finder streamRow(String section, String id) =>
        find.byKey(ValueKey('air-console-stream-$section-$id'));
    double y(Finder finder) => tester.getTopLeft(finder).dy;

    // 分区顺序：先要动手的，再在跑的，最后是其余的最近使用。
    expect(
      y(find.text('等我处理')),
      lessThan(y(find.text('正在运行'))),
      reason: '要我动手的排在正在运行之前',
    );
    expect(
      y(find.text('正在运行')),
      lessThan(y(find.text('最近使用'))),
      reason: '正在运行排在最近使用之前',
    );

    // 等我处理按 updatedAt 升序：t1（等回答）比 t2（出错）老，先处理老问题。
    expect(streamRow('attention', 't2'), findsOneWidget);
    expect(streamRow('attention', 't1'), findsOneWidget);
    expect(
      y(streamRow('attention', 't1')),
      lessThan(y(streamRow('attention', 't2'))),
    );
    // 「等了多久」用相对时间，不再印绝对钟点。
    expect(
      find.byKey(const ValueKey('air-console-stream-age-t1')),
      findsOneWidget,
    );

    // 一条任务只落一个分区。
    expect(streamRow('running', 'r1'), findsOneWidget);
    expect(streamRow('recent', 'r1'), findsNothing);
    expect(streamRow('recent', 't1'), findsNothing);

    // 最近使用里也不放归档任务，并且按更新时间倒序。
    expect(streamRow('recent', 'n1'), findsOneWidget);
    expect(streamRow('recent', 't3'), findsOneWidget);
    expect(streamRow('recent', 'n2'), findsOneWidget);
    expect(streamRow('recent', 't4'), findsNothing, reason: '归档任务不凑热闹');
    expect(
      y(streamRow('recent', 'n1')),
      lessThan(y(streamRow('recent', 't3'))),
    );
    expect(
      y(streamRow('recent', 't3')),
      lessThan(y(streamRow('recent', 'n2'))),
    );

    // 每行带所属目录名，点一下直达任务。
    expect(
      find.descendant(
        of: streamRow('attention', 't1'),
        matching: find.textContaining('工作目录 A'),
      ),
      findsOneWidget,
    );
    await tester.tap(streamRow('attention', 't1'));
    await tester.pumpAndSettle();
    expect(opened, ['t1']);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('控制台的任务行长按也能标记 / 取消待办，行上的 🚩 跟着服务端走', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final requests = <String>[];
    final todos = <String>[];
    final client = _client(requests, todos: todos);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');
    final flag = find.byKey(const ValueKey('air-task-todo-mark-t3'));
    expect(flag, findsNothing);

    await tester.longPress(_row('t3'));
    await tester.pumpAndSettle();
    expect(requests, contains('/api/air/todos/toggle'));
    expect(todos, ['t3']);
    expect(find.text('已标记为待办「整理文档」'), findsOneWidget);
    expect(flag, findsOneWidget);

    await tester.longPress(_row('t3'));
    await tester.pumpAndSettle();
    expect(todos, isEmpty);
    expect(find.text('已取消待办「整理文档」'), findsOneWidget);
    expect(flag, findsNothing);
    expect(tester.takeException(), isNull);
  });

  testWidgets('成功但需要交互的任务：唯一按钮是「标记达成」，按下后离开等我处理', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final achieved = <String>[];
    final client = _client(
      <String>[],
      achieved: achieved,
      tasks: [
        ..._baseTasks,
        {
          'id': 'done1',
          'dirId': 'd1',
          'title': '等你确认结果',
          'status': 'active',
          'runState': 'succeeded',
          'goalState': 'interact',
          'updatedAt': 1700000050000,
          'resource': const {'residency': 'planned', 'lease': 'idle'},
        },
      ],
    );

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();

    final row = find.byKey(
      const ValueKey('air-console-stream-attention-done1'),
    );
    expect(row, findsOneWidget, reason: '需要我确认结果，属于等我处理');
    final action = find.byKey(
      const ValueKey('air-console-stream-action-done1'),
    );
    expect(action, findsOneWidget);
    expect(find.byTooltip('标记达成'), findsOneWidget);

    await tester.tap(action);
    await tester.pumpAndSettle();
    expect(achieved, ['done1']);
    expect(find.text('已标记为达成目标'), findsOneWidget);
    expect(row, findsNothing, reason: '标记达成后不再需要我处理');
    expect(
      find.byKey(const ValueKey('air-console-stream-action-t1')),
      findsOneWidget,
    );

    await _expandMore(tester);
    expect(_tileValue('needsMe', '2'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('待办行尾唯一按钮：已忽略、手动待办各有自己的动作', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final client = _client(
      <String>[],
      todos: ['t3'],
      ignored: ['i2'],
      tasks: [
        ..._baseTasks,
        {
          'id': 'i2',
          'dirId': 'd1',
          'title': '已忽略的报错',
          'status': 'active',
          'runState': 'error',
          'updatedAt': 1700000150000,
          'resource': const {'residency': 'planned', 'lease': 'idle'},
        },
      ],
    );

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');

    // 空闲但手动标记 → 取消待办。
    expect(find.byTooltip('取消待办'), findsWidgets);
    // 被忽略的异常 → 取消忽略 + 徽标。
    expect(find.byKey(const ValueKey('air-console-action-i2')), findsOneWidget);
    expect(find.byKey(const ValueKey('air-task-ignored-i2')), findsOneWidget);
    expect(
      find.descendant(
        of: find.byKey(const ValueKey('air-console-task-i2')),
        matching: find.byTooltip('取消忽略'),
      ),
      findsOneWidget,
      reason: '忽略压过异常状态，按钮先给取消忽略',
    );
    expect(tester.takeException(), isNull);
  });

  testWidgets('异常行尾唯一按钮是「忽略异常」：移出等我处理但留在异常，可原地取消', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final requests = <String>[];
    final todos = <String>[];
    final ignored = <String>[];
    final client = _client(requests, todos: todos, ignored: ignored);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();

    Finder streamRow(String id) =>
        find.byKey(ValueKey('air-console-stream-attention-$id'));
    expect(streamRow('t1'), findsOneWidget);
    expect(streamRow('t2'), findsOneWidget);

    // 出错的 t2 在等我处理；行尾唯一那颗按钮是「忽略异常」，按下后立刻从
    // 等我处理消失（乐观更新）。
    final ignore = find.byKey(const ValueKey('air-console-stream-action-t2'));
    expect(ignore, findsOneWidget);
    expect(find.byTooltip('忽略异常'), findsOneWidget);
    await tester.tap(ignore);
    await tester.pumpAndSettle();
    expect(requests, contains('/api/air/todos/ignore'));
    expect(ignored, ['t2']);
    expect(streamRow('t2'), findsNothing);
    expect(streamRow('t1'), findsOneWidget);
    expect(find.text('已忽略，有新动静会再提醒'), findsOneWidget);

    // 忽略只把任务移出「等我处理」；「异常」是独立的一格，故障还在，计数不能跟着
    // 消失 —— 否则按一下眼睛，一条报错就从统计里被藏起来了。
    await _expandMore(tester);
    expect(_tileValue('error', '1'), findsOneWidget);
    expect(_tileValue('needsMe', '1'), findsOneWidget);

    // 被忽略的异常仍在异常清单里，带「已忽略」徽标，按钮变成「取消忽略」。
    await _openTile(tester, 'error');
    expect(_row('t2'), findsOneWidget, reason: '忽略不该让报错从异常清单消失');
    expect(_row('t1'), findsNothing);
    expect(
      find.byKey(const ValueKey('air-task-ignored-t2')),
      findsOneWidget,
      reason: '异常清单里要能看出这条已被忽略',
    );
    final inlineUnignore = find.byKey(const ValueKey('air-console-action-t2'));
    expect(inlineUnignore, findsOneWidget);
    expect(
      find.descendant(
        of: find.byKey(const ValueKey('air-console-task-t2')),
        matching: find.byTooltip('取消忽略'),
      ),
      findsOneWidget,
    );

    // 「已忽略」不再是筛选项；取消忽略就在异常这一行原地完成。
    await _openTile(tester, 'all');
    await tester.tap(find.byKey(const ValueKey('air-console-status')));
    await tester.pumpAndSettle();
    expect(find.text('已忽略'), findsOneWidget, reason: '只剩行上的徽标，下拉里没有这一档');
    // 关掉菜单，回到异常格。
    await tester.tap(find.text('全部记录').last);
    await tester.pumpAndSettle();
    await _openTile(tester, 'error');
    final unignore = find.byKey(const ValueKey('air-console-action-t2'));
    await tester.ensureVisible(unignore);
    await tester.pumpAndSettle();
    await tester.tap(unignore);
    await tester.pumpAndSettle();
    expect(ignored, isEmpty);
    expect(find.text('已取消忽略'), findsOneWidget);
    expect(
      find.byKey(const ValueKey('air-task-ignored-t2')),
      findsNothing,
      reason: '取消忽略后徽标消失',
    );
    await tester.pumpWidget(const SizedBox());
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    client.close();
  });

  testWidgets('全部任务的筛选：默认只看没结束的，搜索、状态、目录各收窄一层', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final requests = <String>[];
    final client = _client(requests);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');

    // 默认「进行中与待处理」：归档的那条不出现。
    expect(_row('t1'), findsOneWidget);
    expect(_row('t3'), findsOneWidget);
    expect(_row('t4'), findsNothing);
    expect(find.text('3 条'), findsOneWidget);

    // 搜索先按本地那两条语料筛（标题 + 目录名），服务端结果没回来也不会空着。
    await _type(tester, '支付');
    expect(_row('t1'), findsNothing);
    expect(_row('t2'), findsOneWidget);
    expect(find.text('1 条'), findsOneWidget);

    await _type(tester, '工作目录 B');
    expect(_row('t3'), findsOneWidget);
    expect(_row('t2'), findsNothing);

    await _type(tester, '');

    // 放宽到全部记录，归档的那条就回来了。
    await _pick(tester, 'air-console-status', '全部记录');
    expect(_row('t4'), findsOneWidget);
    expect(find.text('4 条'), findsOneWidget);

    // 删除只在「全部」这一格给：确认弹窗沿用同一条流水线，成功后真的写了服务端。
    await tester.tap(find.byKey(const ValueKey('air-console-delete-t2')));
    await tester.pumpAndSettle();
    expect(find.text('删除任务「支付回调」？'), findsOneWidget);
    await tester.tap(
      find.byKey(const ValueKey('air-console-t2-delete-confirm-ok')),
    );
    await tester.pumpAndSettle();
    expect(requests, contains('/api/task-board/tasks/t2'));

    // 「已归档」只剩归档的那条。
    await _pick(tester, 'air-console-status', '已归档');
    expect(_row('t4'), findsOneWidget);
    expect(_row('t1'), findsNothing);

    // 按目录收窄：t1/t2 在 d1，t3 在 d2。
    await _pick(tester, 'air-console-status', '全部记录');
    await _pick(tester, 'air-console-dir', '工作目录 A');
    expect(_row('t1'), findsOneWidget);
    expect(_row('t2'), findsOneWidget);
    expect(_row('t3'), findsNothing);

    // 空态也要说话，不是一片空白。
    await _type(tester, '不存在的东西');
    expect(find.text('没有符合条件的任务。换个关键词或放宽筛选。'), findsOneWidget);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('有搜索词时，状态那格被换成「全部记录」——归档的命中不会被静默滤掉', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final client = _client(<String>[]);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');

    // 状态一直是默认的「进行中与待处理」，谁也没去动它。
    expect(find.text('进行中与待处理'), findsOneWidget);
    expect(_row('t4'), findsNothing);

    // 搜一条已归档的：服务端命中已归档任务时，默认只看在办会把结果整片滤掉，所以
    // 有搜索词这一格强制按「全部记录」走。
    await _type(tester, '旧任务');
    expect(_row('t4'), findsOneWidget, reason: '有搜索词时不再被状态档静默滤掉');
    // 那一格自己的档位没被改写 —— 清空关键词就回到原样。
    expect(find.text('进行中与待处理'), findsOneWidget);
    await _type(tester, '');
    expect(_row('t4'), findsNothing);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('检索跨目录且带全文：服务端命中能捞出标题里没这个词的任务', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final requests = <String>[];
    final client = _client(
      requests,
      tasks: [
        ..._baseTasks,
        {
          'id': 'x1',
          'dirId': 'd2',
          'title': '重构登录',
          'status': 'active',
          'runState': 'idle',
          'updatedAt': 1700000500000,
          'resource': const {'residency': 'planned', 'lease': 'idle'},
        },
      ],
      searchHits: const ['x1'],
    );

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');
    await _type(tester, 'OAuth');

    // 服务端在对话正文里命中了 x1，标题「重构登录」里并没有 OAuth。
    expect(_row('x1'), findsOneWidget);
    expect(_row('t1'), findsNothing);
    // 两条语料都问了，而且**不带 dirId** —— 控制台是跨目录的一页（Web 那边同一处
    // 也不传 dirId）。
    expect(
      requests,
      contains('/api/task-board/search?q=OAuth&limit=20'),
      reason: '任务板那一路不带 dirId',
    );
    expect(requests, contains('/api/search/messages?q=OAuth&limit=20'));
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('检索拿不到结果就退回本地按标题筛，面板从不空着', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final client = _client(
      <String>[],
      tasks: [
        ..._baseTasks,
        {
          'id': 'x1',
          'dirId': 'd2',
          'title': '重构登录',
          'status': 'active',
          'runState': 'idle',
          'updatedAt': 1700000500000,
          'resource': const {'residency': 'planned', 'lease': 'idle'},
        },
      ],
      searchFails: true,
    );

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');

    // 服务端全挂了：正文命中拿不到，但按标题筛照旧工作。
    await _type(tester, '重构');
    expect(_row('x1'), findsOneWidget);
    expect(_row('t1'), findsNothing);

    await _type(tester, 'OAuth');
    expect(_row('x1'), findsNothing);
    expect(
      find.text('没有符合条件的任务。换个关键词或放宽筛选。'),
      findsOneWidget,
      reason: '搜不到也是「空态在说话」，不是一片空白',
    );
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('搜索范围默认连对话正文一起搜，切成只看标题与摘要要重问一次', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final requests = <String>[];
    final client = _client(requests);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');

    expect(find.text('全部记录（含对话）'), findsOneWidget);
    await _type(tester, '登录');
    expect(requests, contains(_searchPath('/api/search/messages', '登录')));

    requests.clear();
    await _pick(tester, 'air-console-scope', '仅任务标题与摘要');
    expect(
      requests,
      isNot(contains(_searchPath('/api/search/messages', '登录'))),
      reason: '范围换了要重新问服务端，不能只重画',
    );
    expect(requests, contains(_searchPath('/api/task-board/search', '登录')));
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('工作目录栏数的是「没做完几个 / 有几个在跑」，点进去切到那个目录', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final picked = <String>[];
    var library = 0;
    final client = _client(<String>[], tasks: _fiveTileTasks());

    await tester.pumpWidget(
      _console(
        settings: settings,
        client: client,
        onSelectDirectory: picked.add,
        onOpenLibrary: () => library++,
      ),
    );
    await tester.pumpAndSettle();

    // d1：t1 在等回答、t2 出错、r1 在跑（n1 已经做完）→ 三条没做完，一条在跑。
    expect(find.text('3 进行中'), findsOneWidget);
    expect(find.text('1 执行中'), findsOneWidget);
    // d2：t3 没做完（t4 归档、n2 已 done）→ 一条没做完，一条都不在跑，所以把这一栏
    // 的任务总数说出来，而不是写一个 0。
    expect(find.text('1 进行中'), findsOneWidget);
    expect(find.text('3 个任务'), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey('air-console-dir-d2')));
    await tester.pumpAndSettle();
    expect(picked, ['d2']);

    // 那一栏右上角是目录库的出口。
    await tester.tap(find.byKey(const ValueKey('air-console-library')));
    await tester.pumpAndSettle();
    expect(library, 1);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('目录长按拖拽排序：先乐观换位，再把完整顺序写到服务端 ui-layout', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final bodies = <String>[];
    final client = _client(<String>[], uiLayoutBodies: bodies);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();

    double dirY(String id) =>
        tester.getTopLeft(find.byKey(ValueKey('air-console-dir-$id'))).dy;
    expect(dirY('d1'), lessThan(dirY('d2')), reason: '接口默认顺序 d1 在前');

    // 把第一项拖到第二项之后。ReorderableListView 的 newIndex 是「移走前」的
    // 插入位，所以向下拖一格是 (0, 2)，不是 (0, 1)。
    final list = tester.widget<ReorderableListView>(
      find.byType(ReorderableListView),
    );
    list.onReorder(0, 2);
    await tester.pumpAndSettle();

    expect(jsonDecode(bodies.single)['order'], [
      'd2',
      'd1',
    ], reason: '保存的是整列顺序，不是只报被拖的那一个');
    expect(dirY('d2'), lessThan(dirY('d1')), reason: '乐观更新立刻换位');
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('目录排序保存失败：顺序回滚到拖之前，并明确提示', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final bodies = <String>[];
    final client = _client(
      <String>[],
      dirOrderFails: true,
      uiLayoutBodies: bodies,
    );

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();

    double dirY(String id) =>
        tester.getTopLeft(find.byKey(ValueKey('air-console-dir-$id'))).dy;
    final list = tester.widget<ReorderableListView>(
      find.byType(ReorderableListView),
    );
    list.onReorder(0, 2);
    await tester.pumpAndSettle();

    expect(bodies, hasLength(1), reason: '失败也要真的发过请求');
    expect(dirY('d1'), lessThan(dirY('d2')), reason: '失败回滚到原顺序');
    expect(find.textContaining('保存目录顺序失败'), findsOneWidget);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('工具格五格各去各的地方，AI Assistant 走宿主给的那条', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final destinations = <WorkspaceDestination>[];
    var memory = 0, taskgraph = 0, assistant = 0;
    final client = _client(<String>[]);

    await tester.pumpWidget(
      _console(
        settings: settings,
        client: client,
        onOpenDestination: destinations.add,
        onOpenMemory: () => memory++,
        onOpenTaskgraph: () => taskgraph++,
        onOpenAiAssistant: () async => assistant++,
      ),
    );
    await tester.pumpAndSettle();
    await _expandMore(tester);

    await tester.tap(find.byKey(const ValueKey('air-console-ai-assistant')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('air-console-tool-docs')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('air-console-tool-memory')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('air-console-tool-taskgraph')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('air-console-tool-settings')));
    await tester.pumpAndSettle();
    // 宿主没给原生定时任务中心，所以这一格退回老抽屉那条路。
    await tester.tap(find.byKey(const ValueKey('air-console-tool-schedules')));
    await tester.pumpAndSettle();

    expect(assistant, 1);
    expect(memory, 1);
    expect(taskgraph, 1);
    expect(destinations, [
      WorkspaceDestination.docs,
      WorkspaceDestination.global,
      WorkspaceDestination.cron,
    ]);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('宿主给了原生定时任务中心，控制台这两个入口就都不去老抽屉', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final destinations = <WorkspaceDestination>[];
    var schedules = 0;
    final client = _client(<String>[]);

    await tester.pumpWidget(
      _console(
        settings: settings,
        client: client,
        onOpenDestination: destinations.add,
        onOpenSchedules: () => schedules++,
      ),
    );
    await tester.pumpAndSettle();
    await _expandMore(tester);

    await tester.tap(find.byKey(const ValueKey('air-console-tool-schedules')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('air-console-meta-schedules')));
    await tester.pumpAndSettle();
    expect(schedules, 2);
    expect(destinations, isEmpty);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('定时任务读不到只是那行小字说实话，不把整页变成错误页', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final client = _client(<String>[], schedulesFail: true);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();

    // 读不到就说读不到，不拿 0 去充数 —— 0 条启用和「不知道有几条」是两件事。
    await _expandMore(tester);
    expect(find.text('定时任务读取失败：请刷新 Air 页面后重试。'), findsOneWidget);
    expect(find.text('定时任务 0/0 条启用'), findsNothing);
    // 主体照常：任务和目录才是这一页的主体。
    await _expandMore(tester);
    expect(_tileValue('needsMe', '2'), findsOneWidget);
    await _openTile(tester, 'needsMe');
    expect(_row('t1'), findsOneWidget);
    expect(_row('t2'), findsOneWidget);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('「等我处理」那一格的整页出口只在有东西等我时出现，且不属于别的格', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final client = _client(<String>[]);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();

    // 基础夹具有两条要我动手（t1 等我回答、t2 出错），出口带上同一个总数。
    await _openTile(tester, 'needsMe');
    expect(find.text('查看全部 2 条 ›'), findsOneWidget);
    expect(
      find.byKey(const ValueKey('air-console-attention-all')),
      findsOneWidget,
    );
    // 异常那一格是「现在有事」的清单，别处没有这个出口。
    await _openTile(tester, 'error');
    expect(
      find.byKey(const ValueKey('air-console-attention-all')),
      findsNothing,
      reason: '整页出口只挂在「等我处理」那一格后面',
    );
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('没有东西等我时，那一格说实话，也不常驻一个点了没反应的出口', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final client = _client(
      <String>[],
      tasks: [
        {
          'id': 'i1',
          'dirId': 'd1',
          'title': '空转的活',
          'status': 'active',
          'runState': 'idle',
          'updatedAt': 1700000000000,
          'resource': const {'residency': 'planned', 'lease': 'idle'},
        },
      ],
    );

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _expandMore(tester);

    expect(_tileValue('needsMe', '0'), findsOneWidget);
    expect(find.text('当前没有要处理的事'), findsOneWidget);
    expect(find.text('现在没有在跑的任务'), findsOneWidget);

    await _openTile(tester, 'needsMe');
    expect(find.text('没有正在等我的任务。'), findsOneWidget);
    expect(
      find.byKey(const ValueKey('air-console-attention-all')),
      findsNothing,
      reason: '没超过就不该常驻一个点了没反应的「查看全部」',
    );
    await _openTile(tester, 'running');
    expect(find.text('现在没有正在执行的任务。'), findsOneWidget);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('整页「等我处理」是同一份清单：最早的消息在前，点一条先收它自己再交给宿主', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final opened = <String>[];
    // 七条要我动手的（等回答 / 出错），外加两条「最新但不用我动手」的：在跑的
    // r1、空闲的 i1。这两条的时间戳比谁都新 —— 一旦「正在跑」又被算进这份清单，
    // 头一行立刻是 r1，断言当场失败。
    final client = _client(
      <String>[],
      tasks: [
        for (final (id, runState, updatedAt, lease) in const [
          ('i1', 'idle', 950, 'idle'),
          ('r1', 'running', 900, 'running'),
          ('w1', 'waiting', 800, 'idle'),
          ('w2', 'waiting', 700, 'idle'),
          ('e1', 'error', 600, 'idle'),
          ('e2', 'error', 500, 'idle'),
          ('w3', 'waiting', 400, 'idle'),
          ('e3', 'error', 300, 'idle'),
          ('e4', 'error', 200, 'idle'),
          ('r2', 'running', 100, 'running'),
        ])
          {
            'id': id,
            'dirId': 'd1',
            'title': '任务 $id',
            'status': 'active',
            'runState': runState,
            'updatedAt': 1700000000000 + updatedAt,
            'resource': {
              'residency': lease == 'running' ? 'materialized' : 'planned',
              'lease': lease,
            },
          },
      ],
    );

    await tester.pumpWidget(
      _console(
        settings: settings,
        client: client,
        onOpenTask: (task) => opened.add(task.id),
      ),
    );
    await tester.pumpAndSettle();
    await _expandMore(tester);

    // 「等我处理」是等回答与出错两份加起来的那个总数（7）；「异常」只是其中跑出错的四条。
    expect(_tileValue('needsMe', '7'), findsOneWidget);
    expect(_tileValue('error', '4'), findsOneWidget);
    expect(_tileValue('running', '2'), findsOneWidget);

    await _openTile(tester, 'needsMe');
    // 出口带着整份清单的总数。
    expect(find.text('查看全部 7 条 ›'), findsOneWidget);
    for (final id in const ['w1', 'w2', 'e1', 'e2', 'e3', 'e4', 'w3']) {
      expect(_row(id), findsOneWidget, reason: '$id 需要我接手');
    }
    // 执行中的、空闲的从不进这份清单 —— 哪怕它们是最新的两条。
    for (final id in const ['r1', 'r2', 'i1']) {
      expect(_row(id), findsNothing, reason: '$id 不需要我动手，不属于「等我处理」');
    }

    // 整页：同一份清单铺开。
    await tester.tap(find.byKey(const ValueKey('air-console-attention-all')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('air-attention')), findsOneWidget);
    expect(
      find.descendant(of: find.byType(AppBar), matching: find.text('等我处理')),
      findsOneWidget,
      reason: '整页标题改成「等我处理」',
    );
    expect(find.text('7 条 · 按最早消息排序，点击直达'), findsOneWidget);
    for (final id in const ['w1', 'w2', 'e1', 'e2', 'e3', 'e4', 'w3']) {
      expect(find.byKey(ValueKey('air-attention-task-$id')), findsOneWidget);
    }
    for (final id in const ['r1', 'r2', 'i1']) {
      expect(
        find.byKey(ValueKey('air-attention-task-$id')),
        findsNothing,
        reason: '整页是同一份清单，执行中的不该在这里冒出来',
      );
    }
    // 顺序是纯时间的证据：e2(500) 比 w3(400) 新，但整份等我处理按「最早的消息在前」，
    // 所以更老的 w3 排在前面 —— 按紧急度分层则会反过来。
    expect(
      tester.getTopLeft(find.byKey(const ValueKey('air-attention-task-w3'))).dy,
      lessThan(
        tester
            .getTopLeft(find.byKey(const ValueKey('air-attention-task-e2')))
            .dy,
      ),
      reason: '最早的消息在前，不按紧急度分层',
    );
    expect(opened, isEmpty, reason: '只是打开清单，不该顺手开一条任务');

    // 整页里点一条：先把整页收掉，再由宿主导航（否则控制台会留在屏幕上）。
    await tester.tap(find.byKey(const ValueKey('air-attention-task-e3')));
    await tester.pumpAndSettle();
    expect(opened, ['e3']);
    expect(
      find.byKey(const ValueKey('air-attention')),
      findsNothing,
      reason: '点走一条之后整页要收掉',
    );
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('全部任务每页 20 条，四页可翻完 65 条且筛选会回第一页', (tester) async {
    _tallCanvas(tester, size: const Size(900, 4200));
    final settings = await _settings();
    final client = _client(
      <String>[],
      tasks: [
        for (var i = 0; i < 65; i++)
          {
            'id': 'n$i',
            'dirId': 'd1',
            'title': '任务 $i',
            'status': 'active',
            'runState': 'idle',
            'updatedAt': 1700000000000 + i,
            'resource': const {'residency': 'planned', 'lease': 'idle'},
          },
      ],
    );

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');

    expect(find.text('65 条'), findsOneWidget);
    expect(
      find.byKey(const ValueKey('air-console-page-label')),
      findsOneWidget,
    );
    expect(find.text('第 1 / 4 页'), findsOneWidget);
    expect(_row('n64'), findsOneWidget);
    expect(_row('n45'), findsOneWidget);
    expect(_row('n44'), findsNothing);
    await tester.tap(find.byKey(const ValueKey('air-console-page-next')));
    await tester.pumpAndSettle();
    expect(find.text('第 2 / 4 页'), findsOneWidget);
    expect(_row('n44'), findsOneWidget);
    expect(_row('n25'), findsOneWidget);
    await _type(tester, '任务 3');
    expect(find.text('第 1 / 4 页'), findsNothing);
    expect(_row('n3'), findsOneWidget);
    await _type(tester, '');
    for (var i = 0; i < 3; i++) {
      await tester.tap(find.byKey(const ValueKey('air-console-page-next')));
      await tester.pumpAndSettle();
    }
    expect(find.text('第 4 / 4 页'), findsOneWidget);
    expect(_row('n4'), findsOneWidget);
    expect(_row('n0'), findsOneWidget);
    expect(
      tester
          .widget<TextButton>(
            find.byKey(const ValueKey('air-console-page-next')),
          )
          .onPressed,
      isNull,
    );
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('控制台排序复用目录按钮：消息时间与本机访问时间各自生效', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings(
      extra: {
        'air:task-visited-at': jsonEncode({'v2': 9000, 'v1': 1000}),
      },
    );
    final client = _client(
      <String>[],
      tasks: [
        for (final (id, messageAt, updatedAt) in const [
          ('v1', 3000, 1000),
          ('v2', 2000, 5000),
          ('v3', 1000, 9000),
        ])
          {
            'id': id,
            'dirId': 'd1',
            'title': id,
            'status': 'active',
            'runState': 'idle',
            'lastMessageAt': messageAt,
            'updatedAt': updatedAt,
            'resource': const {'residency': 'planned', 'lease': 'idle'},
          },
      ],
    );
    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');
    expect(
      tester.getTopLeft(_row('v1')).dy,
      lessThan(tester.getTopLeft(_row('v2')).dy),
    );
    await tester.tap(find.byKey(const ValueKey('air-task-sort-visit')));
    await tester.pumpAndSettle();
    expect(
      tester.getTopLeft(_row('v2')).dy,
      lessThan(tester.getTopLeft(_row('v1')).dy),
    );
    expect(find.byKey(const ValueKey('air-console-page-label')), findsNothing);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('手机控制台只有整页一层滚动，从任务行可反向滑回页首', (tester) async {
    _tallCanvas(tester, size: const Size(390, 844));
    final settings = await _settings();
    final client = _client(
      <String>[],
      tasks: [
        for (var i = 0; i < 25; i++)
          {
            'id': 'm$i',
            'dirId': 'd1',
            'title': '任务 $i',
            'status': 'active',
            'runState': 'idle',
            'updatedAt': 1700000000000 + i,
            'resource': const {'residency': 'planned', 'lease': 'idle'},
          },
      ],
    );
    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');
    expect(find.byType(ListView), findsOneWidget);
    await tester.ensureVisible(
      find.byKey(const ValueKey('air-console-task-m5')),
    );
    await tester.pumpAndSettle();
    final scroll = tester.state<ScrollableState>(find.byType(Scrollable).first);
    final before = scroll.position.pixels;
    expect(before, greaterThan(0));
    await tester.drag(_row('m5'), const Offset(0, 300));
    await tester.pumpAndSettle();
    expect(scroll.position.pixels, lessThan(before));
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('320px 上排得下：读数带两列、筛选两列、行不横向溢出', (tester) async {
    _tallCanvas(tester, size: const Size(320, 2600));
    final settings = await _settings();
    final client = _client(<String>[]);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _openTile(tester, 'all');

    expect(tester.takeException(), isNull);
    for (final id in const ['running', 'needsMe', 'error', 'today', 'all']) {
      expect(_tile(id), findsOneWidget);
    }
    expect(find.byKey(const ValueKey('air-console-scope')), findsOneWidget);
    expect(find.byKey(const ValueKey('air-console-status')), findsOneWidget);
    expect(find.byKey(const ValueKey('air-console-dir')), findsOneWidget);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('读数带是一条压扁的窄带，不跟任务抢高度', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final client = _client(<String>[]);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    await _expandMore(tester);

    final card = tester.getSize(_tile('all'));
    // 钉住「确实压扁了」，不钉死具体数值 —— 那会在下次微调时变成噪声。
    expect(card.height, lessThan(120), reason: '统计格实测 ${card.height}');
    final value = tester.widget<Text>(_tileValue('all', '3'));
    expect(value.style?.fontSize, lessThanOrEqualTo(20));
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  // ── 首启配置卡（Web `#setup-card`，2.0 起住在控制台最上方） ────────────────
  // 裸 /air 落的就是这一页，所以引导必须开在这儿 —— 它是新用户唯一会看到的
  // 第一屏。亮不亮只看一件事：`/api/aux/config` 里有没有 providerId。

  testWidgets('aux 没配就亮首启卡，配好了不亮', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();

    final unconfigured = _client(<String>[], auxConfigured: () => false);
    await tester.pumpWidget(_console(settings: settings, client: unconfigured));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('air-console-setup')), findsOneWidget);
    expect(find.text(t('airSetupTitle')), findsOneWidget);
    expect(
      find.byKey(const ValueKey('air-console-setup-import')),
      findsOneWidget,
    );
    expect(find.byKey(const ValueKey('air-console-setup-aux')), findsOneWidget);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    unconfigured.close();

    final configured = _client(<String>[]);
    await tester.pumpWidget(_console(settings: settings, client: configured));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('air-console-setup')), findsNothing);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    configured.close();
  });

  testWidgets('首启卡两颗动作各去各的地方；从 AI Assistant 页回来会重查一次', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    var auxConfigured = false;
    final destinations = <WorkspaceDestination>[];
    var assistant = 0;
    final client = _client(<String>[], auxConfigured: () => auxConfigured);

    await tester.pumpWidget(
      _console(
        settings: settings,
        client: client,
        onOpenDestination: destinations.add,
        // 宿主那一页在测试里不真去：这里只演「它关掉之前，配置被配好了」。
        onOpenAiAssistant: () async {
          assistant++;
          auxConfigured = true;
        },
      ),
    );
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey('air-console-setup-import')));
    await tester.pumpAndSettle();
    expect(destinations, [WorkspaceDestination.provider]);

    await tester.tap(find.byKey(const ValueKey('air-console-setup-aux')));
    await tester.pumpAndSettle();
    expect(assistant, 1);
    // 刚在那一页配好 —— 卡片当场消失，不用等下一次刷新（同 Web 离开 aux 页重查）。
    expect(find.byKey(const ValueKey('air-console-setup')), findsNothing);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  testWidgets('一个 CLI 都没装时，首启卡直接说清并提供官方安装命令', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final client = _client(
      <String>[],
      auxConfigured: () => false,
      cliAvailability: const {'claude': false, 'codex': false},
    );

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();

    expect(
      find.byKey(const ValueKey('air-console-setup-cli-missing')),
      findsOneWidget,
    );
    // 拿不到命令（接口失败）时这一行空着，但卡片照旧把话说全 —— 所以只断言
    // 「命令取到了」，不把它当成卡片成立的前提。
    expect(
      find.textContaining('npm i -g @anthropic-ai/claude-code'),
      findsOneWidget,
    );
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });

  // 放在这一组最后：它落的是这台设备的本地偏好（`air:setup-dismissed`），
  // SettingsService 是单例，之后才跑的用例不该吃到这一笔。
  testWidgets('「暂时跳过」把卡片收掉并记在本机，重开这一页也不再亮', (tester) async {
    _tallCanvas(tester);
    final settings = await _settings();
    final client = _client(<String>[], auxConfigured: () => false);

    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('air-console-setup')), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey('air-console-setup-dismiss')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('air-console-setup')), findsNothing);
    // 跳过的只是这张卡，不是那项配置 —— 所以它记在本机，不写服务端。
    expect(settings.airSetupDismissed, isTrue);

    await tester.pumpWidget(const SizedBox());
    await tester.pumpWidget(_console(settings: settings, client: client));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('air-console-setup')), findsNothing);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
    client.close();
  });
}
