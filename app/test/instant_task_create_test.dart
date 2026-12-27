import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:provider/provider.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/providers/chat_provider.dart';
import 'package:multicc_app/providers/session_manager.dart';
import 'package:multicc_app/screens/terminal_screen.dart';
import 'package:multicc_app/services/air_service.dart';
import 'package:multicc_app/services/onboarding_store.dart';
import 'package:multicc_app/services/quota_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/air_tasks_view.dart';
import 'package:multicc_app/widgets/chat_loading_view.dart';

class _StubQuotaService extends QuotaService {
  _StubQuotaService(SettingsService settings) : super(settings: settings);
  @override
  Future<Map<String, dynamic>?> fetchCodexQuota() async => null;
  @override
  Future<Map<String, dynamic>?> fetchIdleBars() async => null;
}

class _TestSessionManager extends SessionManager {
  _TestSessionManager(SettingsService settings) : super(settings: settings);
  final opened = <Session>[];
  bool? lastSkipEntrance;

  @override
  Future<void> loadDashboard() async {}

  @override
  void openSessionWithFocus(
    Session session, {
    String? focusMessageId,
    bool historyArchive = false,
  }) {
    opened.add(session);
    lastSkipEntrance = consumeSkipChatSheetEntrance();
    // Mirror real SessionManager: materialize the provider so tests can inspect
    // the seeded optimistic user bubble, without opening a real socket.
    clearPendingForTest();
    notifyListeners();
  }

  void clearPendingForTest() {
    cancelPendingChatOpen();
  }
}

http.Response _json(Map<String, dynamic> body, [int status = 200]) =>
    http.Response(
      jsonEncode(body),
      status,
      headers: {'content-type': 'application/json; charset=utf-8'},
    );

Future<SettingsService> _settings({
  String host = 'http://127.0.0.1:1',
  bool save = false,
}) async {
  SharedPreferences.setMockInitialValues({
    'multicc_host': host,
    'multicc_token': '',
    OnboardingStore.doneKey: '1',
  });
  final s = await SettingsService.getInstance();
  if (save) await s.save(host: host, token: '');
  return s;
}

Map<String, dynamic> _snapshot() => {
  'ok': true,
  'clis': ['codex'],
  'directories': [
    {'id': 'd1', 'name': '工作目录 A', 'path': '/project/a'},
  ],
  'tasks': const <Object>[],
};

Widget _shellHost({
  required SettingsService settings,
  required SessionManager manager,
  required http.Client client,
}) => ChangeNotifierProvider<SessionManager>.value(
  value: manager,
  child: MaterialApp(
    home: Consumer<SessionManager>(
      builder: (_, mgr, __) => Stack(
        children: [
          AirTasksView(settings: settings, httpClient: client),
          if (mgr.pendingChatOpen case final pending?)
            Positioned.fill(
              child: ChatLoadingView(
                title: pending.title,
                dirName: pending.dirName,
                initialUserText: pending.initialUserText,
                status: pending.statusText,
                error: pending.error,
                capacityExceeded: pending.capacityExceeded,
                onRetry: mgr.retryPendingChatOpen,
                onClose: mgr.cancelPendingChatOpen,
                onOpenCapacityCleanup: pending.onOpenCapacityCleanup,
                onEditDraft: pending.onEditDraft,
              ),
            ),
        ],
      ),
    ),
  ),
);

