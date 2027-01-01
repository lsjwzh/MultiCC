import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/providers/chat_provider.dart';
import 'package:multicc_app/services/chat_service.dart';
import 'package:multicc_app/services/quota_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:shared_preferences/shared_preferences.dart';

class _FixtureQuota extends QuotaService {
  _FixtureQuota(SettingsService settings) : super(settings: settings);
  @override
  Future<Map<String, dynamic>?> fetchCodexQuota() async => null;
  @override
  Future<Map<String, dynamic>?> fetchIdleBars() async => null;
}

Future<void> _until(bool Function() ready) async {
  for (var i = 0; i < 200; i++) {
    if (ready()) return;
    await Future<void>.delayed(const Duration(milliseconds: 10));
  }
  fail('chat state did not settle');
}

class _TestHarness {
  final HttpServer server;
  final List<WebSocket> sockets;
  final List<Map<String, dynamic>> wsReceived;
  final List<Map<String, dynamic>> queueActions;
  final ChatProvider provider;
  final HttpOverrides? previousHttpOverrides;

  _TestHarness._({
    required this.server,
    required this.sockets,
    required this.wsReceived,
    required this.queueActions,
    required this.provider,
    required this.previousHttpOverrides,
  });

  static Future<_TestHarness> start() async {
    final previousHttpOverrides = HttpOverrides.current;
    HttpOverrides.global = null;
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    final sockets = <WebSocket>[];
    final wsReceived = <Map<String, dynamic>>[];
    final queueActions = <Map<String, dynamic>>[];

    server.listen((request) async {
      if (WebSocketTransformer.isUpgradeRequest(request)) {
        final socket = await WebSocketTransformer.upgrade(request);
        sockets.add(socket);
        socket.listen((raw) {
          if (raw is String) {
            final decoded = jsonDecode(raw);
            if (decoded is Map) {
              wsReceived.add(Map<String, dynamic>.from(decoded));
            }
          }
        });
        socket.add(
          jsonEncode({
            'type': 'system',
            'subtype': 'init',
            'is_streaming': false,
            'session_id': 'native-session',
            'cli': 'codex',
          }),
        );
        socket.add(
          jsonEncode({
            'type': 'chat_history',
            'messages': const [],
            'hasMore': false,
          }),
        );
        return;
      }

      final bodyText = await utf8.decodeStream(request);
      final Object data;
      if (request.uri.path == '/api/task-shells') {
        data = {'id': 'shell'};
      } else if (request.uri.path.endsWith('/chat')) {
        data = {'activeSessionId': 'sess-edit'};
      } else if (request.uri.path.endsWith('/ws-ticket')) {
        data = {'ticket': 'local-fixture', 'path': '/ws/chat'};
      } else if (request.uri.path.endsWith('/queue/action')) {
        if (bodyText.isNotEmpty) {
          final decoded = jsonDecode(bodyText);
          if (decoded is Map) {
            queueActions.add(Map<String, dynamic>.from(decoded));
          }
        }
        data = {'ok': true};
      } else {
        data = <String, dynamic>{};
      }
      request.response.headers.contentType = ContentType.json;
      request.response.write(jsonEncode(data));
      await request.response.close();
    });

    SharedPreferences.setMockInitialValues({});
    final settings = await SettingsService.getInstance();
    await settings.save(host: 'http://127.0.0.1:${server.port}', token: '');
    final provider = ChatProvider(
      settings: settings,
      sessionName: 'sess-edit',
      sessionCwd: '/fixture',
      initialCli: SessionCli.codex,
      quotaService: _FixtureQuota(settings),
    );
    await _until(
      () =>
          provider.connectionState == ChatConnectionState.connected &&
          provider.historyApplied,
    );
    return _TestHarness._(
      server: server,
      sockets: sockets,
      wsReceived: wsReceived,
      queueActions: queueActions,
      provider: provider,
      previousHttpOverrides: previousHttpOverrides,
    );
  }

  void sendEvent(Map<String, dynamic> event) {
    sockets.last.add(jsonEncode(event));
  }

  Future<void> dispose() async {
    provider.dispose();
    for (final socket in sockets) {
      await socket.close();
    }
    await server.close(force: true);
    HttpOverrides.global = previousHttpOverrides;
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'App edit_queued followed by snapshot, claimed, and chat_msg_meta renders edited text',
    () async {
      final h = await _TestHarness.start();
      try {
        final cid = h.provider.sendMessage('original');
        expect(cid, isNotNull);

        h.sendEvent({
          'type': 'session_queue',
          'event': 'queued',
          'queued': true,
          'state': 'queued',
          'entryId': 'e1',
          'clientMsgId': cid,
          'message': 'original',
          'items': [
            {
              'entryId': 'e1',
              'clientMsgId': cid,
              'text': 'original',
              'state': 'pending',
              'position': 1,
            },
          ],
        });
        await _until(() => h.provider.sessionQueue.items.length == 1);
        expect(
          h.provider.messages.where((m) => m.role == MessageRole.user),
          isEmpty,
        );

        final ok = await h.provider.queueAction(
          'edit_queued',
          entryId: 'e1',
          text: 'edited',
        );
        expect(ok, isTrue);
        expect(h.queueActions.single['action'], 'edit_queued');
        expect(h.queueActions.single['text'], 'edited');

        h.sendEvent({
          'type': 'session_queue',
          'event': 'snapshot',
          'state': 'queued',
          'items': [
            {
              'entryId': 'e1',
              'clientMsgId': cid,
              'text': 'edited',
              'state': 'pending',
              'position': 1,
            },
          ],
        });
        await _until(() => h.provider.sessionQueue.items.single.text == 'edited');

        h.sendEvent({
          'type': 'session_queue',
          'event': 'claimed',
          'state': 'running',
          'entryId': 'e1',
          'clientMsgId': cid,
          'message': 'edited',
          'items': const [],
          'active': {
            'entryId': 'e1',
            'clientMsgId': cid,
            'text': 'edited',
          },
        });
        await _until(
          () => h.provider.messages
              .where((m) => m.role == MessageRole.user)
              .isNotEmpty,
        );

        h.sendEvent({
          'type': 'chat_msg_meta',
          'id': 'm-1',
          'role': 'user',
          'clientMsgId': cid,
          'message': {
            'id': 'm-1',
            'role': 'user',
            'content': 'edited',
            'clientMsgId': cid,
          },
        });
        await _until(() => h.provider.messages.any((m) => m.id == 'sess-edit:m-1'));

        final users = h.provider.messages
            .where((m) => m.role == MessageRole.user)
            .toList();
        expect(users.length, 1);
        expect(users.single.id, 'sess-edit:m-1');
        expect(users.single.content, 'edited');
      } finally {
        await h.dispose();
      }
    },
  );

