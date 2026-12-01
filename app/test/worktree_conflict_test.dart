import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/screens/chat_width_dialog.dart';
import 'package:multicc_app/services/session_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/services/worktree_sync.dart';
import 'package:multicc_app/widgets/worktree_status.dart';

/// 工作树冲突横幅 / 落后提示条 / 回收提示条 / 统一「对齐最新」两步同步 / 聊天宽度弹窗测试。

Future<SettingsService> _settings() async {
  SharedPreferences.setMockInitialValues({
    'multicc_host': 'http://127.0.0.1:1',
    'multicc_token': '',
  });
  return SettingsService.getInstance();
}

Widget _host(Widget child) => MaterialApp(
      home: Scaffold(body: child),
    );

/// 弹窗要一个真实 context，且保存后会 SnackBar —— 所以挂一棵有 Scaffold 的树。
Widget _launcher(SettingsService settings) => MaterialApp(
      home: Scaffold(
        body: Builder(
          builder: (context) => Center(
            child: TextButton(
              onPressed: () => showChatWidthDialog(context, settings),
              child: const Text('open'),
            ),
          ),
        ),
      ),
    );

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUpAll(() => I18n.init('zh'));

  group('WorktreeConflictBanner', () {
    testWidgets('报冲突文件数，三个动作 + 对齐最新各自回调', (tester) async {
      final files = ['app/lib/screens/chat_screen.dart', 'src/git/service.js'];
      var helped = 0;
      var continued = 0;
      var aborted = 0;
      var forced = 0;

      await tester.pumpWidget(
        _host(
          WorktreeConflictBanner(
            files: files,
            onHelp: () => helped++,
            onContinue: () => continued++,
            onAbort: () => aborted++,
            onForceSync: () => forced++,
          ),
        ),
      );

      expect(find.byKey(const Key('worktree-conflict-bar')), findsOneWidget);
      // 横幅只报个数（文件多了放不下），完整清单在 tooltip 里。
      expect(find.text('⚠️ 同步冲突：2 个文件待解决'), findsOneWidget);
      expect(find.byTooltip(files.join('\n')), findsOneWidget);

      await tester.tap(find.text('如何解决'));
      expect(helped, 1);
      await tester.tap(find.text('继续'));
      expect(continued, 1);
      await tester.tap(find.text('放弃'));
      expect(aborted, 1);
      await tester.tap(find.text('对齐最新'));
      expect(forced, 1);
    });

    testWidgets('文件数为 1 时单复数正确', (tester) async {
      await tester.pumpWidget(
        _host(
          WorktreeConflictBanner(
            files: const ['src/server.js'],
            onHelp: () {},
            onContinue: () {},
            onAbort: () {},
            onForceSync: () {},
          ),
        ),
      );
      expect(find.text('⚠️ 同步冲突：1 个文件待解决'), findsOneWidget);
    });
  });

  group('WorktreeBehindBanner', () {
    testWidgets('只渲染唯一一颗主按钮「对齐最新」，无重复「同步/立即同步」按钮', (
      tester,
    ) async {
      var synced = 0;
      await tester.pumpWidget(
        _host(
          WorktreeBehindBanner(
            behind: 3,
            baseBranch: 'main',
            onForceSync: () => synced++,
          ),
        ),
      );

      expect(find.text('当前 worktree 落后 main 3 个提交'), findsOneWidget);
      expect(find.byType(TextButton), findsOneWidget);
      expect(find.byKey(const Key('worktree-force-sync-btn')), findsOneWidget);
      expect(find.text('对齐最新'), findsOneWidget);
      expect(find.text(t('syncNow')), findsNothing);
      expect(find.text('立即同步'), findsNothing);

      final btn = tester.widget<TextButton>(
        find.byKey(const Key('worktree-force-sync-btn')),
      );
      expect(
        btn.style?.backgroundColor?.resolve(const <WidgetState>{}),
        const Color(0xFFa85a25),
      );

      await tester.tap(find.byKey(const Key('worktree-force-sync-btn')));
      expect(synced, 1);
    });

    testWidgets('对齐中禁用按钮并显示「正在对齐…」', (tester) async {
      var synced = 0;
      await tester.pumpWidget(
        _host(
          WorktreeBehindBanner(
            behind: 2,
            baseBranch: 'main',
            onForceSync: () => synced++,
            forceSyncing: true,
          ),
        ),
      );

      expect(find.byType(TextButton), findsOneWidget);
      expect(find.text('正在对齐…'), findsOneWidget);
      expect(find.text('对齐最新'), findsNothing);
      expect(
        tester
            .widget<TextButton>(find.byKey(const Key('worktree-force-sync-btn')))
            .onPressed,
        isNull,
      );
      await tester.tap(
        find.byKey(const Key('worktree-force-sync-btn')),
        warnIfMissed: false,
      );
      expect(synced, 0);
    });
  });

  group('WorktreeReclaimedBanner', () {
    testWidgets('说清工作区已回收，只留「对齐最新」', (tester) async {
      var forced = 0;
      await tester.pumpWidget(
        _host(
          WorktreeReclaimedBanner(
            branch: 'multicc/task-a',
            onForceSync: () => forced++,
          ),
        ),
      );

      expect(find.byKey(const Key('worktree-reclaimed-bar')), findsOneWidget);
      expect(find.text('💤 工作区已休眠回收，发一条消息即可恢复'), findsOneWidget);
      // 分支名进 tooltip：横幅上留的是状态，细节不占一行。
      expect(
        find.byTooltip('💤 工作区已休眠回收，发一条消息即可恢复（multicc/task-a）'),
        findsOneWidget,
      );
      expect(find.byType(TextButton), findsOneWidget);
      expect(find.byKey(const Key('worktree-sync-btn')), findsNothing);
      expect(find.text('对齐最新'), findsOneWidget);
      await tester.tap(find.byKey(const Key('worktree-reclaimed-force-sync-btn')));
      expect(forced, 1);
    });

    testWidgets('在途时「对齐最新」禁用并显示「正在对齐…」', (tester) async {
      await tester.pumpWidget(
        _host(WorktreeReclaimedBanner(onForceSync: () {}, forceSyncing: true)),
      );
      expect(find.text('正在对齐…'), findsOneWidget);
      expect(
        tester
            .widget<TextButton>(
              find.byKey(const Key('worktree-reclaimed-force-sync-btn')),
            )
            .onPressed,
        isNull,
      );
    });
  });

  group('WorktreeForceSyncButton', () {
    testWidgets('在途时按钮禁用并改文案', (tester) async {
      var pressed = 0;
      await tester.pumpWidget(
        _host(
          WorktreeForceSyncButton(
            busy: false,
            onPressed: () => pressed++,
            color: const Color(0xFF1267b5),
          ),
        ),
      );
      expect(find.text('对齐最新'), findsOneWidget);
      expect(
        find.byTooltip('先快速同步基分支；遇冲突自动让 AI 执行 rebase 解冲突'),
        findsOneWidget,
      );
      await tester.tap(find.text('对齐最新'));
      expect(pressed, 1);

      await tester.pumpWidget(
        _host(
          WorktreeForceSyncButton(
            busy: true,
            onPressed: () => pressed++,
            color: const Color(0xFF1267b5),
          ),
        ),
      );
      expect(find.text('正在对齐…'), findsOneWidget);
      expect(find.text('对齐最新'), findsNothing);
      // busy 时 onPressed 为 null：连点不会变成两条同步指令。
      final button = tester.widget<TextButton>(find.byType(TextButton));
      expect(button.onPressed, isNull);
      await tester.tap(find.text('正在对齐…'), warnIfMissed: false);
      expect(pressed, 1);

      // 内置的 buttonKey 由调用方给：这里没传就不该有 id（多个容器可能同时在）。
      expect(find.byKey(const Key('worktree-force-sync-btn')), findsNothing);
    });
  });

  group('WorktreeSyncCoordinator（两步对齐最新）', () {
    testWidgets('落后横幅点「对齐最新」：快速同步 200 直接完成，不发 AI 消息', (
      tester,
    ) async {
      final coord = WorktreeSyncCoordinator(idGenerator: () => 'cid-1');
      var fastCalls = 0;
      var refreshes = 0;
      final sent = <(String, String?)>[];
      final notices = <String>[];

      await tester.pumpWidget(
        _host(
          StatefulBuilder(
            builder: (context, setState) => WorktreeBehindBanner(
              behind: 3,
              baseBranch: 'main',
              forceSyncing: coord.busy,
              onForceSync: () => unawaited(
                coord.sync(
                  sessionId: 'sess-1',
                  currentSessionId: () => 'sess-1',
                  reclaimed: false,
                  inConflict: false,
                  isConnected: () => true,
                  fastSync: (id) async {
                    fastCalls++;
                    return {
                      'ok': true,
                      'statusCode': 200,
                      'merged': true,
                      'baseBranch': 'main',
                      'commits': 3,
                    };
                  },
                  refreshMergeStatus: (id) async {
                    refreshes++;
                  },
                  sendAiMessage: (text, {clientMsgId}) {
                    sent.add((text, clientMsgId));
                    return clientMsgId;
                  },
                  showNotice: notices.add,
                  onBusyChanged: () => setState(() {}),
                ),
              ),
            ),
          ),
        ),
      );

      await tester.tap(find.byKey(const Key('worktree-force-sync-btn')));
      await tester.pumpAndSettle();

      expect(fastCalls, 1);
      expect(refreshes, 1);
      expect(sent, isEmpty);
      expect(notices, [
        t('syncSuccess', {'base': 'main', 'n': '3'}),
      ]);
      expect(coord.busy, isFalse);
    });

    testWidgets('落后横幅点「对齐最新」：快速同步返回 409 自动刷新状态并回落发 AI rebase', (
      tester,
    ) async {
      final coord = WorktreeSyncCoordinator(idGenerator: () => 'cid-409');
      final events = <String>[];
      final sent = <(String, String?)>[];
      final notices = <String>[];

      await tester.pumpWidget(
        _host(
          StatefulBuilder(
            builder: (context, setState) => WorktreeBehindBanner(
              behind: 2,
              baseBranch: 'main',
              forceSyncing: coord.busy,
              onForceSync: () => unawaited(
                coord.sync(
                  sessionId: 'sess-409',
                  currentSessionId: () => 'sess-409',
                  reclaimed: false,
                  inConflict: false,
                  isConnected: () => true,
                  fastSync: (id) async {
                    events.add('fastSync');
                    return {
                      'ok': false,
                      'statusCode': 409,
                      'conflicts': ['app/lib/screens/chat_screen.dart'],
                      'error': 'conflict',
                    };
                  },
                  refreshMergeStatus: (id) async {
                    events.add('refresh');
                  },
                  sendAiMessage: (text, {clientMsgId}) {
                    events.add('sendAi');
                    sent.add((text, clientMsgId));
                    return clientMsgId;
                  },
                  showNotice: notices.add,
                  onBusyChanged: () => setState(() {}),
                ),
              ),
            ),
          ),
        ),
      );

      await tester.tap(find.byKey(const Key('worktree-force-sync-btn')));
      await tester.pumpAndSettle();

      expect(events, ['fastSync', 'refresh', 'sendAi']);
      expect(sent, [(worktreeSyncPrompt, 'cid-409')]);
      expect(notices, [t('worktreeForceSyncSent')]);
      expect(coord.pendingClientMsgId, isNull);
      expect(coord.busy, isFalse);
    });

    test('快速同步非 409 错误（500 / 网络异常）只报错误，不发 AI 消息', () async {
      final coord = WorktreeSyncCoordinator(idGenerator: () => 'cid-err');
      final sent = <String>[];
      final notices = <String>[];
      var refreshes = 0;

      await coord.sync(
        sessionId: 'sess-500',
        currentSessionId: () => 'sess-500',
        reclaimed: false,
        inConflict: false,
        isConnected: () => true,
        fastSync: (_) async => {
          'ok': false,
          'statusCode': 500,
          'error': 'internal error',
        },
        refreshMergeStatus: (_) async => refreshes++,
        sendAiMessage: (text, {clientMsgId}) {
          sent.add(text);
          return clientMsgId;
        },
        showNotice: notices.add,
      );

      await coord.sync(
        sessionId: 'sess-net',
        currentSessionId: () => 'sess-net',
        reclaimed: false,
        inConflict: false,
        isConnected: () => true,
        fastSync: (_) async => throw Exception('socket closed'),
        refreshMergeStatus: (_) async => refreshes++,
        sendAiMessage: (text, {clientMsgId}) {
          sent.add(text);
          return clientMsgId;
        },
        showNotice: notices.add,
      );

      expect(sent, isEmpty);
      expect(refreshes, 0);
      expect(notices, [
        t('syncFailed', {'error': 'internal error'}),
        t('syncRequestFailed', {'error': 'Exception: socket closed'}),
      ]);
    });

    test('回收态 / 冲突态跳过快速同步，直接发送 AI rebase 指令', () async {
      var seq = 0;
      final coord = WorktreeSyncCoordinator(idGenerator: () => 'cid-${++seq}');
      var fastCalls = 0;
      final sent = <(String, String?)>[];
      final notices = <String>[];

      // 1) reclaimed
      await coord.sync(
        sessionId: 'sess-reclaimed',
        currentSessionId: () => 'sess-reclaimed',
        reclaimed: true,
        inConflict: false,
        isConnected: () => true,
        fastSync: (_) async {
          fastCalls++;
          return {'ok': true, 'statusCode': 200};
        },
        refreshMergeStatus: (_) async {},
        sendAiMessage: (text, {clientMsgId}) {
          sent.add((text, clientMsgId));
          return clientMsgId;
        },
        showNotice: notices.add,
      );

      // 2) inConflict
      await coord.sync(
        sessionId: 'sess-conflict',
        currentSessionId: () => 'sess-conflict',
        reclaimed: false,
        inConflict: true,
        isConnected: () => true,
        fastSync: (_) async {
          fastCalls++;
          return {'ok': true, 'statusCode': 200};
        },
        refreshMergeStatus: (_) async {},
        sendAiMessage: (text, {clientMsgId}) {
          sent.add((text, clientMsgId));
          return clientMsgId;
        },
        showNotice: notices.add,
      );

      expect(fastCalls, 0);
      expect(sent, [
        (worktreeSyncPrompt, 'cid-1'),
        (worktreeSyncPrompt, 'cid-2'),
      ]);
      expect(notices, [
        t('worktreeForceSyncSent'),
        t('worktreeForceSyncSent'),
      ]);
    });

    test('AI 发送未送达后重试：跳过快速同步并复用同一幂等 clientMsgId', () async {
      var seq = 0;
      final coord = WorktreeSyncCoordinator(idGenerator: () => 'cid-${++seq}');
      var fastCalls = 0;
      final sentIds = <String?>[];
      final notices = <String>[];
      var deliver = false;

      Future<void> trigger() => coord.sync(
            sessionId: 'sess-retry',
            currentSessionId: () => 'sess-retry',
            reclaimed: false,
            inConflict: false,
            isConnected: () => true,
            fastSync: (_) async {
              fastCalls++;
              return {'ok': false, 'statusCode': 409, 'blocked': true};
            },
            refreshMergeStatus: (_) async {},
            sendAiMessage: (text, {clientMsgId}) {
              sentIds.add(clientMsgId);
              return deliver ? clientMsgId : null;
            },
            showNotice: notices.add,
          );

      // 第一次：快速同步 409 → AI 发送离线失败，保留 cid-1
      await trigger();
      expect(fastCalls, 1);
      expect(coord.pendingClientMsgId, 'cid-1');

      // 第二次重试：跳过快速同步，直接复用 cid-1 并送达
      deliver = true;
      await trigger();
      expect(fastCalls, 1);
      expect(sentIds, ['cid-1', 'cid-1']);
      expect(coord.pendingClientMsgId, isNull);
      expect(notices.last, t('worktreeForceSyncSent'));
    });

    test('两步在途期间挡住并发连点', () async {
      final coord = WorktreeSyncCoordinator(idGenerator: () => 'cid-guard');
      final gate = Completer<Map<String, dynamic>>();
      var fastCalls = 0;
      final sent = <String?>[];

      final first = coord.sync(
        sessionId: 'sess-busy',
        currentSessionId: () => 'sess-busy',
        reclaimed: false,
        inConflict: false,
        isConnected: () => true,
        fastSync: (_) {
          fastCalls++;
          return gate.future;
        },
        refreshMergeStatus: (_) async {},
        sendAiMessage: (_, {clientMsgId}) {
          sent.add(clientMsgId);
          return clientMsgId;
        },
        showNotice: (_) {},
      );

      expect(coord.busy, isTrue);

      // 并发第二次点击直接被拦下
      await coord.sync(
        sessionId: 'sess-busy',
        currentSessionId: () => 'sess-busy',
        reclaimed: false,
        inConflict: false,
        isConnected: () => true,
        fastSync: (_) async {
          fastCalls++;
          return {'ok': true, 'statusCode': 200};
        },
        refreshMergeStatus: (_) async {},
        sendAiMessage: (_, {clientMsgId}) {
          sent.add(clientMsgId);
          return clientMsgId;
        },
        showNotice: (_) {},
      );

      gate.complete({'ok': false, 'statusCode': 409});
      await first;

      expect(fastCalls, 1);
      expect(sent, ['cid-guard']);
      expect(coord.busy, isFalse);
    });
  });

  group('SessionService.syncSession statusCode 透传', () {
    test('把 200 / 409 / 502 状态码写进返回 map 供两步同步分支判断', () async {
      final settings = await _settings();

      final okSvc = SessionService(
        settings: settings,
        httpClient: MockClient(
          (_) async => http.Response(
            jsonEncode({'ok': true, 'merged': true, 'commits': 1}),
            200,
          ),
        ),
      );
      final okRes = await okSvc.syncSession('s1');
      expect(okRes['statusCode'], 200);
      expect(okRes['ok'], isTrue);

      final conflictSvc = SessionService(
        settings: settings,
        httpClient: MockClient(
          (_) async => http.Response(
            jsonEncode({'ok': false, 'blocked': true, 'error': 'busy'}),
            409,
          ),
        ),
      );
      final conflictRes = await conflictSvc.syncSession('s1');
      expect(conflictRes['statusCode'], 409);
      expect(conflictRes['ok'], isFalse);
      expect(conflictRes['blocked'], isTrue);

      final badGatewaySvc = SessionService(
        settings: settings,
        httpClient: MockClient(
          (_) async => http.Response('<html>502</html>', 502),
        ),
      );
      final badGatewayRes = await badGatewaySvc.syncSession('s1');
      expect(badGatewayRes['statusCode'], 502);
      expect(badGatewayRes['ok'], isFalse);
      expect(badGatewayRes['error'], '502');
    });
  });

  group('showChatWidthDialog', () {
    testWidgets('默认 980 且开着限制', (tester) async {
      final settings = await _settings();
      addTearDown(() => settings.chatWidth.value = ChatWidthSetting.defaults);

      await tester.pumpWidget(_launcher(settings));
      await tester.tap(find.text('open'));
      await tester.pumpAndSettle();

      expect(find.text('980 px'), findsOneWidget);
      expect(
        tester.widget<Checkbox>(find.byKey(const Key('chat-width-limit'))).value,
        isTrue,
      );

      await tester.tap(find.byKey(const Key('chat-width-cancel')));
      await tester.pumpAndSettle();
    });

    testWidgets('拖滑杆实时改宽度（未保存也先预览）', (tester) async {
      final settings = await _settings();
      addTearDown(() => settings.chatWidth.value = ChatWidthSetting.defaults);

      await tester.pumpWidget(_launcher(settings));
      await tester.tap(find.text('open'));
      await tester.pumpAndSettle();

      // 直接驱动 onChanged：drag 的落点取决于滑杆像素宽度，算不出整数步。
      final slider = tester.widget<Slider>(
        find.byKey(const Key('chat-width-slider')),
      );
      slider.onChanged!(1200);
      await tester.pump();

      // 吸到 40 的整数倍，且立刻写进 notifier（聊天区即时重排）。
      expect(settings.chatWidth.value.max, 1200);
      expect(settings.chatWidth.value.limited, isTrue);
      expect(find.text('1200 px'), findsOneWidget);

      // 取消要回滚，别把预览留在那儿。
      await tester.tap(find.byKey(const Key('chat-width-cancel')));
      await tester.pumpAndSettle();
      expect(settings.chatWidth.value, ChatWidthSetting.defaults);
    });

    testWidgets('关掉限制时滑杆变灰，保存后落盘', (tester) async {
      final settings = await _settings();
      addTearDown(() => settings.chatWidth.value = ChatWidthSetting.defaults);

      await tester.pumpWidget(_launcher(settings));
      await tester.tap(find.text('open'));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('chat-width-limit')));
      await tester.pumpAndSettle();

      expect(settings.chatWidth.value.limited, isFalse);
      // 铺满模式下那个数字不生效，让滑杆可拖等于骗人。
      expect(
        tester.widget<Slider>(find.byKey(const Key('chat-width-slider'))).onChanged,
        isNull,
      );

      await tester.tap(find.byKey(const Key('chat-width-save')));
      await tester.pumpAndSettle();

      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getBool('multicc_chat_width_limited'), isFalse);
      expect(find.text('✓ 已保存：聊天区铺满可用空间'), findsOneWidget);
      expect(settings.chatWidth.value.limited, isFalse);
    });

    testWidgets('恢复默认只拨草稿，保存后才落盘', (tester) async {
      final settings = await _settings();
      addTearDown(() => settings.chatWidth.value = ChatWidthSetting.defaults);

      await tester.pumpWidget(_launcher(settings));
      await tester.tap(find.text('open'));
      await tester.pumpAndSettle();

      final slider = tester.widget<Slider>(
        find.byKey(const Key('chat-width-slider')),
      );
      slider.onChanged!(1600);
      await tester.pump();
      expect(find.text('1600 px'), findsOneWidget);

      await tester.tap(find.byKey(const Key('chat-width-reset')));
      await tester.pumpAndSettle();
      expect(find.text('980 px'), findsOneWidget);

      // 还没保存：此时取消应该回到打开前的 980（也就是默认值）。
      await tester.tap(find.byKey(const Key('chat-width-save')));
      await tester.pumpAndSettle();
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getInt('multicc_chat_width_max'), 980);
    });
  });
}