Future<void> _until(bool Function() ready) async {
  for (var i = 0; i < 200; i++) {
    if (ready()) return;
    await Future<void>.delayed(const Duration(milliseconds: 10));
  }
  fail('condition did not settle');
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => I18n.init('zh'));

  testWidgets(
    'creating a task opens the chat session shell immediately before server responds, streams status, and hands off seamlessly',
    (tester) async {
      final settings = await _settings();
      final manager = _TestSessionManager(settings);
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(390, 844);
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      final createGate = Completer<void>();
      final sendGate = Completer<void>();
      final calls = <String>[];

      final client = MockClient((request) async {
        calls.add('${request.method} ${request.url.path}');
        if (request.method == 'POST' && request.url.path == '/api/air/tasks') {
          await createGate.future;
          return _json({'ok': true, 'taskId': 'tsk_new1'});
        }
        if (request.method == 'POST' &&
            request.url.path == '/api/task-shell-tasks/tsk_new1/messages') {
          await sendGate.future;
          return _json({'ok': true});
        }
        if (request.method == 'GET' &&
            request.url.path == '/api/air/tasks/tsk_new1/open') {
          await sendGate.future;
          return _json({
            'ok': true,
            'session': {
              'id': 'task-new1',
              'kind': 'chat',
              'cli': 'codex',
              'label': '修复新建任务卡顿',
              'dirId': 'd1',
              'taskBoundTaskId': 'tsk_new1',
            },
          });
        }
        if (request.url.path == '/api/providers' ||
            request.url.path == '/api/agent-presets') {
          return _json({
            'ok': true,
            'providers': const <Object>[],
            'presets': const <Object>[],
          });
        }
        return _json(_snapshot());
      });

      await tester.pumpWidget(
        _shellHost(settings: settings, manager: manager, client: client),
      );
      await tester.pumpAndSettle();

      // Open the new-task sheet from the mobile bottom bar and submit.
      await tester.tap(find.byKey(const ValueKey('air-mobile-create')));
      await tester.pumpAndSettle();
      expect(find.byType(BottomSheet), findsOneWidget);

      await tester.enterText(
        find.byKey(const ValueKey('air-quick-input')),
        '修复新建任务卡顿',
      );
      await tester.tap(find.byKey(const ValueKey('air-quick-submit')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 300));

      // Before createTask responds: bottom sheet is already gone and the
      // optimistic chat session shell is visible with the user's message.
      expect(find.byType(BottomSheet), findsNothing);
      expect(find.byKey(const ValueKey('pending-chat-open')), findsOneWidget);
      expect(find.text('工作目录 A / 修复新建任务卡顿'), findsOneWidget);
      expect(find.text('修复新建任务卡顿'), findsOneWidget);
      expect(
        find.byKey(const ValueKey('pending-chat-thinking')),
        findsOneWidget,
      );
      expect(find.text(t('chatCreatingTask')), findsOneWidget);
      expect(find.text(t('chatCreatingPlaceholder')), findsOneWidget);

      // Complete createTask -> advances status to sending first message.
      createGate.complete();
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));
      expect(find.text(t('chatSendingFirstMessage')), findsOneWidget);

      // Complete sendFirstMessage + openTaskSession -> hands off to session.
      sendGate.complete();
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 50));

      expect(manager.opened.map((s) => s.id), ['task-new1']);
      expect(manager.lastSkipEntrance, isTrue);
      expect(find.byKey(const ValueKey('pending-chat-open')), findsNothing);
      expect(
        calls,
        containsAll([
          'POST /api/air/tasks',
          'POST /api/task-shell-tasks/tsk_new1/messages',
          'GET /api/air/tasks/tsk_new1/open',
        ]),
      );

      await tester.pumpWidget(const SizedBox.shrink());
      manager.dispose();
      client.close();
    },
  );

  testWidgets(
    'creation error stays in session shell with user bubble, supports retry and edit-draft recovery',
    (tester) async {
      final settings = await _settings();
      final manager = _TestSessionManager(settings);
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(390, 844);
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      var createCalls = 0;

      final client = MockClient((request) async {
        if (request.method == 'POST' && request.url.path == '/api/air/tasks') {
          createCalls++;
          if (createCalls == 1) {
            return _json({
              'ok': false,
              'code': 'task_shell_task_limit',
              'message': const AirTaskCapacityException().toString(),
            }, 409);
          }
          return _json({'ok': true, 'taskId': 'tsk_retry'});
        }
        if (request.method == 'POST' &&
            request.url.path == '/api/task-shell-tasks/tsk_retry/messages') {
          return _json({'ok': true});
        }
        if (request.method == 'GET' &&
            request.url.path == '/api/air/tasks/tsk_retry/open') {
          return _json({
            'ok': true,
            'session': {
              'id': 'task-retry',
              'kind': 'chat',
              'cli': 'codex',
              'label': '需要重试的任务',
              'dirId': 'd1',
              'taskBoundTaskId': 'tsk_retry',
            },
          });
        }
        if (request.url.path == '/api/providers' ||
            request.url.path == '/api/agent-presets') {
          return _json({
            'ok': true,
            'providers': const <Object>[],
            'presets': const <Object>[],
          });
        }
        return _json(_snapshot());
      });

      await tester.pumpWidget(
        _shellHost(settings: settings, manager: manager, client: client),
      );
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey('air-mobile-create')));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.byKey(const ValueKey('air-quick-input')),
        '需要重试的任务',
      );
      await tester.tap(find.byKey(const ValueKey('air-quick-submit')));
      await tester.pumpAndSettle();

      // Capacity failure renders inline error card inside the session shell
      // with the user bubble preserved and all three recovery actions.
      expect(find.byKey(const ValueKey('pending-chat-error')), findsOneWidget);
      expect(find.text('需要重试的任务'), findsOneWidget);
      expect(find.byKey(const ValueKey('pending-chat-retry')), findsOneWidget);
      expect(
        find.byKey(const ValueKey('pending-chat-edit-draft')),
        findsOneWidget,
      );
      expect(
        find.byKey(const ValueKey('pending-chat-capacity-cleanup')),
        findsOneWidget,
      );

      // Edit draft cancels pending open and reopens the sheet with text intact.
      await tester.tap(find.byKey(const ValueKey('pending-chat-edit-draft')));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey('pending-chat-open')), findsNothing);
      expect(find.byType(BottomSheet), findsOneWidget);
      expect(
        tester
            .widget<TextField>(find.byKey(const ValueKey('air-quick-input')))
            .controller!
            .text,
        '需要重试的任务',
      );

      // Resubmit from the reopened sheet -> second attempt succeeds.
      await tester.tap(find.byKey(const ValueKey('air-quick-submit')));
      await tester.pumpAndSettle();
      expect(manager.opened.map((s) => s.id), ['task-retry']);
      expect(createCalls, 2);

      await tester.pumpWidget(const SizedBox.shrink());
      manager.dispose();
      client.close();
    },
  );

  test(
    'ChatProvider preserves seeded initial user message across empty/system history and deduplicates on commit or conversation history',
    () async {
      final previousHttpOverrides = HttpOverrides.current;
      HttpOverrides.global = null;
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      final sockets = <WebSocket>[];
      server.listen((request) async {
        if (WebSocketTransformer.isUpgradeRequest(request)) {
          final socket = await WebSocketTransformer.upgrade(request);
          sockets.add(socket);
          socket.listen((_) {});
          return;
        }
        await request.drain<void>();
        final Object data = request.uri.path == '/api/task-shells'
            ? {'code': 'unsupported_source'}
            : request.uri.path.endsWith('/ws-ticket')
            ? {'ticket': 'local-fixture', 'path': '/ws/chat'}
            : {'ok': true};
        request.response
          ..statusCode = 200
          ..headers.contentType = ContentType.json
          ..write(jsonEncode(data))
          ..close();
      });
      try {
        final settings = await _settings(
          host: 'http://127.0.0.1:${server.port}',
          save: true,
        );
        final provider = ChatProvider(
          settings: settings,
          sessionName: 'task-seed',
          sessionCwd: '/project/a',
          initialUserText: '帮我优化交互',
          initialUserClientMsgId: 'cmsg-1',
          quotaService: _StubQuotaService(settings),
        );

        // Immediately visible before any network/WS event.
        expect(provider.messages.length, 1);
        expect(provider.messages.first.role, MessageRole.user);
        expect(provider.messages.first.content, '帮我优化交互');
        expect(provider.thinkingIndicatorVisible, isTrue);

        await _until(() => sockets.isNotEmpty);

        // Empty history arrives first: seeded user bubble must NOT vanish.
        sockets.first.add(
          jsonEncode({'type': 'chat_history', 'messages': const <Object>[]}),
        );
        await _until(() => provider.historyApplied);
        expect(provider.messages.length, 1);
        expect(provider.messages.first.content, '帮我优化交互');

        // chat_msg_meta matching clientMsgId adopts the seeded bubble
        // instead of inserting a duplicate.
        sockets.first.add(
          jsonEncode({
            'type': 'chat_msg_meta',
            'id': 'srv-msg-1',
            'role': 'user',
            'clientMsgId': 'cmsg-1',
            'message': {'id': 'srv-msg-1', 'content': '帮我优化交互'},
          }),
        );
        await _until(() => provider.messages.first.id == 'srv-msg-1');
        expect(provider.messages.length, 1);

        // Second provider: conversation history replaces seeded bubble cleanly.
        final provider2 = ChatProvider(
          settings: settings,
          sessionName: 'task-seed-2',
          sessionCwd: '/project/a',
          initialUserText: '第二条测试',
          initialUserClientMsgId: 'cmsg-2',
          quotaService: _StubQuotaService(settings),
        );
        await _until(() => sockets.length >= 2);
        sockets[1].add(
          jsonEncode({
            'type': 'chat_history',
            'messages': [
              {
                'id': 'srv-2',
                'role': 'user',
                'content': '第二条测试',
                'ts': 1700000000000,
              },
            ],
          }),
        );
        await _until(() => provider2.historyApplied);
        expect(provider2.messages.length, 1);
        expect(provider2.messages.first.id, 'srv-2');

        provider.dispose();
        provider2.dispose();
      } finally {
        for (final s in sockets) {
          await s.close();
        }
        await server.close(force: true);
        HttpOverrides.global = previousHttpOverrides;
      }
    },
  );

  testWidgets(
    'TerminalScreen.creating opens immediately, shows inline error on failure, and connects on retry',
    (tester) async {
      final settings = await _settings();
      final firstAttempt = Completer<Session>();
      final secondAttempt = Completer<Session>();
      var calls = 0;

      final placeholder = Session(
        id: 'pending-terminal',
        kind: SessionKind.terminal,
        cli: SessionCli.claude,
        dirId: 'd1',
        cwd: '/project/a',
        label: t('terminalCreating'),
        createdAt: DateTime(2026),
      );

      await tester.pumpWidget(
        MaterialApp(
          home: TerminalScreen.creating(
            settings: settings,
            placeholderSession: placeholder,
            createSession: () =>
                ++calls == 1 ? firstAttempt.future : secondAttempt.future,
          ),
        ),
      );
      await tester.pump();

      // Overlay is shown immediately while createSession is in flight.
      expect(
        find.byKey(const ValueKey('terminal-creating-overlay')),
        findsOneWidget,
      );
      expect(find.text(t('terminalCreating')), findsWidgets);

      // Fail first attempt -> inline error + retry button.
      firstAttempt.completeError(StateError('spawn failed'));
      await tester.pump();
      expect(find.text(t('terminalCreateFailed')), findsOneWidget);
      expect(find.textContaining('spawn failed'), findsOneWidget);
      expect(
        find.byKey(const ValueKey('terminal-create-retry')),
        findsOneWidget,
      );

      // Tap retry -> returns to creating state, then resolves & hides overlay.
      await tester.tap(find.byKey(const ValueKey('terminal-create-retry')));
      await tester.pump();
      expect(calls, 2);
      expect(find.text(t('terminalCreateFailed')), findsNothing);

      secondAttempt.complete(
        Session(
          id: 'term-1',
          kind: SessionKind.terminal,
          cli: SessionCli.claude,
          dirId: 'd1',
          cwd: '/project/a',
          label: 'Shell 1',
          createdAt: DateTime(2026),
        ),
      );
      await tester.pump();
      expect(
        find.byKey(const ValueKey('terminal-creating-overlay')),
        findsNothing,
      );
      expect(find.text('Shell 1'), findsOneWidget);

      await tester.pumpWidget(const SizedBox.shrink());
    },
  );
}