  test(
    'Cross-device edit from Web (snapshot then claimed) renders edited text',
    () async {
      final h = await _TestHarness.start();
      try {
        final cid = h.provider.sendMessage('original');
        expect(cid, isNotNull);

        h.sendEvent({
          'type': 'session_queue',
          'event': 'queued',
          'queued': true,
          'state': 'queued',
          'entryId': 'e1',
          'clientMsgId': cid,
          'message': 'original',
          'items': [
            {
              'entryId': 'e1',
              'clientMsgId': cid,
              'text': 'original',
              'state': 'pending',
              'position': 1,
            },
          ],
        });
        await _until(() => h.provider.sessionQueue.items.length == 1);

        h.sendEvent({
          'type': 'session_queue',
          'event': 'snapshot',
          'state': 'queued',
          'items': [
            {
              'entryId': 'e1',
              'clientMsgId': cid,
              'text': 'edited from web',
              'state': 'pending',
              'position': 1,
            },
          ],
        });
        await _until(
          () => h.provider.sessionQueue.items.single.text == 'edited from web',
        );

        h.sendEvent({
          'type': 'session_queue',
          'event': 'claimed',
          'state': 'running',
          'entryId': 'e1',
          'clientMsgId': cid,
          'message': 'edited from web',
          'items': const [],
        });
        await _until(
          () => h.provider.messages
              .where((m) => m.role == MessageRole.user)
              .isNotEmpty,
        );

        final users = h.provider.messages
            .where((m) => m.role == MessageRole.user)
            .toList();
        expect(users.length, 1);
        expect(users.single.content, 'edited from web');
      } finally {
        await h.dispose();
      }
    },
  );

  test(
    'Cross-device edit jumping straight to claimed with authoritative message renders edited text',
    () async {
      final h = await _TestHarness.start();
      try {
        final cid = h.provider.sendMessage('original');
        expect(cid, isNotNull);

        h.sendEvent({
          'type': 'session_queue',
          'event': 'queued',
          'queued': true,
          'state': 'queued',
          'entryId': 'e2',
          'clientMsgId': cid,
          'message': 'original',
          'items': [
            {
              'entryId': 'e2',
              'clientMsgId': cid,
              'text': 'original',
              'state': 'pending',
              'position': 1,
            },
          ],
        });
        await _until(() => h.provider.sessionQueue.items.length == 1);

        h.sendEvent({
          'type': 'session_queue',
          'event': 'claimed',
          'state': 'running',
          'entryId': 'e2',
          'clientMsgId': cid,
          'message': 'edited directly',
          'items': const [],
        });
        await _until(
          () => h.provider.messages
              .where((m) => m.role == MessageRole.user)
              .isNotEmpty,
        );

        final users = h.provider.messages
            .where((m) => m.role == MessageRole.user)
            .toList();
        expect(users.length, 1);
        expect(users.single.content, 'edited directly');
      } finally {
        await h.dispose();
      }
    },
  );

  test(
    'chat_msg_meta reconciles content on an already-inserted user bubble without duplicating it',
    () async {
      final h = await _TestHarness.start();
      try {
        final cid = h.provider.sendMessage('original');
        expect(cid, isNotNull);

        // Simulate stale bubble committed earlier (e.g., queued:false / fallback).
        h.sendEvent({
          'type': 'session_queue',
          'event': 'queued',
          'queued': false,
          'state': 'running',
          'entryId': 'e3',
          'clientMsgId': cid,
          'message': 'original',
          'items': const [],
        });
        await _until(
          () => h.provider.messages
              .where((m) => m.role == MessageRole.user)
              .isNotEmpty,
        );
        expect(
          h.provider.messages
              .where((m) => m.role == MessageRole.user)
              .single
              .content,
          'original',
        );

        h.sendEvent({
          'type': 'chat_msg_meta',
          'id': 'm-3',
          'role': 'user',
          'clientMsgId': cid,
          'message': {
            'id': 'm-3',
            'role': 'user',
            'content': 'edited',
            'clientMsgId': cid,
          },
        });
        await _until(() => h.provider.messages.any((m) => m.id == 'sess-edit:m-3'));

        final users = h.provider.messages
            .where((m) => m.role == MessageRole.user)
            .toList();
        expect(users.length, 1);
        expect(users.single.id, 'sess-edit:m-3');
        expect(users.single.content, 'edited');
      } finally {
        await h.dispose();
      }
    },
  );
}
