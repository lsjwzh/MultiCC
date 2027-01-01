import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/air_task_group.dart';
import 'package:multicc_app/services/air_service.dart';
import 'package:multicc_app/services/air_sync_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/air/air_mobile_workspace.dart';
import 'package:shared_preferences/shared_preferences.dart';

Map<String, dynamic> task(String id, {String? topic}) => {
  'id': id,
  'title': 'Task $id',
  'dirId': 'd',
  'status': 'active',
  'updatedAt': id == 'h0' ? 1 : 0,
  'aiTopic': topic,
};

void main() {
  setUpAll(() => I18n.init('zh'));

  test(
    'live topics survive local edits and yield only to personal assignments',
    () {
      final live = AirTask.fromJson(
        task('a', topic: 'Build'),
      ).copyWith(manualTodo: true);
      final groups = AirTaskGroup.topics(
        folders: [
          const AirTaskGroup('folder:1', 'Work', ['b']),
        ],
        live: [
          live,
          AirTask.fromJson(task('b', topic: 'Build')),
          AirTask.fromJson({...task('e'), 'status': 'archived'}),
        ],
        cached: {
          'groups': [
            {
              'name': 'Other',
              'ids': ['a', 'b', 'e'],
            },
            {
              'name': 'build',
              'ids': ['c'],
            },
          ],
          'ungrouped': ['d', 'c'],
        },
        unassigned: 'Pending',
      );
      expect(groups.map((g) => g.name), ['Build', 'Pending']);
      expect(groups.first.ids, ['a', 'c']);
      expect(groups.last.ids, ['d']);
    },
  );

  late Map<String, dynamic> board;
  late List<http.Request> requests;
  late Map<String, dynamic> topics;
  late bool conflict;
  late bool unavailable;
  AirTask? opened;
  late AirSyncService sync;

  Future<void> open(
    WidgetTester tester, {
    bool indexed = false,
    bool settle = true,
  }) async {
    SharedPreferences.setMockInitialValues({
      'multicc_host': 'http://localhost:3000',
    });
    final client = MockClient((req) async {
      requests.add(req);
      http.Response response(Object body, [int status = 200]) =>
          http.Response.bytes(utf8.encode(jsonEncode(body)), status);
      switch (req.url.path) {
        case '/api/air/sync':
          return response({}, 404);
        case '/api/air':
          // A lagging snapshot should not resurrect the confirmed deletion.
          return response({
            'tasks': [task('a', topic: 'Build')],
          });
        case '/api/air/groups/delete':
          if (conflict) return response({'code': 'group_conflict'}, 409);
          final body = jsonDecode(req.body);
          final ids = body['taskIds'] as List;
          final skipped = ids.where((id) => id == 'busy').toList();
          if (body['groupId'].startsWith('folder:')) {
            board['revision']++;
            board['folders'].removeWhere((row) => row['id'] == body['groupId']);
          }
          return response({
            ...board,
            'deleted': ids.where((id) => id != 'busy').toList(),
            'skipped': [
              for (final id in skipped) {'id': id, 'reason': 'task_busy'},
            ],
          });
        case '/api/air/groups':
          if (unavailable) return response({}, 500);
          if (req.method == 'POST') {
            if (conflict) return response({'code': 'group_conflict'}, 409);
            board = jsonDecode(req.body);
            board['revision']++;
          }
          return response(board);
        case '/api/air/topics':
          if (req.method == 'POST') topics['state'] = 'ready';
          return response(topics);
        case '/api/air/page':
          if (req.url.queryParameters['ids'] == null) {
            return response({
              'pages': 2,
              'tasks': [task('page-${req.url.queryParameters['page']}')],
            });
          }
          final ids = req.url.queryParameters['ids']!.split(',');
          return response({
            'tasks': [for (final id in ids) task(id)],
          });
        default:
          throw StateError('Unexpected ${req.url}');
      }
    });
    final service = AirService(
      settings: await SettingsService.getInstance(),
      httpClient: client,
    );
    sync = AirSyncService(service)
      ..snapshot = AirSnapshot.fromJson({
        if (indexed) 'cursor': 'live:1',
        'directories': [
          {'id': 'd', 'name': 'Project D'},
        ],
        'tasks': [task('a', topic: 'Build')],
      });
    addTearDown(() {
      sync.dispose();
      service.close();
      client.close();
    });
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(360, 800);
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: AirMobileWorkspace(
            data: sync.snapshot,
            sync: sync,
            directoryId: null,
            recentTasks: const [],
            onOpenTask: (task) => opened = task,
            onRefresh: () async {},
            onResource: (_) {},
          ),
        ),
      ),
    );
    expect(requests, isEmpty);
    await tester.tap(find.byKey(const ValueKey('air-group-board')));
    await tester.pump();
    if (settle) await tester.pumpAndSettle();
  }

  Future<void> tap(WidgetTester tester, Finder finder) async {
    await tester.tap(finder);
    await tester.pumpAndSettle();
  }

  setUp(() {
    requests = [];
    board = {
      'revision': 3,
      'folders': [
        {'id': 'folder:1', 'name': 'Work', 'ids': <String>[]},
      ],
    };
    topics = {'state': 'ready', 'groups': [], 'ungrouped': []};
    conflict = false;
    unavailable = false;
    opened = null;
  });

  testWidgets(
    'empty folder stays empty, old members load in pages and open from the board',
    (tester) async {
      topics['groups'] = [
        {'name': 'History', 'ids': List.generate(101, (i) => 'h$i')},
      ];
      await open(tester);
      await tap(tester, find.text('Work'));
      expect(requests.where((r) => r.url.path.endsWith('/page')), isEmpty);
      await tap(tester, find.byType(BackButton));
      await tap(tester, find.text('History'));
      final pages = requests.where((r) => r.url.path.endsWith('/page'));
      expect(
        pages.map((r) => r.url.queryParameters['ids']!.split(',').length),
        [50, 50, 1],
      );
      await tap(tester, find.byKey(const ValueKey('air-task-h0')));
      expect(opened?.id, startsWith('h'));
      expect(find.byKey(const ValueKey('air-group-board')), findsOneWidget);
    },
  );

  testWidgets(
    'moving a task persists the revision and immediately overrides the AI topic',
    (tester) async {
      await open(tester);
      await tap(tester, find.text('Build'));
      await tap(tester, find.byTooltip(t('airGroupMove')));
      await tap(tester, find.text('Work'));
      final saved = requests.singleWhere((req) => req.method == 'POST');
      expect(jsonDecode(saved.body)['revision'], 3);
      expect(board['folders'].first['ids'], ['a']);
      await tap(tester, find.byType(BackButton));
      expect(find.text('Build'), findsNothing);
      await tap(tester, find.text('Work'));
      expect(find.byKey(const ValueKey('air-task-a')), findsOneWidget);
    },
  );

  testWidgets(
    'failed group reads keep live topics usable and conflicts reload without overwriting',
    (tester) async {
      unavailable = true;
      await open(tester);
      expect(find.text('Build'), findsOneWidget);
      unavailable = false;
      await tap(tester, find.text(t('airGroupLoadFailed')));
      await tap(tester, find.text('Build'));
      await tap(tester, find.byTooltip(t('airGroupMove')));
      conflict = true;
      await tap(tester, find.text('Work'));
      expect(find.text(t('airGroupConflict')), findsOneWidget);
      expect(board['revision'], 3);
      expect(requests.last.method, 'GET');
      expect(requests.last.url.path, '/api/air/groups');
      expect(find.byKey(const ValueKey('air-task-a')), findsOneWidget);
    },
  );

  testWidgets('directory pages load independently of the mobile recent list', (
    tester,
  ) async {
    await open(tester, indexed: true);
    await tap(tester, find.text('Project D'));
    expect(find.byKey(const ValueKey('air-task-page-1')), findsOneWidget);
    await tap(tester, find.text(t('airLoadMore')));
    expect(requests.last.url.queryParameters['dirId'], 'd');
    expect(find.byKey(const ValueKey('air-task-page-2')), findsOneWidget);
    expect(find.text(t('airLoadMore')), findsNothing);
  });

  testWidgets('confirm twice before deleting a personal folder and its task', (
    tester,
  ) async {
    await open(tester);
    await tap(tester, find.text(t('airAdminAllTasks')));
    await tap(tester, find.byTooltip(t('airGroupMove')));
    await tap(tester, find.text(t('airGroupNew')));
    await tester.enterText(find.byType(TextFormField), 'work');
    await tap(tester, find.text(t('save')));
    expect(find.text(t('airGroupInvalid')), findsOneWidget);
    await tester.enterText(find.byType(TextFormField), 'Design');
    await tap(tester, find.text(t('save')));
    expect(board['folders'].first['ids'], ['a']);
    await tap(tester, find.byType(BackButton));
    await tap(tester, find.byTooltip(t('airGroupManage', {'name': 'Design'})));
    await tester.enterText(find.byType(TextFormField), 'Research');
    await tap(tester, find.text(t('save')));
    await tap(
      tester,
      find.byTooltip(t('airGroupManage', {'name': 'Research'})),
    );
    await tap(tester, find.text(t('delete')));
    final scope = {'name': 'Research', 'n': '1'};
    expect(find.text(t('airGroupConfirm', scope)), findsOneWidget);
    await tap(tester, find.text(t('airGroupProceed')));
    expect(find.text(t('airGroupFinalConfirm', scope)), findsOneWidget);
    expect(requests.where((r) => r.url.path.endsWith('/delete')), isEmpty);
    await tap(tester, find.text(t('airGroupPermanent')));
    final req = requests.singleWhere((r) => r.url.path.endsWith('/delete'));
    expect(jsonDecode(req.body), {
      'revision': 5,
      'groupId': startsWith('folder:'),
      'taskIds': ['a'],
      'confirmed': true,
    });
    expect(board['folders'].length, 1);
    expect(find.text('Build'), findsNothing);
    expect(find.text('Research'), findsNothing);
    sync.pause();
  });

  testWidgets(
    'AI delete cancels, rejects stale membership, then keeps protected tasks',
    (tester) async {
      topics['groups'] = [
        {
          'name': 'Build',
          'ids': ['a', 'busy', 'manual'],
        },
      ];
      topics['ungrouped'] = ['pending'];
      board['folders'].first['ids'] = ['manual'];
      await open(tester);
      final remove = find.byTooltip(
        t('airGroupDeleteLabel', {'name': 'Build'}),
      );
      expect(find.byIcon(Icons.delete_outline), findsOneWidget);
      await tap(tester, remove);
      await tap(tester, find.text(t('airGroupProceed')));
      await tap(tester, find.text(t('cancel')));
      expect(requests.where((r) => r.url.path.endsWith('/delete')), isEmpty);
      for (final stale in [true, false]) {
        conflict = stale;
        await tap(tester, remove);
        await tap(tester, find.text(t('airGroupProceed')));
        await tap(tester, find.text(t('airGroupPermanent')));
        final request = requests.lastWhere(
          (r) => r.url.path.endsWith('/delete'),
        );
        expect(jsonDecode(request.body), {
          'revision': 3,
          'groupId': 'topic:build',
          'taskIds': ['a', 'busy'],
          'confirmed': true,
        });
        if (stale) {
          expect(find.text(t('airGroupChanged')), findsOneWidget);
          await tester.pump(const Duration(seconds: 5));
          await tester.pumpAndSettle();
        }
      }
      expect(find.textContaining(t('airErrTaskBusy')), findsOneWidget);
      await tap(tester, find.text('Build'));
      expect(find.byKey(const ValueKey('air-task-busy')), findsOneWidget);
      expect(find.byKey(const ValueKey('air-task-a')), findsNothing);
      sync.pause();
    },
  );

  testWidgets('pending AI batches only continue while the board is open', (
    tester,
  ) async {
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    topics['state'] = 'pending';
    topics['remaining'] = 1;
    await open(tester, settle: false);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
    await tester.pump(const Duration(seconds: 1));
    expect(requests.where((r) => r.method == 'POST'), isEmpty);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pump();
    await tester.pump(const Duration(seconds: 1));
    await tester.pumpAndSettle();
    expect(requests.where((r) => r.method == 'POST').length, 1);
    await tester.pageBack();
    await tester.pumpAndSettle();
    final count = requests.length;
    await tester.pump(const Duration(seconds: 20));
    expect(requests.length, count);
  });

  testWidgets('prompt template dialog and recluster button post strategy', (
    tester,
  ) async {
    topics['presets'] = [
      {'id': 'goal', 'name': '核心目标', 'prompt': '按目标聚类'},
      {'id': 'stage', 'name': '行动阶段', 'prompt': '按阶段聚类'},
      {'id': 'custom', 'name': '自定义', 'prompt': ''},
    ];
    topics['config'] = {'presetId': 'goal', 'customPrompt': ''};
    await open(tester);
    expect(find.byKey(const ValueKey('air-topic-prompt-btn')), findsOneWidget);
    expect(
      find.byKey(const ValueKey('air-topic-recluster-btn')),
      findsOneWidget,
    );
    await tap(tester, find.byKey(const ValueKey('air-topic-prompt-btn')));
    await tap(tester, find.text(t('airTopicPresetStage')));
    await tap(tester, find.text(t('airTopicPromptSave')));
    final post = requests.lastWhere(
      (r) => r.method == 'POST' && r.url.path == '/api/air/topics',
    );
    expect(jsonDecode(post.body), {
      'presetId': 'stage',
      'customPrompt': '',
      'recluster': true,
      'infer': false,
    });
    await tap(tester, find.byKey(const ValueKey('air-topic-recluster-btn')));
    final recluster = requests.lastWhere(
      (r) => r.method == 'POST' && r.url.path == '/api/air/topics',
    );
    expect(jsonDecode(recluster.body), {'recluster': true, 'infer': false});
  });
}
