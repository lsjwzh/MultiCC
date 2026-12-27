import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:provider/provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/providers/session_manager.dart';
import 'package:multicc_app/screens/chat_screen.dart';
import 'package:multicc_app/screens/main_shell.dart';
import 'package:multicc_app/services/notification_service.dart';
import 'package:multicc_app/services/onboarding_store.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/computer_spaces_shell.dart';

http.Response _json(Object body, [int status = 200]) => http.Response.bytes(
  utf8.encode(jsonEncode(body)),
  status,
  headers: {'content-type': 'application/json; charset=utf-8'},
);

Future<SettingsService> _settings() async {
  SharedPreferences.setMockInitialValues({
    'multicc_host': 'http://127.0.0.1:1',
    'multicc_token': 'secret',
    OnboardingStore.doneKey: '1',
  });
  final s = await SettingsService.getInstance();
  await s.save(host: 'http://127.0.0.1:1', token: 'secret');
  return s;
}

Future<void> _drain([int ticks = 8]) async {
  for (var i = 0; i < ticks; i++) {
    await Future<void>.delayed(const Duration(milliseconds: 5));
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => I18n.init('zh'));

  group('NotificationService payload encoding', () {
    test('local sessions keep plain sessionId; remote sessions keep machine scope', () {
      expect(NotificationService.encodePayload('sess-1'), 'sess-1');
      expect(
        NotificationService.encodePayload('sess-1', machineId: ''),
        'sess-1',
      );
      expect(
        NotificationService.encodePayload('sess-1', machineId: 'machine_a'),
        'machine:machine_a:sess-1',
      );

      final local = NotificationService.parsePayload('sess-1');
      expect(local.machineId, isNull);
      expect(local.sessionId, 'sess-1');

      final remote = NotificationService.parsePayload(
        'machine:machine_a:task:sub:1',
      );
      expect(remote.machineId, 'machine_a');
      expect(remote.sessionId, 'task:sub:1');
    });
  });

  group('SessionManager.openSessionFromNotification', () {
    test(
      'resolves task-bound hidden session absent from /api/sessions, preserves autoCommit and marks task seen',
      () async {
        final requests = <String>[];
        final client = MockClient((request) async {
          requests.add(request.url.path);
          if (request.url.path == '/api/directories') {
            return _json([
              {'id': 'dir-1', 'name': 'MultiCC', 'path': '/repo'},
            ]);
          }
          if (request.url.path == '/api/sessions') {
            // Task-bound hidden sessions are deliberately omitted here.
            return _json([]);
          }
          if (request.url.path == '/api/sessions/task-sess-1') {
            return _json({
              'id': 'task-sess-1',
              'dirId': 'dir-1',
              'label': '修复通知跳转',
              'cli': 'codex',
              'cwd': '/repo/wt',
              'createdAt': '2026-12-27T10:00:00.000Z',
              'taskBoundTaskId': 'tsk_42',
              'autoCommit': false,
            });
          }
          if (request.url.path == '/api/air/tasks/tsk_42/open') {
            return _json({'ok': true});
          }
          return _json({}, 404);
        });

        var revealed = 0;
        final mgr = SessionManager(
          settings: await _settings(),
          httpClient: client,
          onNotificationReveal: () => revealed++,
        );
        await _drain();

        mgr.openSessionFromNotification('task-sess-1');
        await _drain();

        expect(revealed, 1);
        expect(mgr.activeSessionId, 'task-sess-1');
        final provider = mgr.activeProvider;
        expect(provider, isNotNull);
        expect(provider!.displayName, '修复通知跳转');
        expect(provider.dirName, 'MultiCC');
        expect(provider.historyArchive, isTrue);
        expect(provider.taskBoundTaskId, 'tsk_42');
        expect(mgr.autoCommitFor('task-sess-1'), isFalse);
        expect(requests, contains('/api/sessions/task-sess-1'));
        expect(requests, contains('/api/air/tasks/tsk_42/open'));

        // Collapse back home, then tap again — reuses provider without re-fetching /api/sessions/:id.
        mgr.goToSessionList();
        expect(mgr.activeSessionId, isNull);
        requests.clear();

        mgr.openSessionFromNotification('task-sess-1');
        await _drain();

        expect(revealed, 2);
        expect(mgr.activeSessionId, 'task-sess-1');
        expect(requests, isNot(contains('/api/sessions/task-sess-1')));
        expect(requests, contains('/api/air/tasks/tsk_42/open'));

        mgr.dispose();
        client.close();
      },
    );

    test(
      'retries task-bound resolution if first lookup hits a wake-up error but dashboard succeeds',
      () async {
        var detailCalls = 0;
        final client = MockClient((request) async {
          if (request.url.path == '/api/directories') {
            return _json([]);
          }
          if (request.url.path == '/api/sessions') {
            return _json([]);
          }
          if (request.url.path == '/api/sessions/task-wake') {
            detailCalls++;
            if (detailCalls == 1) {
              throw Exception('socket still waking');
            }
            return _json({
              'id': 'task-wake',
              'label': '唤醒重试任务',
              'cli': 'claude',
              'taskBoundTaskId': 'tsk_wake',
            });
          }
          if (request.url.path == '/api/air/tasks/tsk_wake/open') {
            return _json({'ok': true});
          }
          return _json({}, 404);
        });

        final mgr = SessionManager(
          settings: await _settings(),
          httpClient: client,
        );
        await _drain();

        mgr.openSessionFromNotification('task-wake');
        await _drain();

        expect(detailCalls, 2);
        expect(mgr.activeSessionId, 'task-wake');
        mgr.dispose();
        client.close();
      },
    );

    test(
      'cold-start tap opens fleet chat and terminal sessions once dashboard loads',
      () async {
        final gate = Completer<void>();
        final client = MockClient((request) async {
          if (request.url.path == '/api/sessions' ||
              request.url.path == '/api/directories') {
            await gate.future;
          }
          if (request.url.path == '/api/directories') {
            return _json([
              {'id': 'dir-1', 'name': 'Repo', 'path': '/repo'},
            ]);
          }
          if (request.url.path == '/api/sessions') {
            return _json([
              {
                'id': 'fleet-chat-1',
                'dirId': 'dir-1',
                'label': '主会话',
                'cli': 'claude',
                'kind': 'chat',
                'cwd': '/repo',
                'createdAt': '2026-12-27T10:00:00.000Z',
              },
              {
                'id': 'fleet-term-1',
                'dirId': 'dir-1',
                'label': '终端',
                'cli': 'claude',
                'kind': 'terminal',
                'cwd': '/repo',
                'createdAt': '2026-12-27T10:00:00.000Z',
              },
            ]);
          }
          if (request.url.path == '/api/sessions/fleet-chat-1') {
            return _json({
              'id': 'fleet-chat-1',
              'cli': 'claude',
              'taskBoundTaskId': null,
            });
          }
          return _json({}, 404);
        });

        final mgr = SessionManager(
          settings: await _settings(),
          httpClient: client,
        );
        mgr.openSessionFromNotification('fleet-chat-1');
        expect(mgr.activeSessionId, isNull);

        gate.complete();
        await _drain();

        expect(mgr.activeSessionId, 'fleet-chat-1');
        expect(mgr.activeProvider?.historyArchive, isFalse);

        // Terminal session notification populates pendingTerminalSession.
        mgr.openSessionFromNotification('fleet-term-1');
        expect(mgr.pendingTerminalSession?.id, 'fleet-term-1');

        mgr.dispose();
        client.close();
      },
    );

    test(
      'rapid second notification tap supersedes an earlier slow task lookup',
      () async {
        final slowFirst = Completer<http.Response>();
        final client = MockClient((request) async {
          if (request.url.path == '/api/directories' ||
              request.url.path == '/api/sessions') {
            return _json([]);
          }
          if (request.url.path == '/api/sessions/task-slow') {
            return slowFirst.future;
          }
          if (request.url.path == '/api/sessions/task-fast') {
            return _json({
              'id': 'task-fast',
              'label': '快任务',
              'cli': 'codex',
              'taskBoundTaskId': 'tsk_fast',
            });
          }
          return _json({'ok': true});
        });

        final mgr = SessionManager(
          settings: await _settings(),
          httpClient: client,
        );
        await _drain();

        mgr.openSessionFromNotification('task-slow');
        mgr.openSessionFromNotification('task-fast');
        await _drain();
        expect(mgr.activeSessionId, 'task-fast');

        // Late resolution of the first tap must not steal focus back.
        slowFirst.complete(
          _json({
            'id': 'task-slow',
            'label': '慢任务',
            'cli': 'codex',
            'taskBoundTaskId': 'tsk_slow',
          }),
        );
        await _drain();
        expect(mgr.activeSessionId, 'task-fast');

        mgr.dispose();
        client.close();
      },
    );

    test(
      'remote machine payload forwards to onRemoteNotificationTap instead of local lookup',
      () async {
        final forwarded = <(String, String)>[];
        final client = MockClient((_) async => _json([]));
        final mgr = SessionManager(
          settings: await _settings(),
          httpClient: client,
          onRemoteNotificationTap: (machineId, sessionId) {
            forwarded.add((machineId, sessionId));
          },
        );
        await _drain();

        mgr.openSessionFromNotification('machine:machine_a:remote-task-1');
        expect(forwarded, [('machine_a', 'remote-task-1')]);
        expect(mgr.activeSessionId, isNull);

        mgr.dispose();
        client.close();
      },
    );
  });

  group('UI reveal on notification tap', () {
    testWidgets(
      'MainShell pops pushed routes to reveal the task chat when notification is tapped',
      (tester) async {
        tester.view.physicalSize = const Size(390, 844);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final client = MockClient((request) async {
          if (request.url.path == '/api/directories' ||
              request.url.path == '/api/sessions') {
            return _json([]);
          }
          if (request.url.path == '/api/sessions/task-pop-1') {
            return _json({
              'id': 'task-pop-1',
              'label': '弹窗后跳转的任务',
              'cli': 'codex',
              'taskBoundTaskId': 'tsk_pop',
            });
          }
          return _json({'ok': true});
        });

        final settings = await _settings();
        final mgr = SessionManager(settings: settings, httpClient: client);
        final navKey = GlobalKey<NavigatorState>();
        await tester.pumpWidget(
          ChangeNotifierProvider<SessionManager>.value(
            value: mgr,
            child: MaterialApp(
              navigatorKey: navKey,
              home: MainShell(settings: settings),
            ),
          ),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 50));

        // User navigates to a pushed page on top of MainShell (e.g. Settings).
        navKey.currentState!.push(
          MaterialPageRoute<void>(
            builder: (_) => const Scaffold(body: Text('PUSHED_SETTINGS_PAGE')),
          ),
        );
        for (var i = 0; i < 20; i++) {
          await tester.pump(const Duration(milliseconds: 20));
        }
        expect(find.text('PUSHED_SETTINGS_PAGE'), findsOneWidget);

        // User taps a notification for a task-bound session.
        mgr.openSessionFromNotification('task-pop-1');
        for (var i = 0; i < 30; i++) {
          await tester.pump(const Duration(milliseconds: 20));
        }

        expect(find.text('PUSHED_SETTINGS_PAGE'), findsNothing);
        expect(mgr.activeSessionId, 'task-pop-1');
        expect(find.byType(ChatView), findsOneWidget);

        await tester.pumpWidget(const SizedBox.shrink());
        await tester.pump();
        mgr.dispose();
        client.close();
      },
    );

    testWidgets(
      'ComputerSpacesShell exits overview and switches back to local space on notification tap',
      (tester) async {
        tester.view.physicalSize = const Size(390, 844);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final transport = MockClient((request) async {
          if (request.url.path == '/api/machines') {
            return _json({
              'self': {'id': 'machine_entry', 'name': '本机', 'local': true},
              'machines': [
                {
                  'id': 'machine_a',
                  'name': '远端机',
                  'origin': 'https://remote.example',
                },
              ],
            });
          }
          if (request.url.path.endsWith('/api/air')) {
            return _json({
              'directories': [],
              'tasks': [],
              'sessions': [],
              'clis': [],
            });
          }
          return _json({});
        });

        final settings = await _settings();
        await tester.pumpWidget(
          MaterialApp(
            home: ComputerSpacesShell(
              settings: settings,
              httpClient: transport,
            ),
          ),
        );
        for (var i = 0; i < 30; i++) {
          await tester.pump(const Duration(milliseconds: 16));
        }

        final scope = tester.widget<SpacesScope>(
          find.byType(SpacesScope).first,
        );
        final remote = scope.machines.firstWhere((m) => !m.local);
        scope.switchToMachine(remote);
        scope.enterOverview();
        for (var i = 0; i < 30; i++) {
          await tester.pump(const Duration(milliseconds: 16));
        }

        var currentScope = tester.widget<SpacesScope>(
          find.byType(SpacesScope).first,
        );
        expect(currentScope.activeMachine.id, 'machine_a');
        expect(currentScope.inOverview, isTrue);

        // Simulate a local OS notification tap while in overview on a remote machine.
        NotificationService.debugDeliverTap('some-local-task');
        for (var i = 0; i < 30; i++) {
          await tester.pump(const Duration(milliseconds: 16));
        }

        currentScope = tester.widget<SpacesScope>(
          find.byType(SpacesScope).first,
        );
        expect(currentScope.activeMachine.local, isTrue);
        expect(currentScope.inOverview, isFalse);

        await tester.pumpWidget(const SizedBox.shrink());
        for (var i = 0; i < 10; i++) {
          await tester.pump(const Duration(milliseconds: 16));
        }
        transport.close();
      },
    );

    test(
      'notification tap cancels an in-flight openChatAfterLoad so stale open does not overwrite target',
      () async {
        final taskCompleter = Completer<Session>();
        final notifCompleter = Completer<http.Response>();
        final client = MockClient((request) async {
          if (request.url.path == '/api/sessions') return _json([]);
          if (request.url.path == '/api/directories') {
            return _json([
              {'id': 'dir-1', 'name': 'multicc', 'path': '/tmp/multicc'},
            ]);
          }
          if (request.url.path == '/api/sessions/task-notif-win') {
            return notifCompleter.future;
          }
          if (request.url.path == '/api/air/tasks/tsk_win/open') {
            return _json({'ok': true});
          }
          return _json({});
        });
        final mgr = SessionManager(
          settings: await _settings(),
          httpClient: client,
        );
        await _drain();

        // Start a slow card-tap load.
        final cardFuture = mgr.openChatAfterLoad(
          title: 'Old Task',
          load: () => taskCompleter.future,
        );
        expect(mgr.pendingChatOpen, isNotNull);

        // User taps a notification while the card load is still in flight.
        mgr.openSessionFromNotification('task-notif-win');
        expect(mgr.pendingChatOpen, isNull);

        // Even if the old card load completes first, it must not open.
        taskCompleter.complete(
          Session(
            id: 'task-old-card',
            dirId: 'dir-1',
            label: 'Old Task',
            cli: SessionCli.claude,
            kind: SessionKind.chat,
            cwd: '/tmp/multicc',
            createdAt: DateTime.now(),
            taskBoundTaskId: 'tsk_old',
          ),
        );
        expect(await cardFuture, isFalse);
        expect(mgr.activeSessionId, isNull);

        // Notification lookup resolves and opens the tapped task.
        notifCompleter.complete(
          _json({
            'id': 'task-notif-win',
            'dirId': 'dir-1',
            'label': 'Notification Winner',
            'cli': 'claude',
            'kind': 'chat',
            'cwd': '/tmp/multicc',
            'createdAt': '2026-12-27T10:00:00Z',
            'taskBoundTaskId': 'tsk_win',
          }),
        );
        await _drain();

        expect(mgr.activeSessionId, 'task-notif-win');

        mgr.dispose();
        client.close();
      },
    );

    testWidgets(
      'ComputerSpacesShell queues remote notification tap until machines finish loading',
      (tester) async {
        tester.view.physicalSize = const Size(390, 844);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);

        final machinesCompleter = Completer<http.Response>();
        final transport = MockClient((request) async {
          if (request.url.path == '/api/machines') {
            return machinesCompleter.future;
          }
          if (request.url.path.endsWith('/api/air')) {
            return _json({
              'directories': [],
              'tasks': [],
              'sessions': [],
              'clis': [],
            });
          }
          return _json({});
        });

        final settings = await _settings();
        await tester.pumpWidget(
          MaterialApp(
            home: ComputerSpacesShell(
              settings: settings,
              httpClient: transport,
            ),
          ),
        );
        for (var i = 0; i < 5; i++) {
          await tester.pump(const Duration(milliseconds: 16));
        }

        // Cold-start remote notification arrives before /api/machines returns.
        NotificationService.debugDeliverTap('machine:machine_a:remote-task-1');
        for (var i = 0; i < 5; i++) {
          await tester.pump(const Duration(milliseconds: 16));
        }

        machinesCompleter.complete(
          _json({
            'self': {'id': 'machine_entry', 'name': '本机', 'local': true},
            'machines': [
              {
                'id': 'machine_a',
                'name': '远端机',
                'origin': 'https://remote.example',
              },
            ],
          }),
        );
        for (var i = 0; i < 30; i++) {
          await tester.pump(const Duration(milliseconds: 16));
        }

        final currentScope = tester.widget<SpacesScope>(
          find.byType(SpacesScope).first,
        );
        expect(currentScope.activeMachine.id, 'machine_a');
        expect(currentScope.inOverview, isFalse);

        await tester.pumpWidget(const SizedBox.shrink());
        for (var i = 0; i < 10; i++) {
          await tester.pump(const Duration(milliseconds: 16));
        }
        transport.close();
      },
    );
  });
}
