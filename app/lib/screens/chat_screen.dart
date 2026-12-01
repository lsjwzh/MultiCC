import '../widgets/context_source_details.dart';
import '../services/chat_shell_view.dart';
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:provider/provider.dart';

import '../i18n.dart';
import '../models/dispatch_queue.dart';
import '../models/message.dart';
import '../models/usage_readout.dart';
import '../providers/chat_provider.dart';
import '../providers/session_manager.dart';
import '../services/auto_commit.dart';
import '../services/air_service.dart';
import '../services/chat_debug_log.dart';
import '../services/chat_service.dart';
import '../services/manage_service.dart';
import '../services/message_quote.dart';
import '../services/remote_screen_service.dart';
import '../services/scheduled_send_service.dart';
import '../services/session_service.dart';
import '../services/settings_service.dart';
import '../utils/session_status_helpers.dart';
import '../widgets/ai_config_sheet.dart';
import '../widgets/air/air_task_actions.dart';
import '../widgets/aux_classify_bar.dart';
import '../widgets/task_separation_prompt.dart';
import '../widgets/task_directory_hint_prompt.dart';
import '../widgets/background_tasks_dock.dart';
import '../widgets/floating_dock.dart';
import '../widgets/chat_composer_fold.dart';
import '../widgets/chat_handoff.dart';
import '../widgets/external_access_hint.dart';
import '../widgets/chat_header.dart';
import '../widgets/chat_loading_view.dart';
import '../widgets/chat_notice_scroller.dart';
import '../widgets/chat_runtime_panels.dart';
import '../widgets/chat_side_panels.dart';
import '../widgets/conflict_diff_dialog.dart';
import '../widgets/dispatch_floating_dock.dart';
import '../widgets/scheduled_send_dock.dart';
import '../widgets/scheduled_send_store.dart';
import '../widgets/session_diff_dialog.dart';
import '../widgets/input_bar.dart';
import '../widgets/message_bubble.dart';
import '../widgets/merge_hint_dock.dart';
import '../widgets/thinking_indicator.dart';
import '../widgets/tour_overlay.dart';
import '../widgets/unattended_sheet.dart';
import '../widgets/worktree_status.dart';
import '../widgets/chat_session_gone_banner.dart';
import 'chat_width_dialog.dart';
import 'memo_screen.dart';
import 'memory_screen.dart';
import 'remote_screen_screen.dart';
import 'terminal_screen.dart';

const double _chatDesktopBreakpoint = 760;
const double _chatMobileSidePadding = 12;
const double _chatDesktopSidePadding = 16;

/// 强制同步发出去的那段话。逐字照抄 Web 的 `syncPrompt()`
/// （public/chat-worktree-sync.js）—— 两端发的是同一条指令，措辞不能各写一份，
/// 否则同一个按钮在两个客户端会让会话做不同的事。
const String _worktreeSyncPrompt =
    '请同步本会话的工作区到所属工作目录的最新本地基分支，并解决同步冲突。\n'
    '只在当前会话自己的 worktree 操作，不修改主工作区。执行时重新确认工作区、基分支、Git 状态及是否已有 merge/rebase；有未完成同步则先检查并解决。\n'
    '保留所有未提交、未跟踪文件和独有提交，必要时先建立可恢复的备份或提交；不要使用 reset --hard、clean、强制覆盖或丢弃无法证明已合入的改动。\n'
    '确认没有其他 Git 操作或写入者并发后，用合适的 fast-forward、rebase 或 merge 同步，结合双方意图解决冲突，不盲选 ours/theirs。无法判断归属或冲突含义时保留现场并说明阻碍。\n'
    '完成后运行与改动相关的检查，核验 git status --short 和 HEAD...基分支 的 ahead/behind，确认 behind 为 0；如仍有 ahead 或保留的改动请说明。报告同步结果后继续原任务。';

/// 聊天区实际占多宽。宽屏上默认收在 [ChatWidthSetting.defaults] 的 980，但用户
/// 可以在「聊天宽度」里把这条限制关掉（铺满）或改大改小 —— 对齐 Web 的
/// `chat-layout.js`，那边是 `--chat-content-max-width` 这一个变量。
///
/// 手机宽度（< 760）永远铺满：那里本来就没有余量可让。
double _chatLaneWidth(double viewportWidth) {
  if (viewportWidth < _chatDesktopBreakpoint) return viewportWidth;
  final setting =
      SettingsService.current?.chatWidth.value ?? ChatWidthSetting.defaults;
  if (!setting.limited) return viewportWidth;
  final max = setting.max.toDouble();
  return viewportWidth > max ? max : viewportWidth;
}

/// Reusable chat view — expects a ChatProvider in the widget tree
/// (provided by MainShell via ChangeNotifierProvider.value).
class ChatView extends StatefulWidget {
  final SettingsService settings;
  final VoidCallback? onCollapse;

  /// 手机端浮层的标题区域往下拖 = 收起对话（与 `onCollapse` 同一条出口）。
  /// Web 的 `#chat-layer` 上这一条是「拖标题区收起」，App 在标题行接住再转发给
  /// 浮层。为空（独立页/测试宿主）时标题区不挂拖拽手势。
  final ValueChanged<double>? onSheetDragUpdate;
  final ValueChanged<double>? onSheetDragEnd;

  /// Optional deep-link target: when non-null, the chat scrolls to + highlights
  /// this message once history loads (task-board "jump to message" flow). Null
  /// = normal open with zero behaviour change - the focus code paths are all
  /// guarded on this being non-null.
  final String? focusMessageId;
  const ChatView({
    super.key,
    required this.settings,
    this.onCollapse,
    this.onSheetDragUpdate,
    this.onSheetDragEnd,
    this.focusMessageId,
  });

  @override
  State<ChatView> createState() => _ChatViewState();
}

class _ChatViewState extends State<ChatView> {
  final _scrollCtrl = ChatComposerScrollController();

  Future<void> _deleteBoundTask(ChatProvider provider) async {
    final taskId = provider.taskBoundTaskId;
    if (taskId == null || taskId.isEmpty) return;
    final manager = context.read<SessionManager>();
    final service = AirService(settings: widget.settings);
    late final bool deleted;
    try {
      deleted = await deleteAirTaskWithConfirmation(
        context: context,
        service: service,
        taskId: taskId,
        title: provider.displayName,
        keyPrefix: 'chat-task',
      );
    } finally {
      service.close();
    }
    if (!deleted || !mounted) return;
    widget.onCollapse?.call();
    await Future<void>.delayed(const Duration(milliseconds: 320));
    manager.closeSession(provider.sessionName);
    await manager.loadDashboard();
  }

  // 任务在别处被删掉后，这个对话再也连不上了：收起并关掉它，回到列表。
  Future<void> _closeGoneSession(ChatProvider provider) async {
    final manager = context.read<SessionManager>();
    widget.onCollapse?.call();
    await Future<void>.delayed(const Duration(milliseconds: 320));
    manager.closeSession(provider.sessionName);
    await manager.loadDashboard();
  }

  // 手机上空闲时输入区会折成一条胶囊（chat_composer_fold.dart）：草稿要显示在
  // 胶囊上，点开时要把光标放回输入框 —— 两件事都得从折叠那一层够得着输入框
  // 自己的草稿和焦点，所以这两个对象由这里持有再交给 InputBar。
  final _composerCtrl = TextEditingController();
  final _composerFocus = FocusNode();
  Timer? _mergeTimer;
  String? _polledSession;
  Map<String, dynamic>? _mergeStatus;
  Timer? _livenessTimer;
  Map<String, dynamic>? _liveness;
  // Track the last-warned behind count per session so the SnackBar fires when a
  // worktree first falls behind main (or falls further), not on every 5s poll.
  int _lastWarnedBehind = 0;
  bool _syncing = false;
  // 强制同步（把同步指令当消息发出去）的在途状态，以及上一次没送达时要复用的
  // 幂等键 —— 两个容器（worktree 提示条 / 冲突横幅）共用同一份，跟 Web 一样。
  bool _forceSyncing = false;
  String? _forceSyncClientMsgId;
  bool _dispatchExpanded = false;
  // 右侧两个抽屉（调试面板 + 产物边栏）的开关、列表与轮询都在这里。
  late final ChatSidePanels _panels = ChatSidePanels(
    settings: widget.settings,
    isAlive: () => mounted,
    onChanged: () {
      if (mounted) setState(() {});
    },
  );
  // Current anchor of the dispatch floating dock (side + icon top px),
  // reported via onAnchorChanged so the background-tasks dock can yield to
  // it. Plain field, no setState — reading it next build is enough.
  FloatingDockAnchor? _dispatchAnchor;

  // Same, for the background-tasks dock: the scheduled-send dock yields to
  // both, so three floaters can coexist without stacking.
  FloatingDockAnchor? _backgroundAnchor;

  // 「有可合并内容」提示条收起成了悬浮球（web 的 `#merge-hint.collapsed`）：
  // 收起态归这一层，因为两种形态挂在同一棵树的两个位置（列内横幅 / 悬浮球），
  // 一个 widget 里换不了。只活到这次会话结束 —— 一次临时让位不该跨启动粘住。
  bool _mergeHintCollapsed = false;

  // 定时发送（Web 的 chat-scheduled-send.js）：一份 store 喂两个入口 ——
  // 输入栏的 ⏱ 和待执行时出现的悬浮球。
  ScheduledSendStore? _scheduledSend;
  String? _scheduledSendSession;

  /// 输入框把自己的「草稿读取器」放在这儿。从悬浮球排队时也要能读到输入框里
  /// 已经写好的那句话 —— 面板本身不碰输入框，只拿着这个回调问一次。
  final ValueNotifier<ScheduledSendDraftReader?> _scheduleDraftSink =
      ValueNotifier<ScheduledSendDraftReader?>(null);

  /// 引用消息用的通道：气泡那层（message_bubble 的长按弹层）需要往输入框里塞
  /// 东西，输入框却在这个 State 里。`late final` 是为了拿到一个身份稳定的闭包
  /// —— 登记与摘除靠它比对，见 [_syncQuoteInserter]。
  late final void Function(String) _quoteInserter = _insertQuote;
  ChatProvider? _quoteInserterHost;

  /// null = 还没问 / 问不到（入口照常显示）；false = 服务端明说本平台不支持
  /// 远程屏幕，⋯ 菜单里那一项撤掉。见 [_probeRemoteScreen]。
  bool? _remoteScreenSupported;

  // ── Deep-link focus (task-board "jump to message") ───────────────────────
  // Resolved at most once, after the initial history page is applied. The fade
  // is owned by _FocusHighlight; _highlightId only tells ChatMessageList which
  // bubble to wrap + hand the focus GlobalKey to. When focusMessageId is null
  // none of this ever arms (see the guard in build).
  bool _focusAttempted = false;
  bool _focusResolved = false;
  String? _highlightId;
  final GlobalKey _focusKey = GlobalKey();

  int _behindCount() => (_mergeStatus?['behind'] as num?)?.toInt() ?? 0;
  String _baseBranchName() => _mergeStatus?['baseBranch']?.toString() ?? 'main';

  /// 工作区被回收时（休眠到点，或手工清了 worktree）记录里还留着 branch +
  /// worktreePath，但本地没有 checkout。服务端在 merge-status 里给
  /// `worktreeMissing`，老口径只给 `reason: 'hibernated'` —— 两种都算「本地没有
  /// checkout」：既没有能同步的 worktree，也没有可比的落后量。说清状态，
  /// 不给那颗点了只会拿到 409 的「同步」（Web 同款判断）。
  bool _worktreeReclaimed() =>
      _mergeStatus?['worktreeMissing'] == true ||
      _mergeStatus?['reason'] == 'hibernated';

  /// 还没解决的冲突文件。服务端在 `merge-status` 里带 `conflict` /
  /// `conflictFiles`：worktree 卡在一次冲突的 rebase 上时才非空 —— 这是
  /// 「同步没走完」，不是「有文件改坏了」。
  List<String> _conflictFiles() {
    if (_mergeStatus?['conflict'] != true) return const [];
    final raw = _mergeStatus?['conflictFiles'];
    if (raw is! List) return const [];
    return raw.map((e) => '$e').where((e) => e.isNotEmpty).toList();
  }

  /// Mark a waiting turn as execution-succeeded from the classify bar.
  /// This does not complete the TaskBoard task lifecycle.
  /// Mirrors the web's ac-mark-done button (POST /api/sessions/:id/mark-task-done).
  Future<void> _markTurnSucceeded(ChatProvider provider) async {
    try {
      await ManageService(
        settings: widget.settings,
      ).markTurnSucceeded(provider.executionSessionName);
      if (!mounted) return;
      // The server will push a task_state update via WS; no manual refresh needed.
    } catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text('$e')));
    }
  }

  /// 长按「需要交互」药丸确认后：改为「达成目标」（web 的 #ac-goal-pop）。
  /// 服务端随后经 WS 推 task_state，药丸自己会换词换色。
  Future<void> _markGoalAchieved(ChatProvider provider) async {
    try {
      await ManageService(
        settings: widget.settings,
      ).markGoalAchieved(provider.executionSessionName);
    } catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text('$e')));
    }
  }

  /// 待答卡的「已解决 / 忽略」：手动了结这条提问，不发回答、不继续原任务
  /// （web 的 `#pending-user-input-dismiss`，同一个接口）。成功时 provider 已经
  /// 把卡片收起，服务端随后广播的 user_input_resolved 才是最终权威；失败要把
  /// 服务端的 code 翻成人话 —— 「会话还在跑 / 提问已变化 / 还有外部任务在等」
  /// 都是有意义的结论，不是传输故障，所以不该当成异常一抛了之。
  Future<void> _dismissPendingUserInput(ChatProvider provider) async {
    final messenger = ScaffoldMessenger.of(context);
    try {
      final result = await provider.dismissPendingUserInput();
      if (!mounted || result['ok'] == true) return;
      messenger.showSnackBar(
        SnackBar(
          content: Text(
            t('pendingInputDismissFailed', {
              'error': _dismissFailureReason(result),
            }),
          ),
        ),
      );
    } catch (error) {
      if (!mounted) return;
      messenger.showSnackBar(
        SnackBar(
          content: Text(t('pendingInputDismissFailed', {'error': '$error'})),
        ),
      );
    }
  }

  /// 服务端 `{ok:false, code}` → 一句中文原因。认不出的 code 原样透出
  /// （与 web 一样回落到通用错误文案），绝不把失败说成成功。
  String _dismissFailureReason(Map<String, dynamic> result) {
    final code = '${result['code'] ?? result['error'] ?? ''}'.trim();
    return switch (code) {
      'turn_still_active' => t('pendingInputDismissTurnActive'),
      'request_id_mismatch' => t('pendingInputDismissStale'),
      'external_wait_pending' => t('pendingInputDismissExternalWait'),
      '' => t('unknownError'),
      _ => code,
    };
  }

  Future<void> _retryApiError(ChatProvider provider) async {
    try {
      await provider.queueAction('retry');
    } catch (error) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(t('queueActionFailed', {'error': '$error'}))),
      );
    }
  }

  // One-click sync: pull the base branch into this session's worktree.
  Future<void> _syncWorktree(String sessionId) async {
    if (sessionId.isEmpty || _syncing) return;
    setState(() => _syncing = true);
    final messenger = ScaffoldMessenger.of(context);
    try {
      final res = await SessionService(
        settings: widget.settings,
      ).syncSession(sessionId);
      messenger.hideCurrentSnackBar();
      if (res['ok'] == true) {
        final merged = res['merged'] == true;
        messenger.showSnackBar(
          SnackBar(
            content: Text(
              merged
                  ? t('syncSuccess', {
                      'base': '${res['baseBranch'] ?? t('baseBranch')}',
                      'n': '${res['commits'] ?? 0}',
                    })
                  : t('syncAlreadyLatest'),
            ),
          ),
        );
      } else if ((res['conflicts'] as List?)?.isNotEmpty == true) {
        messenger.showSnackBar(
          SnackBar(
            backgroundColor: const Color(0xFFfff1ef),
            content: Text(
              t('syncConflict', {
                'files': (res['conflicts'] as List).join(', '),
              }),
              style: const TextStyle(color: Color(0xFFb64e43)),
            ),
            duration: const Duration(seconds: 6),
          ),
        );
      } else {
        messenger.showSnackBar(
          SnackBar(
            content: Text(
              t('syncFailed', {
                'error': '${res['error'] ?? t('unknownError')}',
              }),
            ),
          ),
        );
      }
      _lastWarnedBehind = 0; // allow a fresh warning if it falls behind again
      await _refreshMergeStatus(sessionId);
    } catch (e) {
      messenger.showSnackBar(
        SnackBar(content: Text(t('syncRequestFailed', {'error': '$e'}))),
      );
    } finally {
      if (mounted) setState(() => _syncing = false);
    }
  }

  /// 强制同步（Web 的「强制同步」按钮，public/chat-worktree-sync.js）：不是
  /// `POST /sync`，而是把一段同步指令当作消息发给会话本身，让 agent 在自己的
  /// worktree 里保留改动、解决冲突再同步。所以这里只负责把话送出去 —— 真正干
  /// 活的是对方那一轮。
  ///
  /// 重试用同一个 clientMsgId：服务端按它去重（turn-engine 的 containsDelivery），
  /// 所以「点了没反应，再点一次」不会变成两个同步回合。
  Future<void> _forceSyncWorktree(ChatProvider provider) async {
    if (_forceSyncing) return;
    final session = provider.executionSessionName;
    if (session.isEmpty ||
        provider.connectionState != ChatConnectionState.connected) {
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(SnackBar(content: Text(t('worktreeForceSyncNoSession'))));
      return;
    }
    setState(() => _forceSyncing = true);
    final messenger = ScaffoldMessenger.of(context);
    try {
      _forceSyncClientMsgId ??=
          'app-worktree-sync-${DateTime.now().microsecondsSinceEpoch}';
      final id = provider.sendMessage(
        _worktreeSyncPrompt,
        clientMsgId: _forceSyncClientMsgId,
      );
      messenger.hideCurrentSnackBar();
      if (id == null) {
        // sendMessage 自己已经把「连接断了」写进对话区；这里只补一句「可重试」。
        messenger.showSnackBar(
          SnackBar(
            content: Text(
              t('worktreeForceSyncFailed', {
                'error': t('worktreeForceSyncOffline'),
              }),
            ),
          ),
        );
        return;
      }
      _forceSyncClientMsgId = null; // 送达了，下一次是一条新指令
      messenger.showSnackBar(
        SnackBar(content: Text(t('worktreeForceSyncSent'))),
      );
    } catch (error) {
      messenger.showSnackBar(
        SnackBar(
          content: Text(t('worktreeForceSyncFailed', {'error': '$error'})),
        ),
      );
    } finally {
      if (mounted) setState(() => _forceSyncing = false);
    }
  }

  /// 从冲突横幅点「继续 / 放弃」：解掉卡住的那次 rebase（Web 的
  /// `resolveRebase`）。继续时仍可能有没处理完的文件 —— 那就把新的冲突列表
  /// 摆出来，别把「还有冲突」说成成功。
  Future<void> _resolveRebase(String action) async {
    final session = _polledSession ?? '';
    if (session.isEmpty) return;
    final messenger = ScaffoldMessenger.of(context);
    try {
      final res = await SessionService(
        settings: widget.settings,
      ).rebaseSession(session, action: action);
      messenger.hideCurrentSnackBar();
      if (res['ok'] == true) {
        final msg = res['aborted'] == true
            ? t('rebaseAborted')
            : res['done'] == true
            ? t('rebaseDone')
            : t('rebaseContinued');
        messenger.showSnackBar(SnackBar(content: Text(msg)));
      } else if (res['conflicts'] is List &&
          (res['conflicts'] as List).isNotEmpty) {
        messenger.showSnackBar(
          SnackBar(
            backgroundColor: const Color(0xFFfff1ef),
            content: Text(
              t('rebaseStillConflicts', {
                'files': (res['conflicts'] as List).join(', '),
              }),
              style: const TextStyle(color: Color(0xFFb64e43)),
            ),
            duration: const Duration(seconds: 6),
          ),
        );
      } else {
        messenger.showSnackBar(
          SnackBar(
            content: Text(
              t('rebaseFailed', {
                'error': '${res['error'] ?? t('unknownError')}',
              }),
            ),
          ),
        );
      }
      await _refreshMergeStatus(session);
    } catch (error) {
      messenger.showSnackBar(
        SnackBar(content: Text(t('rebaseFailed', {'error': '$error'}))),
      );
    }
  }

  /// 「如何解决」：把三步做法摆出来（Web 的 `showConflictHelp`）。不做成一键
  /// 自动解决 —— 冲突该由人（或会话那轮指令）判断，这里只解释怎么点。
  void _showConflictHelp(List<String> files) {
    showDialog<void>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        backgroundColor: const Color(0xFFffffff),
        title: Text(
          t('worktreeConflictHelpTitle'),
          style: const TextStyle(fontSize: 15, color: Color(0xFF20364d)),
        ),
        content: SingleChildScrollView(
          child: Text(
            t('worktreeConflictHelpBody', {'files': files.join('\n')}),
            style: const TextStyle(
              color: Color(0xFF233249),
              fontSize: 13,
              height: 1.6,
            ),
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialogContext),
            child: Text(
              t('close'),
              style: const TextStyle(color: Color(0xFF1267b5)),
            ),
          ),
        ],
      ),
    );
  }

  @override
  void initState() {
    super.initState();
    // 聊天宽度弹窗是边拖边预览的（跟 Web 一样先 apply 草稿、取消再回滚），
    // 高级模式开关也要实时反映到页头与上下文用量条，不能等重开对话页。
    widget.settings.chatWidth.addListener(_onSettingsChanged);
    widget.settings.advancedMode.addListener(_onSettingsChanged);
    _panels.start();
    // 调试面板的第一行（Web `chat.js:2802` 的 `dbg('state', 'page loaded…')`）：
    // 有了它，面板里第一行永远是这个会话「什么时候开的」，后面的时间戳才有参照。
    dbg('state', 'page loaded — 开始连接');
    unawaited(_probeRemoteScreen());
  }

  @override
  void didUpdateWidget(covariant ChatView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.settings != widget.settings) {
      oldWidget.settings.chatWidth.removeListener(_onSettingsChanged);
      oldWidget.settings.advancedMode.removeListener(_onSettingsChanged);
      widget.settings.chatWidth.addListener(_onSettingsChanged);
      widget.settings.advancedMode.addListener(_onSettingsChanged);
    }
  }

  /// 「🖥 屏幕」入口按本机能力显示：Windows / Linux 还没有 desktop agent，
  /// 服务端 `capabilities` 会明说 `supported:false`，菜单项就不出现（与 Web
  /// 页头同一个判断）。**只有明确的 false 才撤**：老 server 没这条路由、
  /// 或这一次探测失败都保持入口可见 —— 进去了页面自己会说原因，比一次抖动
  /// 就把功能藏掉强。
  Future<void> _probeRemoteScreen() async {
    final svc = RemoteScreenService(settings: widget.settings);
    final supported = await svc.supportsRemoteScreen();
    svc.dispose();
    if (!mounted || supported != false) return;
    setState(() => _remoteScreenSupported = false);
  }

  void _onSettingsChanged() {
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    widget.settings.chatWidth.removeListener(_onSettingsChanged);
    widget.settings.advancedMode.removeListener(_onSettingsChanged);
    // 摘掉引用通道：provider 比这个页面活得久，留着就是个能打到已销毁 State 的
    // 回调。只在还挂着我们这一个时才清 —— 换会话后新页面已经登记过自己的了。
    if (_quoteInserterHost?.quoteInserter == _quoteInserter) {
      _quoteInserterHost!.quoteInserter = null;
    }
    _scrollCtrl.dispose();
    _composerCtrl.dispose();
    _composerFocus.dispose();
    _mergeTimer?.cancel();
    _livenessTimer?.cancel();
    _scheduledSend?.dispose();
    _scheduleDraftSink.dispose();
    _panels.dispose();
    super.dispose();
  }

  /// 把「插进输入框」这个能力登记给 provider —— 气泡那层就是这么够到输入框的。
  /// 每次依赖变化都登记一遍是刻意的：换会话会换 provider 实例，通道得跟着走。
  void _syncQuoteInserter(ChatProvider provider) {
    if (identical(_quoteInserterHost, provider) &&
        provider.quoteInserter == _quoteInserter) {
      return;
    }
    if (_quoteInserterHost != null &&
        !identical(_quoteInserterHost, provider) &&
        _quoteInserterHost!.quoteInserter == _quoteInserter) {
      _quoteInserterHost!.quoteInserter = null;
    }
    provider.quoteInserter = _quoteInserter;
    _quoteInserterHost = provider;
  }

  /// 把引用块插在草稿**上面**，然后聚焦。
  ///
  /// 不覆盖草稿：引用是往你已经想说的话里加材料，不是替换它 —— Web 侧同一条
  /// 规矩。光标停在末尾，接着往下写就行。`text` 的 setter 自己会通知监听者，
  /// 折叠态（手机上空闲时输入区收成一条胶囊）因此看得到这次变化；随后的
  /// requestFocus 会把它钉开，引用就看得见了。
  void _insertQuote(String block) {
    if (!mounted || block.isEmpty) return;
    _composerCtrl.text = composerTextWithQuote(_composerCtrl.text, block);
    _composerCtrl.selection = TextSelection.collapsed(
      offset: _composerCtrl.text.length,
    );
    _composerFocus.requestFocus();
  }

  /// 定时发送跟着会话走：换会话就换一份 —— 待执行列表、角标条数、幂等键都是
  /// 这个会话的，串了会把消息排到别的会话去。
  void _syncScheduledSend(String session) {
    if (_scheduledSend != null && _scheduledSendSession == session) return;
    _scheduledSend?.dispose();
    _scheduledSendSession = session;
    _scheduledSend = session.isEmpty
        ? null
        : (ScheduledSendStore(
            service: ScheduledSendService(settings: widget.settings),
            sessionId: session,
          )..start());
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final provider = context.watch<ChatProvider>();
    _syncQuoteInserter(provider);
    // 产物边栏的 scope 是任务壳，握手完成后才拿得到 —— 这里每帧问一次，
    // 拿到就换过去（web 的 `setScope` 也是外部推进来的）。
    _panels.sync(provider.shellId);
    final session = provider.executionSessionName;
    // 会话已删：别再每几秒轮询 merge-status / liveness / 定时消息去拿 404。
    _syncScheduledSend(provider.sessionGone ? '' : session);
    if (provider.sessionGone) {
      _mergeTimer?.cancel();
      _livenessTimer?.cancel();
      return;
    }
    if (session == _polledSession) return;
    _polledSession = session;
    _lastWarnedBehind = 0; // reset warning state when switching sessions
    _mergeStatus = null;
    _mergeTimer?.cancel();
    _refreshMergeStatus(session);
    _mergeTimer = Timer.periodic(
      const Duration(seconds: 5),
      (_) => _refreshMergeStatus(session),
    );
    _liveness = null;
    _livenessTimer?.cancel();
    _refreshLiveness(session);
    _livenessTimer = Timer.periodic(
      const Duration(seconds: 4),
      (_) => _refreshLiveness(session),
    );
  }

  Future<void> _refreshLiveness(String sessionId) async {
    if (sessionId.isEmpty) return;
    try {
      final v = await SessionService(
        settings: widget.settings,
      ).fetchLiveness(sessionId);
      if (!mounted || _polledSession != sessionId) return;
      setState(() => _liveness = v);
    } catch (_) {}
  }

  Future<void> _refreshMergeStatus(String sessionId) async {
    if (sessionId.isEmpty) return;
    try {
      final status = await SessionService(
        settings: widget.settings,
      ).fetchMergeStatus(sessionId);
      if (!mounted || _polledSession != sessionId) return;
      setState(() => _mergeStatus = status);
      _maybeWarnBehind();
    } catch (_) {}
  }

  // Fire a SnackBar the moment this worktree is detected as behind its base
  // branch (and again only if it falls further behind), so the user sees it
  // without having to scan the header.
  void _maybeWarnBehind() {
    if (_worktreeReclaimed()) return;
    final behind = _behindCount();
    if (behind > _lastWarnedBehind) {
      final base = _baseBranchName();
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(
          SnackBar(
            backgroundColor: const Color(0xFFfff8eb),
            content: Text(
              t('behindWarning', {'base': base, 'n': '$behind'}),
              style: const TextStyle(color: Color(0xFFa85a25)),
            ),
            duration: const Duration(seconds: 5),
          ),
        );
    }
    _lastWarnedBehind = behind;
  }

  Future<void> _mergeCurrent(BuildContext context, String sessionId) async {
    await confirmMergeWorktree(context, widget.settings, sessionId);
    await _refreshMergeStatus(sessionId);
  }

  /// 页头 ⋯ 里的「自动提交✓/✕」（Web 的 `#auto-commit-btn` 点击）。
  Future<void> _toggleAutoCommit(ChatProvider provider) =>
      toggleSessionAutoCommit(
        provider: provider,
        manager: context.read<SessionManager>(),
      );

  // ── Deep-link focus resolution ────────────────────────────────────────────
  // Called once (post-frame) after the initial history page is applied. If the
  // target is already in the loaded transcript we just scroll+highlight;
  // otherwise we fetch the around-window and replace the transcript, then
  // scroll+highlight. If the target is missing, resume following the latest row.
  Future<void> _resolveFocus(ChatProvider provider) async {
    final focusId = widget.focusMessageId;
    if (focusId == null || focusId.isEmpty) return;
    final alreadyPresent = provider.messages.any(
      (m) =>
          m.id == focusId ||
          shellMessageOwner(
                provider.executionSessionName,
                m.id ?? '',
              ).messageId ==
              focusId,
    );
    if (!alreadyPresent) {
      bool found = false;
      try {
        found = await provider.loadHistoryAround(focusId);
      } catch (_) {
        found = false;
      }
      if (!found) {
        if (!mounted) return;
        setState(() => _focusResolved = true);
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(SnackBar(content: Text(t('messageNotFound'))));
        return; // fall back to normal bottom
      }
    }
    if (!mounted) return;
    setState(() {
      _focusResolved = true;
      _highlightId = provider.messages
          .firstWhere(
            (m) =>
                m.id == focusId ||
                shellMessageOwner(
                      provider.executionSessionName,
                      m.id ?? '',
                    ).messageId ==
                    focusId,
          )
          .id;
    });
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      final ctx = _focusKey.currentContext;
      if (ctx != null) {
        Scrollable.ensureVisible(
          ctx,
          alignment: 0.4,
          duration: const Duration(milliseconds: 300),
        );
      }
    });
  }

  void _clearHighlight() {
    if (_highlightId != null) {
      setState(() => _highlightId = null);
    }
  }

  Future<void> _openDispatchSession(DispatchQueueEntry entry) async {
    if (entry.navigationSessionIds.isEmpty) return;
    final mgr = context.read<SessionManager>();

    Session? resolveTarget() {
      for (final id in entry.navigationSessionIds) {
        for (final session in mgr.sessions) {
          if (session.id == id) return session;
        }
      }
      return null;
    }

    // A gateway execution chat can be created just before the dashboard's
    // five-second refresh. Refresh once, then fall back to the stable target.
    var target = resolveTarget();
    if (target == null) {
      await mgr.loadDashboard();
      if (!mounted) return;
      target = resolveTarget();
    }
    if (target == null) {
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(SnackBar(content: Text(t('dispatchSessionNotFound'))));
      return;
    }
    final resolvedTarget = target;
    if (_dispatchExpanded) setState(() => _dispatchExpanded = false);
    if (resolvedTarget.isChat) {
      mgr.openSession(resolvedTarget);
      mgr.switchToSession(resolvedTarget.id);
      return;
    }
    Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) =>
            TerminalScreen(settings: widget.settings, session: resolvedTarget),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final provider = context.watch<ChatProvider>();
    final mergeReady = _mergeStatus?['mergeReady'] == true;
    final autoCommit = context.select<SessionManager, bool>(
      (m) => m.autoCommitFor(provider.sessionName),
    );
    final dispatchExpanded =
        _dispatchExpanded && provider.dispatchQueue.isNotEmpty;
    // 页头的产物入口。null = 这个会话没有任务壳（web 在没有 scope 时连按钮
    // 都不建），拉回来之前只写「产物」，对齐 web 先 `t('Title')` 再补条数。
    final artifactsLabel = _panels.artifactsLabel;
    // Deep-link focus: resolve once, after the initial history page is applied.
    // Scheduled in a post-frame callback so the (async, setState-bearing)
    // resolution never runs during build. focusMessageId==null -> the guard
    // never arms, so the normal chat path is byte-for-byte unchanged.
    if (widget.focusMessageId != null &&
        !_focusAttempted &&
        provider.historyApplied) {
      _focusAttempted = true;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _resolveFocus(provider);
      });
    }
    // 新手引导的后两步套在 Scaffold 外面（第 4 步要圈住整块消息区，光圈还得压过
    // 页头，body 里那层盖不住），两个锚点则由下面那两处 [TourAnchor] 挂上去。
    return ChatTourLayer(
      composerController: _composerCtrl,
      composerFocus: _composerFocus,
      child: TaskSeparationPrompt(
        events: provider.chatEvents,
        sessionId: provider.executionSessionName,
        settings: widget.settings,
        child: TaskDirectoryHintPrompt(
          events: provider.chatEvents,
          shellId: provider.shellId,
          settings: widget.settings,
          onRelocated: () async {
            if (!mounted) return;
            await context.read<SessionManager>().loadDashboard();
          },
          child: _buildScaffold(
            context,
            provider,
            mergeReady,
            autoCommit,
            dispatchExpanded,
            artifactsLabel,
          ),
        ),
      ),
    );
  }

  Widget _buildScaffold(
    BuildContext context,
    ChatProvider provider,
    bool mergeReady,
    bool autoCommit,
    bool dispatchExpanded,
    String? artifactsLabel,
  ) {
    // Scaffold removes the bottom view inset from the MediaQuery it provides
    // to its body, so capture keyboard visibility before entering it.
    final keyboardVisible = MediaQuery.viewInsetsOf(context).bottom > 0;
    // 分类条那一行现在同时承载「实时读数」与两个动作药丸，两处判定在这里一次
    // 算好：散着写的话，状态药丸位和有按钮的状态会各说各话。
    final livenessLine = chatLivenessDeservesLine(
      _liveness?['state'] as String?,
    );
    final classifyActions = classifyBarActions(provider.classifyState);
    return Scaffold(
      backgroundColor: const Color(0xFFf4f8fd),
      body: SafeArea(
        child: LayoutBuilder(
          builder: (context, constraints) {
            // 产物边栏的宽度与「让位」规则（web task-artifacts.css）：宽屏
            // （≥760）开着时正文让出 310px，窄屏直接盖上去、宽度裁到
            // `min(310px, 100% - 18px)`。
            final metrics = sidePanelMetrics(
              constraints: constraints,
              panelOpen: _panels.artifactsOpen,
            );
            final panelWidth = metrics.width;
            final artifactsPush = metrics.push;
            return Stack(
              children: [
                // 宽屏时给产物边栏让位（web 的 body padding-right），窄屏 push 为 0。
                Padding(
                  padding: EdgeInsets.only(right: artifactsPush),
                  child: Column(
                    children: [
                      ChatHeader(
                        settings: widget.settings,
                        onCollapse: widget.onCollapse,
                        onSheetDragUpdate: widget.onSheetDragUpdate,
                        onSheetDragEnd: widget.onSheetDragEnd,
                        mergeReady: mergeReady,
                        cwd: provider.cwd,
                        branch: _mergeStatus?['branch']?.toString(),
                        behind: (_mergeStatus?['behind'] as num?)?.toInt() ?? 0,
                        onCwd: () => _showCwdDialog(context, provider),
                        onMerge: () => _mergeCurrent(
                          context,
                          provider.executionSessionName,
                        ),
                        onRole: () =>
                            _editRoleFromSession(context, provider.sessionName),
                        onMemory: () => _editMemoryFromSession(
                          context,
                          provider.sessionName,
                        ),
                        onMemo: () =>
                            _openMemoFromSession(context, provider.sessionName),
                        onShare: () => _shareFromSession(
                          context,
                          provider.sessionName,
                          widget.settings,
                        ),
                        // 强制同步与聊天宽度都挂在 ⋯ 菜单里：手机上页头那一排图标
                        // 已经排满，这两个不是每轮都要点的动作。
                        onForceSync: () => _forceSyncWorktree(provider),
                        forceSyncing: _forceSyncing,
                        onChatWidth: () =>
                            showChatWidthDialog(context, widget.settings),
                        autoCommit: autoCommit,
                        onAutoCommit: () => _toggleAutoCommit(provider),
                        onDebug: _panels.toggleDebug,
                        artifactsLabel: artifactsLabel,
                        onArtifacts: _panels.toggleArtifacts,
                        onDeleteTask: provider.taskBoundTaskId == null
                            ? null
                            : () => unawaited(_deleteBoundTask(provider)),
                        // 「🖥 屏幕」走 ⋯ 菜单（Web 页头有常驻按钮，App 页头排不下）。
                        // 传 null 时 chat_header 会整项不渲染 —— 本平台做不了
                        // 远程屏幕时这就够了，不用进去再看到一句抱歉。
                        onRemoteScreen: _remoteScreenSupported == false
                            ? null
                            : () => Navigator.push(
                          context,
                          MaterialPageRoute<void>(
                            builder: (_) => RemoteScreenScreen(
                              settings: widget.settings,
                            ),
                          ),
                        ),
                      ),
                      // The pending-answer card lives OUTSIDE the scrolling
                      // notices. ChatNoticeScroller becomes a reverse-anchored
                      // scroll view while the keyboard is up, and a card at the
                      // top of that list would have its question and first
                      // options scrolled out of view — the app then showed only
                      // a sliver wedged under the header. As a plain sibling it
                      // stays fully visible, matching the web client, whose
                      // #pending-user-input-card is a flex-shrink:0 item above
                      // #messages. Its maxHeight is measured against the
                      // keyboard-excluded body height, so a raised keyboard
                      // shrinks the card instead of clipping its top.
                      if (provider.pendingUserInput != null &&
                          !provider.pendingUserInputCollapsed)
                        _CenteredChatLane(
                          child: ConstrainedBox(
                            constraints: BoxConstraints(
                              maxHeight: constraints.maxHeight * 0.38,
                            ),
                            child: SingleChildScrollView(
                              padding: const EdgeInsets.fromLTRB(10, 7, 10, 0),
                              child: PendingUserInputPanel(
                                input: provider.pendingUserInput!,
                                enabled:
                                    provider.connectionState ==
                                    ChatConnectionState.connected,
                                // 无人值守 active：辅助 AI 代答，人手的选项/提交锁定。
                                unattendedLocked: provider.unattendedActive,
                                onAnswer: provider.sendMessage,
                                onSecretSubmit: (value) =>
                                    provider.submitPendingSecret(value),
                                onCollapse: provider.collapsePendingUserInput,
                                onDismiss: () =>
                                    _dismissPendingUserInput(provider),
                              ),
                            ),
                          ),
                        ),
                      // Keep notices and floating controls inside the transcript:
                      // the composer below can grow, fold, or move with the keyboard.
                      Expanded(
                        child: ChatNoticeScroller(
                          keyboardVisible: keyboardVisible,
                          notices: [
                            if (provider.sessionGone)
                              ChatSessionGoneBanner(
                                onClose: () => _closeGoneSession(provider),
                              ),
                            // 回合实时读数（服务端 liveness）：working/stalled
                            // 才有信息量，idle/unknown 是静息态，不占位置。
                            // 它不再单独占一行 —— 有分类条时并进同一行的状态
                            // 药丸位（「目标 · 请求/思考中 · 8s · ✕ 取消」），
                            // 只有没有分类条时才自己成行，免得顶部叠两条都在说
                            // 「还在跑」的横条。
                            if (provider.hasClassify || livenessLine)
                              AuxClassifyBar(
                                goal: provider.classifyGoal,
                                phase: provider.classifyPhase,
                                classifyState: provider.classifyState,
                                goalState: provider.classifyGoalState
                                    ?.toString(),
                                stale: provider.classifyStale,
                                liveness: livenessLine ? _liveness : null,
                                // 显隐规则集中在 helper 里（web can-mark-done /
                                // can-cancel-task 两个 class 的等价物），这里只负责把动作接上。
                                onMarkTurnSucceeded:
                                    provider.hasClassify &&
                                        classifyActions.canMarkDone
                                    ? () => _markTurnSucceeded(provider)
                                    : null,
                                onCancelTurn:
                                    provider.hasClassify &&
                                        classifyActions.canCancelTask
                                    ? provider.cancel
                                    : null,
                                onMarkGoalAchieved: provider.hasClassify
                                    ? () => _markGoalAchieved(provider)
                                    : null,
                              ),
                            _CenteredChatLane(
                              child: ChatRuntimeNoticePanel(
                                apiError: provider.apiErrorPolicy,
                                limit: provider.limitView,
                                balance: provider.balanceView,
                                arkUsage: provider.arkQuotaView,
                                kimiUsage: provider.kimiQuotaView,
                                claudeUsage: provider.claudeLimitView,
                                qoderUsage: provider.qoderQuotaView,
                                opencodeUsage: provider.opencodeQuotaView,
                                agyUsage: provider.agyQuotaView,
                                codexUsage: provider.codexQuotaView,
                                onClaudeQuotaTap: () =>
                                    provider.handleClaudeQuotaTap(),
                                onQoderQuotaTap: () =>
                                    provider.handleQoderQuotaTap(),
                                onAgyQuotaTap: () => provider.refreshAgyQuota(force: true),
                                onOpenCodeQuotaTap: () =>
                                    provider.handleOpenCodeQuotaTap(),
                                onCodexQuotaTap: () =>
                                    provider.handleCodexQuotaTap(),
                                onArkQuotaTap: () =>
                                    provider.handleArkQuotaTap(),
                                onKimiQuotaTap: () =>
                                    provider.handleKimiQuotaTap(),
                                onRetry:
                                    provider.apiErrorPolicy?.canManualRetry ==
                                        true
                                    ? () => _retryApiError(provider)
                                    : null,
                              ),
                            ),
                            // 卡在冲突里的 rebase 优先于「落后基分支」：那种状态下 behind 是 0
                            // （rebase 没走完，没得比），两个条不会同时出现，但顺序说明了
                            // 谁更该先处理 —— 冲突没解决，同步就还没结束。
                            if (_conflictFiles().isNotEmpty)
                              WorktreeConflictBanner(
                                files: _conflictFiles(),
                                onHelp: () =>
                                    _showConflictHelp(_conflictFiles()),
                                onContinue: () => _resolveRebase('continue'),
                                onAbort: () => _resolveRebase('abort'),
                                onForceSync: () => _forceSyncWorktree(provider),
                                forceSyncing: _forceSyncing,
                              ),
                            if (_worktreeReclaimed())
                              WorktreeReclaimedBanner(
                                branch: _mergeStatus?['branch']?.toString(),
                                onForceSync: () => _forceSyncWorktree(provider),
                                forceSyncing: _forceSyncing,
                              )
                            else if (_behindCount() > 0)
                              WorktreeBehindBanner(
                                behind: _behindCount(),
                                baseBranch: _baseBranchName(),
                                syncing: _syncing,
                                onSync: () => _syncWorktree(
                                  provider.executionSessionName,
                                ),
                                onForceSync: () => _forceSyncWorktree(provider),
                                forceSyncing: _forceSyncing,
                              ),
                          ],
                          // 第 4 步「第一份结果已经完成」圈的整块消息区。
                          messageList: TourAnchor(
                            step: 4,
                            child: ChatMessageList(
                              scrollCtrl: _scrollCtrl,
                              loadOlder: provider.loadOlderHistory,
                              focusPending:
                                  (widget.focusMessageId?.isNotEmpty ??
                                      false) &&
                                  !_focusResolved,
                              highlightId: _highlightId,
                              focusKey: _focusKey,
                              onHighlightDone: _clearHighlight,
                            ),
                          ),
                          overlays: [
                            if (!dispatchExpanded &&
                                provider.pendingUserInput != null &&
                                provider.pendingUserInputCollapsed)
                              Positioned(
                                right: 14,
                                bottom: 12,
                                child: _PendingInputFab(
                                  onTap: provider.expandPendingUserInput,
                                ),
                              ),
                            // 无人值守入口停在输入区上方，派发等可拖动入口为它预留空间。
                            // 状态配色/轮次徽标见
                            // [UnattendedFab]；点开是完整面板。
                            if (provider.sessionName.isNotEmpty)
                              Positioned(
                                left: 14,
                                bottom: 12,
                                child: UnattendedFab(
                                  state: provider.unattended,
                                  onTap: () => showUnattendedSheet(
                                    context,
                                    provider: provider,
                                  ),
                                ),
                              ),
                            // Background tasks (mobile): draggable floating dock — same
                            // primitive as the dispatch entry, independent persistence, and
                            // it deterministically yields to the dispatch dock's anchor on
                            // the same side so the two icons never overlap.
                            if (provider.hasBackgroundTaskRows)
                              BackgroundTasksFloatingDock(
                                key: ValueKey('bg-${provider.sessionName}'),
                                rows: provider.backgroundTaskRows(),
                                onDismiss: provider.dismissBackgroundTask,
                                obstacle: _dispatchAnchor,
                                onAnchorChanged: (sideRight, top) {
                                  final next = FloatingDockAnchor(
                                    sideRight: sideRight,
                                    top: top,
                                  );
                                  if (_backgroundAnchor == next) return;
                                  _backgroundAnchor = next;
                                  // 定时发送那个球排在这两个之后，读的是本帧之前的值 —— 同
                                  // 样的 post-frame 提醒，让它下一帧就跟上。
                                  WidgetsBinding.instance.addPostFrameCallback((
                                    _,
                                  ) {
                                    if (mounted) setState(() {});
                                  });
                                },
                                leftMinBottom: provider.sessionName.isNotEmpty
                                    ? 66
                                    : 12,
                                rightMinBottom: _dispatchRightReserve(provider),
                              ),
                            if (provider.dispatchQueue.isNotEmpty)
                              DispatchFloatingDock(
                                key: ValueKey(
                                  'dispatch-${provider.sessionName}',
                                ),
                                entries: provider.dispatchQueue,
                                resolveName: context
                                    .read<SessionManager>()
                                    .sessionDisplayName,
                                onRefresh: provider.refreshDispatchQueue,
                                onOpenSession: _openDispatchSession,
                                onExpandedChanged: (expanded) {
                                  if (mounted) {
                                    setState(
                                      () => _dispatchExpanded = expanded,
                                    );
                                  }
                                },
                                onAnchorChanged: (sideRight, top) {
                                  final next = FloatingDockAnchor(
                                    sideRight: sideRight,
                                    top: top,
                                  );
                                  if (_dispatchAnchor == next) return;
                                  _dispatchAnchor = next;
                                  // The bg dock reads the obstacle on rebuild; nudge the view
                                  // post-frame (never setState during a child's build) so the
                                  // two icons re-separate promptly instead of waiting for the
                                  // next provider notify.
                                  WidgetsBinding.instance.addPostFrameCallback((
                                    _,
                                  ) {
                                    if (mounted) setState(() {});
                                  });
                                },
                                leftMinBottom: provider.sessionName.isNotEmpty
                                    ? 66
                                    : 12,
                                rightMinBottom: _dispatchRightReserve(provider),
                              ),
                            // 定时发送的悬浮球：有待执行的消息才出现。排在最后、优先级最低，
                            // 同侧要让位给派发和后台任务两个入口 —— 两个 anchor 一起递进去。
                            if (_scheduledSend != null)
                              ScheduledSendDock(
                                key: ValueKey(
                                  'schedule-${provider.sessionName}',
                                ),
                                store: _scheduledSend!,
                                onDraft: _readComposerDraft,
                                obstacle: _dispatchAnchor,
                                extraObstacles: [
                                  if (_backgroundAnchor != null)
                                    _backgroundAnchor!,
                                ],
                                leftMinBottom: provider.sessionName.isNotEmpty
                                    ? 66
                                    : 12,
                                rightMinBottom: _dispatchRightReserve(provider),
                              ),
                            // 「有可合并内容」收起后的悬浮球：与上面三个共用同一套 primitive，
                            // 优先级最低 —— 三个球的锚点一起递进去，同侧不互相压住。
                            if (mergeReady && _mergeHintCollapsed)
                              MergeHintDock(
                                key: ValueKey('merge-${provider.sessionName}'),
                                text: _mergeStatusText(_mergeStatus),
                                onMerge: () => _mergeCurrent(
                                  context,
                                  provider.executionSessionName,
                                ),
                                onDiff: () => showSessionDiffDialog(
                                  context,
                                  settings: widget.settings,
                                  sessionId: provider.executionSessionName,
                                ),
                                obstacle: _dispatchAnchor,
                                extraObstacles: [
                                  if (_backgroundAnchor != null)
                                    _backgroundAnchor!,
                                ],
                                leftMinBottom: provider.sessionName.isNotEmpty
                                    ? 66
                                    : 12,
                                rightMinBottom: _dispatchRightReserve(provider),
                              ),
                          ],
                        ),
                      ),
                      if (widget.settings.advancedMode.value)
                        const _CenteredChatLane(child: _ContextUsageBar()),
                      if (mergeReady && !_mergeHintCollapsed)
                        MergeHintBar(
                          text: _mergeStatusText(_mergeStatus),
                          onMerge: () => _mergeCurrent(
                            context,
                            provider.executionSessionName,
                          ),
                          onDiff: () => showSessionDiffDialog(
                            context,
                            settings: widget.settings,
                            sessionId: provider.executionSessionName,
                          ),
                          onCollapse: () =>
                              setState(() => _mergeHintCollapsed = true),
                        ),
                      // 手机上往回翻消息时输入区会跟着缩小（Web 的
                      // chat-composer-collapse.js）；桌面宽度下它原样不动。
                      ChatComposerFold(
                        scrollController: _scrollCtrl,
                        inputController: _composerCtrl,
                        inputFocusNode: _composerFocus,
                        child: _CenteredChatLane(
                          // 第 3 步「把要做的事说清楚」圈的输入区。
                          child: TourAnchor(
                            step: 3,
                            child: InputBar(
                              controller: _composerCtrl,
                              focusNode: _composerFocus,
                              scheduledSend: _scheduledSend,
                              draftSink: _scheduleDraftSink,
                            ),
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
                Positioned.fill(
                  child: ChatSidePanelStack(
                    panels: _panels,
                    settings: widget.settings,
                    panelWidth: panelWidth,
                  ),
                ),
              ],
            );
          },
        ),
      ),
    );
  }

  /// 悬浮球展开的面板要草稿时回头问输入框要。输入框还没挂载（第一帧）就给
  /// 空的 —— 面板会照常报「请先在输入框填写要发送的消息」。
  ScheduledSendDraft _readComposerDraft() =>
      _scheduleDraftSink.value?.call() ?? const ScheduledSendDraft(text: '');

  /// The transcript already excludes the composer. Only the collapsed
  /// pending-answer button needs extra space on the right edge.
  double _dispatchRightReserve(ChatProvider provider) {
    return provider.pendingUserInput != null &&
            provider.pendingUserInputCollapsed
        ? 72.0
        : 12.0;
  }
}

/// 问题卡收起后显示的漂浮球：点击重新展开问题卡作答。纯本地 UI，
/// 不改变「等待回答」的服务端语义。Badge 红点 = 仍有未答问题。
class _PendingInputFab extends StatelessWidget {
  final VoidCallback onTap;
  const _PendingInputFab({required this.onTap});

  @override
  Widget build(BuildContext context) {
    return Semantics(
      button: true,
      label: t('pendingInputExpand'),
      child: Badge(
        backgroundColor: const Color(0xFFb64e43),
        smallSize: 10,
        alignment: const Alignment(0.4, -0.4),
        child: FloatingActionButton.small(
          heroTag: const Object(),
          onPressed: onTap,
          backgroundColor: const Color(0xFFfff8eb),
          foregroundColor: const Color(0xFFa85a25),
          tooltip: t('pendingInputExpand'),
          child: const Icon(Icons.help_outline_rounded),
        ),
      ),
    );
  }
}

class _CenteredChatLane extends StatelessWidget {
  final Widget child;
  const _CenteredChatLane({required this.child});

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final viewportWidth = constraints.maxWidth.isFinite
            ? constraints.maxWidth
            : MediaQuery.of(context).size.width;
        final laneWidth = _chatLaneWidth(viewportWidth);
        return Align(
          alignment: Alignment.center,
          child: SizedBox(width: laneWidth, child: child),
        );
      },
    );
  }
}

// Edit the per-session role prompt (system-prompt override) from the chat
// header overflow menu. Empty = clear → inherits the directory default.
Future<void> _editRoleFromSession(
  BuildContext context,
  String sessionId,
) async {
  final mgr = Provider.of<SessionManager>(context, listen: false);
  final messenger = ScaffoldMessenger.of(context);
  Session? s;
  for (final x in mgr.sessions) {
    if (x.id == sessionId) {
      s = x;
      break;
    }
  }
  if (s == null) {
    messenger.showSnackBar(
      SnackBar(content: Text(t('sessionInfoUnavailable'))),
    );
    return;
  }
  final picked = await showRolePromptEditor(
    context,
    current: s.rolePrompt ?? '',
    settings: mgr.settings,
  );
  if (picked == null) return; // cancelled
  try {
    await mgr.updateSessionRolePrompt(s.id, picked);
    messenger.showSnackBar(
      SnackBar(
        content: Text(
          picked.trim().isEmpty ? t('rolePromptSaved') : t('rolePromptUpdated'),
        ),
      ),
    );
  } catch (e) {
    messenger.showSnackBar(
      SnackBar(content: Text(t('rolePromptFailed', {'error': '$e'}))),
    );
  }
}

// View/edit the session's distilled memory (key problems + how they were
// solved). The aux AI maintains it on history clear/trim; here the user can read
// and tweak it. Fetched fresh since the AI may have updated it.
Future<void> _editMemoryFromSession(
  BuildContext context,
  String sessionId,
) async {
  final mgr = Provider.of<SessionManager>(context, listen: false);
  Navigator.of(context).push(
    MaterialPageRoute<void>(
      builder: (_) =>
          MemoryScreen(settings: mgr.settings, sessionId: sessionId),
    ),
  );
}

// Share a session externally. Mirrors the web share dialog: create link with
// access type + optional password + expiry, list existing shares with type
// badges and revoke buttons, copy link to clipboard.
Future<void> _shareFromSession(
  BuildContext context,
  String sessionId,
  SettingsService settings,
) async {
  final svc = SessionService(settings: settings);
  String access = 'view';
  final pwCtrl = TextEditingController();
  int expiryHrs = 0;
  String? url;
  String? error;
  bool busy = false;
  List<Map<String, dynamic>> shares = [];
  bool loadingShares = true;

  Future<void> refreshShares(StateSetter setState) async {
    try {
      shares = await svc.listShares(sessionId);
    } catch (_) {
      shares = [];
    }
    setState(() => loadingShares = false);
  }

  await showDialog<void>(
    context: context,
    builder: (ctx) => StatefulBuilder(
      builder: (ctx, setState) {
        // Load shares on first build
        if (loadingShares) {
          refreshShares(setState);
        }
        return AlertDialog(
          backgroundColor: const Color(0xFFf8fbff),
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(12),
            side: const BorderSide(color: Color(0xFFdce6f1)),
          ),
          title: Text(
            t('shareSession'),
            style: const TextStyle(color: Color(0xFF233249), fontSize: 16),
          ),
          content: SizedBox(
            width: 380,
            child: SingleChildScrollView(
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    t('shareDesc'),
                    style: const TextStyle(
                      color: Color(0xFF6f8096),
                      fontSize: 12,
                    ),
                  ),
                  ExternalAccessHint(settings: settings),
                  const SizedBox(height: 4),
                  Text(
                    t('shareOperateWarn'),
                    style: const TextStyle(
                      color: Color(0xFFb4701f),
                      fontSize: 12,
                    ),
                  ),
                  const SizedBox(height: 14),
                  // ── 交接包入口（Web share 卡片的 📦 / 📥 mode row）──
                  handoffShareDialogRow(
                    context,
                    ctx,
                    sessionId: sessionId,
                    settings: settings,
                  ),
                  const SizedBox(height: 14),
                  // ── Access type ──
                  Row(
                    children: [
                      _expandedChoice(
                        'view',
                        t('shareViewOnly'),
                        access,
                        (v) => setState(() => access = v),
                      ),
                      const SizedBox(width: 8),
                      _expandedChoice(
                        'operate',
                        t('shareOperate'),
                        access,
                        (v) => setState(() => access = v),
                      ),
                    ],
                  ),
                  const SizedBox(height: 10),
                  // ── Password ──
                  TextField(
                    controller: pwCtrl,
                    style: const TextStyle(
                      color: Color(0xFF233249),
                      fontSize: 14,
                    ),
                    decoration: InputDecoration(
                      hintText: t('sharePassword'),
                      hintStyle: const TextStyle(
                        color: Color(0xFF6f8096),
                        fontSize: 13,
                      ),
                      filled: true,
                      fillColor: const Color(0xFFf8fbff),
                      contentPadding: const EdgeInsets.symmetric(
                        horizontal: 12,
                        vertical: 10,
                      ),
                      border: const OutlineInputBorder(
                        borderRadius: BorderRadius.all(Radius.circular(8)),
                        borderSide: BorderSide(color: Color(0xFFdce6f1)),
                      ),
                    ),
                  ),
                  const SizedBox(height: 10),
                  // ── Expiry ──
                  Text(
                    t('shareExpiry'),
                    style: const TextStyle(
                      color: Color(0xFF6f8096),
                      fontSize: 11,
                    ),
                  ),
                  const SizedBox(height: 4),
                  Row(
                    children: [
                      _expiryChip(
                        t('neverExpires'),
                        0,
                        expiryHrs,
                        (v) => setState(() => expiryHrs = v),
                      ),
                      _expiryChip(
                        t('oneHour'),
                        1,
                        expiryHrs,
                        (v) => setState(() => expiryHrs = v),
                      ),
                      _expiryChip(
                        t('oneDay'),
                        24,
                        expiryHrs,
                        (v) => setState(() => expiryHrs = v),
                      ),
                      _expiryChip(
                        t('sevenDays'),
                        168,
                        expiryHrs,
                        (v) => setState(() => expiryHrs = v),
                      ),
                    ],
                  ),
                  const SizedBox(height: 14),
                  // ── Generate button ──
                  SizedBox(
                    width: double.infinity,
                    height: 42,
                    child: ElevatedButton(
                      onPressed: busy
                          ? null
                          : () async {
                              final pw = pwCtrl.text.trim();
                              if (access == 'operate' && pw.isEmpty) {
                                setState(
                                  () => error = t('sharePasswordRequired'),
                                );
                                return;
                              }
                              setState(() {
                                busy = true;
                                error = null;
                              });
                              try {
                                final r = await svc.createShare(
                                  sessionId,
                                  access: access,
                                  password: pw.isEmpty ? null : pw,
                                  expiresAt: expiryHrs > 0
                                      ? (DateTime.now().millisecondsSinceEpoch +
                                            expiryHrs * 3600 * 1000)
                                      : null,
                                );
                                setState(() {
                                  url = r['url'] as String?;
                                  busy = false;
                                });
                                pwCtrl.clear();
                                refreshShares(setState);
                              } catch (e) {
                                setState(() {
                                  error = '$e';
                                  busy = false;
                                });
                              }
                            },
                      style: ElevatedButton.styleFrom(
                        backgroundColor: const Color(0xFF2ba67a),
                        foregroundColor: Colors.white,
                      ),
                      child: busy
                          ? const SizedBox(
                              width: 18,
                              height: 18,
                              child: CircularProgressIndicator(
                                strokeWidth: 2,
                                color: Colors.white,
                              ),
                            )
                          : Text(
                              url == null
                                  ? t('shareGenerate')
                                  : t('shareRegenerate'),
                            ),
                    ),
                  ),
                  if (error != null) ...[
                    const SizedBox(height: 8),
                    Text(
                      error!,
                      style: const TextStyle(
                        color: Color(0xFFb64e43),
                        fontSize: 12,
                      ),
                    ),
                  ],
                  if (url != null) ...[
                    const SizedBox(height: 10),
                    Container(
                      padding: const EdgeInsets.all(10),
                      decoration: BoxDecoration(
                        color: const Color(0xFFf8fbff),
                        borderRadius: BorderRadius.circular(8),
                        border: Border.all(color: const Color(0xFFdce6f1)),
                      ),
                      child: Row(
                        children: [
                          Expanded(
                            child: SelectableText(
                              url!,
                              style: const TextStyle(
                                color: Color(0xFF005cc5),
                                fontSize: 12,
                              ),
                            ),
                          ),
                          const SizedBox(width: 8),
                          GestureDetector(
                            onTap: () {
                              Clipboard.setData(ClipboardData(text: url!));
                              ScaffoldMessenger.of(context).showSnackBar(
                                SnackBar(content: Text(t('shareCopied'))),
                              );
                            },
                            child: const Icon(
                              Icons.copy,
                              size: 18,
                              color: Color(0xFF6f8096),
                            ),
                          ),
                        ],
                      ),
                    ),
                  ],
                  // ── Existing shares ──
                  const SizedBox(height: 18),
                  Text(
                    t('existingShares'),
                    style: const TextStyle(
                      color: Color(0xFF6f8096),
                      fontSize: 12,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const SizedBox(height: 6),
                  if (loadingShares)
                    const Padding(
                      padding: EdgeInsets.symmetric(vertical: 12),
                      child: Center(
                        child: SizedBox(
                          width: 18,
                          height: 18,
                          child: CircularProgressIndicator(
                            strokeWidth: 2,
                            color: Color(0xFF6f8096),
                          ),
                        ),
                      ),
                    )
                  else if (shares.isEmpty)
                    Text(
                      t('none'),
                      style: const TextStyle(
                        color: Color(0xFF6f8096),
                        fontSize: 13,
                      ),
                    )
                  else
                    ...shares.map(
                      (s) => _shareCard(s, () async {
                        final token = s['token'] as String;
                        try {
                          await svc.deleteShare(sessionId, token);
                          setState(
                            () =>
                                shares.removeWhere((x) => x['token'] == token),
                          );
                        } catch (e) {
                          if (ctx.mounted) {
                            ScaffoldMessenger.of(context).showSnackBar(
                              SnackBar(
                                content: Text(
                                  t('shareRevokeFailed', {'error': '$e'}),
                                ),
                              ),
                            );
                          }
                        }
                      }),
                    ),
                ],
              ),
            ),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.of(ctx).pop(),
              child: Text(
                t('close'),
                style: const TextStyle(color: Color(0xFF6f8096)),
              ),
            ),
          ],
        );
      },
    ),
  );
}

Widget _expandedChoice(
  String value,
  String label,
  String current,
  ValueChanged<String> onChanged,
) {
  final sel = current == value;
  return Expanded(
    child: GestureDetector(
      onTap: () => onChanged(value),
      child: Container(
        padding: const EdgeInsets.symmetric(vertical: 9),
        alignment: Alignment.center,
        decoration: BoxDecoration(
          color: sel ? const Color(0xFFeaf4ff) : const Color(0xFFf8fbff),
          borderRadius: BorderRadius.circular(8),
          border: Border.all(
            color: sel ? const Color(0xFF1267b5) : const Color(0xFFdce6f1),
          ),
        ),
        child: Text(
          label,
          style: TextStyle(
            color: sel ? const Color(0xFF005cc5) : const Color(0xFF6f8096),
            fontWeight: sel ? FontWeight.w600 : FontWeight.w400,
            fontSize: 13,
          ),
        ),
      ),
    ),
  );
}

Widget _expiryChip(
  String label,
  int value,
  int current,
  ValueChanged<int> onChanged,
) {
  final sel = current == value;
  return Padding(
    padding: const EdgeInsets.only(right: 8),
    child: GestureDetector(
      onTap: () => onChanged(value),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
        decoration: BoxDecoration(
          color: sel ? const Color(0xFFeaf4ff) : const Color(0xFFf8fbff),
          borderRadius: BorderRadius.circular(6),
          border: Border.all(
            color: sel ? const Color(0xFF1267b5) : const Color(0xFFdce6f1),
          ),
        ),
        child: Text(
          label,
          style: TextStyle(
            color: sel ? const Color(0xFF005cc5) : const Color(0xFF6f8096),
            fontWeight: sel ? FontWeight.w500 : FontWeight.w400,
            fontSize: 12,
          ),
        ),
      ),
    ),
  );
}

String _shareTypeLabel(Map<String, dynamic> s) {
  if (s['type'] == 'messages') {
    return '📎 ${t('shareSnapshotSummary', {'n': '${s['messageCount'] ?? 0}', 'password': s['hasPassword'] == true ? t('sharePasswordSuffix') : ''})}';
  }
  if (s['access'] == 'operate') return '🔌 ${t('shareOperateBadge')}';
  if (s['hasPassword'] == true) return '🔒 ${t('sharePasswordBadge')}';
  return '🌐 ${t('sharePublicBadge')}';
}

Widget _shareCard(Map<String, dynamic> s, VoidCallback onRevoke) {
  final exp = s['expiresAt'] as int?;
  final expStr = exp != null && exp > 0
      ? ' · ${t('expiresAt', {'time': DateTime.fromMillisecondsSinceEpoch(exp).toLocal().toString().substring(0, 16)})}'
      : '';
  final url = (s['url'] as String?) ?? '';
  return Container(
    margin: const EdgeInsets.only(bottom: 8),
    padding: const EdgeInsets.all(10),
    decoration: BoxDecoration(
      color: const Color(0xFFf8fbff),
      borderRadius: BorderRadius.circular(8),
      border: Border.all(color: const Color(0xFFdce6f1)),
    ),
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Expanded(
              child: Text(
                '${_shareTypeLabel(s)}$expStr',
                style: const TextStyle(color: Color(0xFF005cc5), fontSize: 12),
                overflow: TextOverflow.ellipsis,
              ),
            ),
            const SizedBox(width: 8),
            GestureDetector(
              onTap: () {
                Clipboard.setData(ClipboardData(text: url));
                if (s['url'] != null) {
                  // Access via mounted context — just use a simple approach
                  try {
                    Clipboard.setData(ClipboardData(text: url));
                  } catch (_) {}
                }
              },
              child: const Icon(Icons.copy, size: 16, color: Color(0xFF6f8096)),
            ),
            const SizedBox(width: 6),
            GestureDetector(
              onTap: onRevoke,
              child: const Icon(
                Icons.close_rounded,
                size: 18,
                color: Color(0xFFb64e43),
              ),
            ),
          ],
        ),
        const SizedBox(height: 4),
        Text(
          url,
          style: const TextStyle(
            color: Color(0xFF6f8096),
            fontSize: 11,
            fontFamily: 'monospace',
          ),
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        ),
      ],
    ),
  );
}

// Open the directory-memo screen for the given session's directory. Used by the
// chat AppBar to expose the project memo without leaving the chat view.
void _openMemoFromSession(BuildContext context, String sessionId) {
  final mgr = Provider.of<SessionManager>(context, listen: false);
  Session? s;
  for (final x in mgr.sessions) {
    if (x.id == sessionId) {
      s = x;
      break;
    }
  }
  if (s == null) {
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text(t('sessionInfoUnavailable'))));
    return;
  }
  Directory? d;
  for (final x in mgr.directories) {
    if (x.id == s.dirId) {
      d = x;
      break;
    }
  }
  if (d == null) {
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text(t('fleetNotFound'))));
    return;
  }
  Navigator.push(
    context,
    MaterialPageRoute<void>(
      builder: (_) => MemoScreen(directory: d!, mgr: mgr),
    ),
  );
}

Future<void> confirmMergeWorktree(
  BuildContext context,
  SettingsService settings,
  String sessionId,
) async {
  final ok = await showDialog<bool>(
    context: context,
    builder: (dialogContext) => AlertDialog(
      backgroundColor: const Color(0xFFffffff),
      title: Text(
        t('mergeTitle'),
        style: const TextStyle(fontSize: 15, color: Color(0xFF20364d)),
      ),
      content: Text(
        t('mergeBody'),
        style: const TextStyle(color: Color(0xFF233249)),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(dialogContext, false),
          child: Text(
            t('cancel'),
            style: const TextStyle(color: Color(0xFF6f8096)),
          ),
        ),
        TextButton(
          onPressed: () => Navigator.pop(dialogContext, true),
          child: Text(
            t('merge'),
            style: const TextStyle(
              color: Color(0xFF1267b5),
              fontWeight: FontWeight.w600,
            ),
          ),
        ),
      ],
    ),
  );
  if (ok != true || !context.mounted) return;
  final messenger = ScaffoldMessenger.of(context);
  messenger.showSnackBar(SnackBar(content: Text(t('merging'))));
  try {
    final result = await SessionService(
      settings: settings,
    ).mergeSession(sessionId);
    final hasConflict =
        result['conflicts'] is List && (result['conflicts'] as List).isNotEmpty;
    String msg;
    if (result['ok'] == true) {
      msg = result['merged'] == true
          ? t('merged', {'n': '${result['commits'] ?? 0}'})
          : t('mergedNothing', {'msg': t('mergeNoNewCommits')});
    } else if (result['conflicts'] != null) {
      msg = t('mergeConflict', {
        'files': (result['conflicts'] as List).join(', '),
      });
    } else {
      msg = t('mergeFailed', {'error': '${result['error'] ?? ''}'});
    }
    messenger.hideCurrentSnackBar();
    messenger.showSnackBar(SnackBar(content: Text(msg)));
    if (hasConflict && context.mounted) {
      await showConflictDiffDialog(
        context,
        sessionId: sessionId,
        result: result,
      );
    }
  } catch (e) {
    messenger.hideCurrentSnackBar();
    messenger.showSnackBar(
      SnackBar(content: Text(t('mergeRequestFailed', {'error': '$e'}))),
    );
  }
}

String _mergeStatusText(Map<String, dynamic>? status) {
  // 工作区已回收：没有 checkout，「干净」和「落后」都不成立（Web 同款判断）。
  if (status?['worktreeMissing'] == true || status?['reason'] == 'hibernated') {
    return t('worktreeReclaimed');
  }
  if (status?['mergeReady'] != true) return t('mergeNotReady');
  final bits = <String>[];
  if (status?['dirty'] == true) bits.add(t('uncommittedChanges'));
  final ahead = (status?['ahead'] as num?)?.toInt() ?? 0;
  if (ahead > 0) bits.add(t('commitsAhead', {'n': '$ahead'}));
  final detail = bits.isEmpty ? t('mergeContentReady') : bits.join(', ');
  return t('mergeReadyDetail', {
    'detail': detail,
    'base': '${status?['baseBranch'] ?? t('baseBranch')}',
  });
}

/// Change-working-directory dialog. Used to hang off the full-width cwd bar
/// under the header; the bar is gone (the cwd now lives in the header ⋯ menu),
/// so this stands alone, opened from the menu's 「更换目录」 item.
void _showCwdDialog(BuildContext context, ChatProvider provider) {
  final ctrl = TextEditingController(text: provider.cwd);
  showDialog(
    context: context,
    builder: (dialogContext) => AlertDialog(
      title: Text(t('changeCwdTitle'), style: const TextStyle(fontSize: 15)),
      content: TextField(
        controller: ctrl,
        autofocus: true,
        style: const TextStyle(
          color: Color(0xFF233249),
          fontFamily: 'monospace',
          fontSize: 13,
        ),
        decoration: InputDecoration(
          hintText: '/path/to/project',
          hintStyle: const TextStyle(color: Color(0xFF8b9cae)),
          filled: true,
          fillColor: const Color(0xFFf4f8fd),
          border: OutlineInputBorder(borderRadius: BorderRadius.circular(6)),
          enabledBorder: OutlineInputBorder(
            borderRadius: BorderRadius.circular(6),
            borderSide: const BorderSide(color: Color(0xFFdce6f1)),
          ),
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(dialogContext),
          child: Text(
            t('cancel'),
            style: const TextStyle(color: Color(0xFF6f8096)),
          ),
        ),
        TextButton(
          onPressed: () {
            final newCwd = ctrl.text.trim();
            Navigator.pop(dialogContext);
            if (newCwd.isNotEmpty && newCwd != provider.cwd) {
              provider.changeCwd(newCwd);
            }
          },
          child: Text(
            t('apply'),
            style: const TextStyle(
              color: Color(0xFF1267b5),
              fontWeight: FontWeight.w600,
            ),
          ),
        ),
      ],
    ),
  );
}

/// Minimum gap (minutes) between two consecutive messages before a time
/// separator is drawn between them.
const int _timeSeparatorGapMinutes = 5;

/// Human-friendly time label for a chat separator, relative to now:
/// today → "HH:mm", yesterday → "昨天 HH:mm", within a week → "周X HH:mm",
/// same year → "M月d日 HH:mm", otherwise "yyyy年M月d日 HH:mm".
String formatChatTime(DateTime value) {
  final now = DateTime.now();
  final today = DateTime(now.year, now.month, now.day);
  final day = DateTime(value.year, value.month, value.day);
  final hm =
      '${value.hour.toString().padLeft(2, '0')}:${value.minute.toString().padLeft(2, '0')}';
  final diffDays = today.difference(day).inDays;
  if (diffDays == 0) return hm;
  if (diffDays == 1) return t('yesterdayAt', {'time': hm});
  if (diffDays > 1 && diffDays < 7) {
    final week = [
      t('weekdayMon'),
      t('weekdayTue'),
      t('weekdayWed'),
      t('weekdayThu'),
      t('weekdayFri'),
      t('weekdaySat'),
      t('weekdaySun'),
    ];
    return t('weekdayAt', {'day': week[value.weekday - 1], 'time': hm});
  }
  if (value.year == now.year) {
    return t('monthDayAt', {
      'month': '${value.month}',
      'day': '${value.day}',
      'time': hm,
    });
  }
  return t('yearMonthDayAt', {
    'year': '${value.year}',
    'month': '${value.month}',
    'day': '${value.day}',
    'time': hm,
  });
}

/// Centered, pill-shaped time label inserted between distant messages.
class _TimeSeparator extends StatelessWidget {
  final DateTime time;
  const _TimeSeparator({required this.time});

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 8),
      child: Center(
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 3),
          decoration: BoxDecoration(
            color: const Color(0xFFf8fbff),
            borderRadius: BorderRadius.circular(10),
          ),
          child: Text(
            formatChatTime(time),
            style: const TextStyle(color: Color(0xFF6f8096), fontSize: 11),
          ),
        ),
      ),
    );
  }
}

class ChatMessageList extends StatefulWidget {
  final ScrollController scrollCtrl;
  final Future<int> Function() loadOlder;
  final bool focusPending;

  /// Message id to deep-link highlight (null = no highlight). Drives
  /// _maybeHighlight in the itemBuilder.
  final String? highlightId;

  /// GlobalKey attached to the highlighted bubble so the host can
  /// Scrollable.ensureVisible it.
  final GlobalKey? focusKey;

  /// Fired when the highlight fade finishes so the host clears highlightId
  /// (the wrapper then unmounts, returning the bubble to its normal state).
  final VoidCallback? onHighlightDone;

  const ChatMessageList({
    super.key,
    required this.scrollCtrl,
    required this.loadOlder,
    this.focusPending = false,
    this.highlightId,
    this.focusKey,
    this.onHighlightDone,
  });

  @override
  State<ChatMessageList> createState() => _ChatMessageListState();
}

class _ChatMessageListState extends State<ChatMessageList> {
  bool _userScrolled = false;
  bool _loadingOlder = false;
  bool _followQueued = false;
  String? _focusAnchorId;
  bool _readingFocus = false;
  final _focusSliver = GlobalKey();

  @override
  void initState() {
    super.initState();
    _selectFocus();
  }

  @override
  void didUpdateWidget(ChatMessageList oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.highlightId != oldWidget.highlightId) _selectFocus();
  }

  void _selectFocus() {
    if (widget.highlightId != null) {
      _focusAnchorId = widget.highlightId;
      _readingFocus = true;
    }
  }

  bool get _canFollow =>
      !_userScrolled && !_readingFocus && !widget.focusPending;

  ScrollDirection _userDirection = ScrollDirection.idle;

  bool get _isUserInteracting {
    final ctrl = widget.scrollCtrl;
    return ctrl is ChatComposerScrollController && ctrl.isUserActive;
  }

  bool _onScroll(ScrollNotification notice) {
    if (notice.depth != 0) return false;
    if (notice is UserScrollNotification) {
      _userDirection = notice.direction;
    } else if (notice is ScrollUpdateNotification) {
      // Drag and wheel inputs announce their direction before moving pixels.
      // Keep ballistic scrolls from that gesture, but ignore jumps and layout.
      if (_userDirection == ScrollDirection.idle &&
          notice.dragDetails == null) {
        return false;
      }
      final delta = notice.scrollDelta ?? 0;
      final pos = notice.metrics;
      if (delta < 0 && pos.extentAfter > 1) {
        if (!_userScrolled) {
          setState(() => _userScrolled = true);
          context.read<ChatProvider>().onUserScroll(atBottom: false);
        }
        if (pos.extentBefore <= 80) _maybeLoadOlder();
      } else if (delta > 0 &&
          pos.extentAfter <= 2 &&
          (_userScrolled || _readingFocus)) {
        setState(() {
          _userScrolled = false;
          _readingFocus = false;
        });
        context.read<ChatProvider>().onUserScroll(atBottom: true);
      }
    } else if (notice is OverscrollNotification &&
        notice.overscroll < 0 &&
        (notice.dragDetails != null ||
            _userDirection == ScrollDirection.forward)) {
      // A user already at the first row can pull for older history without
      // any accepted scroll delta on clamping platforms.
      _maybeLoadOlder();
    } else if (notice is ScrollEndNotification) {
      _userDirection = ScrollDirection.idle;
      _followLatest();
    }
    return false;
  }

  Future<void> _maybeLoadOlder() async {
    if (_loadingOlder) return;
    final provider = context.read<ChatProvider>();
    if (provider.historyExhausted || provider.historyLoading) return;
    setState(() => _loadingOlder = true);
    final inserted = await widget.loadOlder();
    if (!mounted) return;
    if (inserted > 0 &&
        _userScrolled &&
        _focusAnchorId == null &&
        widget.scrollCtrl.hasClients) {
      // The provider has prepended the rows; the viewport still has the old
      // geometry until layout. Keep any movement made while the page loaded.
      final pos = widget.scrollCtrl.position;
      final previousMax = pos.maxScrollExtent;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || !_userScrolled || !widget.scrollCtrl.hasClients) return;
        final current = widget.scrollCtrl.position;
        if (!identical(current, pos)) return;
        final added = current.maxScrollExtent - previousMax;
        if (added > 0) current.jumpTo(current.pixels + added);
      });
    }
    setState(() => _loadingOlder = false);
  }

  // A lazy list revises maxScrollExtent as variable-height rows are built.
  // Follow the measured end after layout, including first attachment, until
  // the last row is actually visible. No intermediate animation or time limit.
  void _followLatest() {
    if (_followQueued || !_canFollow) return;
    _followQueued = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _followQueued = false;
      if (!mounted ||
          !_canFollow ||
          _isUserInteracting ||
          !widget.scrollCtrl.hasClients)
        return;
      final pos = widget.scrollCtrl.position;
      if (!pos.hasContentDimensions || pos.viewportDimension <= 0) return;
      if ((pos.maxScrollExtent - pos.pixels).abs() > 0.5) {
        pos.jumpTo(pos.maxScrollExtent);
        _followLatest();
      } else {
        // Cached providers retain their unread state across sheet instances.
        context.read<ChatProvider>().onUserScroll(atBottom: true);
      }
    });
    WidgetsBinding.instance.ensureVisualUpdate();
  }

  /// Wrap a bubble with the focus highlight (yellow, fading out over ~3.2s) and
  /// the focus GlobalKey when it is the deep-link target. Non-target bubbles
  /// pass through unchanged - so with no focus active (highlightId null) every
  /// row is identical to the pre-focus code path.
  Widget _maybeHighlight(Widget child, String? id) {
    final hid = widget.highlightId;
    if (id == null || id.isEmpty || hid == null || id != hid) return child;
    return KeyedSubtree(
      key: widget.focusKey,
      child: _FocusHighlight(
        onFadeComplete: widget.onHighlightDone,
        child: child,
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final provider = context.watch<ChatProvider>();
    final messages = provider.messages;
    if (!provider.historyApplied &&
        !messages.any(
          (m) => m.role == MessageRole.user || m.role == MessageRole.assistant,
        )) {
      return ChatLoadingView(
        onRetry: provider.reconnect,
        status: provider.statusText,
      );
    }
    final admissionProgress = provider.admissionProgressText;
    // 「思考中」那一行的渲染条件收在 provider 上：调试面板也要问同一件事
    // （`stuck` 徽章 = thinking 还在屏幕上但已经不 streaming），两边各写一份
    // 迟早会漂移，而漂移正好会让这个面板失去意义。
    final showThinking = provider.thinkingIndicatorVisible;

    _followLatest();

    return LayoutBuilder(
      builder: (context, constraints) {
        final viewportWidth = constraints.maxWidth.isFinite
            ? constraints.maxWidth
            : MediaQuery.of(context).size.width;
        final desktop = viewportWidth >= _chatDesktopBreakpoint;
        final contentWidth = _chatLaneWidth(viewportWidth);
        final sidePadding =
            ((viewportWidth - contentWidth) / 2) +
            (desktop ? _chatDesktopSidePadding : _chatMobileSidePadding);

        final count = messages.length + (showThinking ? 1 : 0);
        // A lazy list may never build an offscreen search result. For explicit
        // deep links only, put the target sliver at the viewport anchor. Keep
        // the same scroll origin after its highlight fades.
        final focusIndex = _focusAnchorId == null
            ? -1
            : messages.indexWhere((message) => message.id == _focusAnchorId);
        Widget row(int i) {
          if (i == messages.length) {
            return ThinkingIndicator(
              label: admissionProgress ?? t('admissionProcessing'),
            );
          }
          final msg = messages[i];
          // WeChat-style time separator: show a centered time label only when
          // this message is the first, or its gap from the previous message
          // exceeds the threshold — so back-to-back turns stay uncluttered.
          final prev = i > 0 ? messages[i - 1] : null;
          final showTime =
              prev == null ||
              msg.timestamp.difference(prev.timestamp).inMinutes.abs() >=
                  _timeSeparatorGapMinutes;
          final bubble = _maybeHighlight(MessageBubble(message: msg), msg.id);
          if (!showTime) return bubble;
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              _TimeSeparator(time: msg.timestamp),
              bubble,
            ],
          );
        }

        return Stack(
          children: [
            NotificationListener<ScrollMetricsNotification>(
              onNotification: (notice) {
                if (notice.depth == 0) _followLatest();
                return false;
              },
              child: NotificationListener<ScrollNotification>(
                onNotification: _onScroll,
                child: focusIndex < 0
                    ? ListView.builder(
                        controller: widget.scrollCtrl,
                        padding: EdgeInsets.fromLTRB(
                          sidePadding,
                          12,
                          sidePadding,
                          12,
                        ),
                        itemCount: count,
                        itemBuilder: (_, i) => row(i),
                      )
                    : CustomScrollView(
                        controller: widget.scrollCtrl,
                        center: _focusSliver,
                        anchor: 0.4,
                        slivers: [
                          SliverPadding(
                            padding: EdgeInsets.fromLTRB(
                              sidePadding,
                              12,
                              sidePadding,
                              0,
                            ),
                            sliver: SliverList.builder(
                              itemCount: focusIndex,
                              itemBuilder: (_, i) => row(focusIndex - 1 - i),
                            ),
                          ),
                          SliverPadding(
                            key: _focusSliver,
                            padding: EdgeInsets.fromLTRB(
                              sidePadding,
                              0,
                              sidePadding,
                              12,
                            ),
                            sliver: SliverList.builder(
                              itemCount: count - focusIndex,
                              itemBuilder: (_, i) => row(focusIndex + i),
                            ),
                          ),
                        ],
                      ),
              ),
            ),
            // Lazy-history top hint: "loading older…" while fetching, or a
            // persistent "- earliest -" marker once everything is loaded.
            if (provider.historyExhausted && messages.length > 3)
              Positioned(
                top: 6,
                left: 0,
                right: 0,
                child: Center(
                  child: Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 4,
                    ),
                    decoration: BoxDecoration(
                      color: const Color(0xFFffffff),
                      border: Border.all(color: const Color(0xFFeef3f8)),
                      borderRadius: BorderRadius.circular(999),
                    ),
                    child: Text(
                      t('historyStart'),
                      style: const TextStyle(
                        color: Color(0xFF6f8096),
                        fontSize: 12,
                      ),
                    ),
                  ),
                ),
              )
            else if (_loadingOlder || provider.historyLoading)
              Positioned(
                top: 6,
                left: 0,
                right: 0,
                child: Center(
                  child: Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 4,
                    ),
                    decoration: BoxDecoration(
                      color: const Color(0xFFffffff),
                      border: Border.all(color: const Color(0xFFeef3f8)),
                      borderRadius: BorderRadius.circular(999),
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        const SizedBox(
                          width: 12,
                          height: 12,
                          child: CircularProgressIndicator(
                            strokeWidth: 2,
                            color: Color(0xFF6f8096),
                          ),
                        ),
                        const SizedBox(width: 6),
                        Text(
                          t('loadingEarlierMessages'),
                          style: const TextStyle(
                            color: Color(0xFF6f8096),
                            fontSize: 12,
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            if (_userScrolled || _readingFocus)
              Positioned(
                bottom: 10,
                left: 0,
                right: 0,
                child: Center(
                  child: GestureDetector(
                    onTap: () {
                      provider.jumpToBottom();
                      setState(() {
                        _userScrolled = false;
                        _readingFocus = false;
                      });
                      _followLatest();
                    },
                    child: Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 14,
                        vertical: 7,
                      ),
                      decoration: BoxDecoration(
                        color: const Color(0xFF1267b5),
                        border: Border.all(color: const Color(0xFF1267b5)),
                        borderRadius: BorderRadius.circular(999),
                        boxShadow: const [
                          BoxShadow(
                            color: Color(0x66000000),
                            blurRadius: 12,
                            offset: Offset(0, 3),
                          ),
                        ],
                      ),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          const Icon(
                            Icons.keyboard_arrow_down,
                            color: Colors.white,
                            size: 18,
                          ),
                          const SizedBox(width: 4),
                          Text(
                            provider.unreadCount > 0
                                ? t('newMessagesCount', {
                                    'n': '${provider.unreadCount}',
                                  })
                                : t('backToBottom'),
                            style: const TextStyle(
                              color: Colors.white,
                              fontSize: 13,
                              fontWeight: FontWeight.w500,
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
          ],
        );
      },
    );
  }
}

/// The strip under the transcript. It answers one question — how full is the
/// context — and hands everything else to a dialog on tap or long-press.
///
/// It used to print `$2.0314 | 248038ms | 13 turn(s)`. The money came from the
/// CLI's own `result` frame, which prices with Anthropic's table no matter
/// which provider actually served the request, so it was removed rather than
/// relabelled. The web bar (public/chat-usage-readout.js) shows the same line
/// and opens the same set of rows on hover.
class _ContextUsageBar extends StatelessWidget {
  const _ContextUsageBar();

  static String _amount(int tokens) => formatCompactTokens(tokens);

  static String _summary(ContextReadout ctx) {
    final label = t('contextUsage');
    // An aggregate that overflows even after de-duplication cannot honestly
    // become a number, so it says so instead of clamping to 100%.
    if (!ctx.usable) return '$label —';
    final approx = ctx.exact ? '' : '≈';
    if (ctx.window <= 0) return '$label $approx${_amount(ctx.tokens)}';
    return '$label $approx${_amount(ctx.tokens)} / ${_amount(ctx.window)}'
        ' · $approx${ctx.percent.toStringAsFixed(1)}%';
  }

  static List<List<String>> _detailRows(ChatProvider p) {
    final rows = <List<String>>[];
    final turn = p.turnUsage;
    if (turn != null && !turn.isEmpty) {
      rows.add([
        t('usageTurnBilled'),
        '${t('usageIn')} ${_amount(turn.inputTokens)}'
            ' · ${t('usageCacheRead')} ${_amount(turn.cacheReadTokens)}'
            ' · ${t('usageCacheWrite')} ${_amount(turn.cacheCreationTokens)}'
            ' · ${t('usageOut')} ${_amount(turn.outputTokens)}',
      ]);
    }
    if (p.turnDurationText.isNotEmpty || p.turnCount > 0) {
      final parts = <String>[
        if (p.turnDurationText.isNotEmpty) p.turnDurationText,
        if (p.turnCount > 0) t('usageRounds', {'n': '${p.turnCount}'}),
      ];
      rows.add([t('usageTurnDuration'), parts.join(' · ')]);
    }
    if (p.sessionInputTokens > 0 || p.sessionOutputTokens > 0) {
      rows.add([
        t('usageSessionTotal'),
        '${t('usageIn')} ${_amount(p.sessionInputTokens)}'
            ' · ${t('usageOut')} ${_amount(p.sessionOutputTokens)}',
      ]);
    }
    return rows;
  }

  void _showDetail(BuildContext context, ChatProvider p) {
    final rows = _detailRows(p);
    final summaryTrace = p.contextTrace;
    if (rows.isEmpty && summaryTrace == null) return;
    showDialog<void>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: Text(
          t('usageDetailTitle'),
          style: const TextStyle(fontSize: 15),
        ),
        content: SizedBox(
          width: 520,
          child: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                for (final row in rows)
                  Padding(
                    padding: const EdgeInsets.only(bottom: 10),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          row[0],
                          style: const TextStyle(
                            color: Color(0xFF6f8096),
                            fontSize: 11,
                          ),
                        ),
                        const SizedBox(height: 2),
                        Text(
                          row[1],
                          style: const TextStyle(
                            color: Color(0xFF4a6076),
                            fontSize: 12,
                          ),
                        ),
                      ],
                    ),
                  ),
                Text(
                  t('usageSessionHint'),
                  style: const TextStyle(color: Color(0xFF8a9aab), fontSize: 11),
                ),
                // 新消息内嵌的只是摘要：loader 会现拉完整明细再画。
                if (summaryTrace != null)
                  ContextTraceLoader(
                    trace: summaryTrace,
                    load: p.loadContextTrace,
                  ),
              ],
            ),
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialogContext),
            child: Text(t('close')),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final provider = context.watch<ChatProvider>();
    final ctx = provider.contextReadout;
    final trace = provider.contextTrace;
    final hasDetail = _detailRows(provider).isNotEmpty || trace != null;
    // Nothing measured yet: show no strip at all rather than an empty one.
    if (ctx.isEmpty && !hasDetail) return const SizedBox.shrink();

    return GestureDetector(
      onTap: hasDetail ? () => _showDetail(context, provider) : null,
      onLongPress: hasDetail ? () => _showDetail(context, provider) : null,
      behavior: HitTestBehavior.opaque,
      child: Container(
        color: const Color(0xFFf4f8fd),
        padding: const EdgeInsets.symmetric(vertical: 4, horizontal: 8),
        child: Row(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            if (ctx.hasMeter) ...[
              Container(
                width: 56,
                height: 4,
                decoration: BoxDecoration(
                  color: const Color(0xFFf8fbff),
                  borderRadius: BorderRadius.circular(2),
                ),
                alignment: Alignment.centerLeft,
                child: FractionallySizedBox(
                  widthFactor: ctx.fraction,
                  child: Container(
                    decoration: BoxDecoration(
                      color: ctx.fraction >= 0.9
                          ? const Color(0xFFb4701f)
                          : const Color(0xFF2ba67a),
                      borderRadius: BorderRadius.circular(2),
                    ),
                  ),
                ),
              ),
              const SizedBox(width: 8),
            ],
            Flexible(
              child: Text(
                ctx.isEmpty ? t('contextUsage') : _summary(ctx),
                textAlign: TextAlign.center,
                style: const TextStyle(color: Color(0xFF8a9aab), fontSize: 11),
              ),
            ),
            if (hasDetail) ...[
              const SizedBox(width: 6),
              if (trace != null) ...[
                const Icon(Icons.link, size: 12, color: Color(0xFF8a9aab)),
                const SizedBox(width: 2),
                Text(
                  t('usageContextSources', {'n': '${contextTraceCount(trace)}'}),
                  style: const TextStyle(
                    color: Color(0xFF8a9aab),
                    fontSize: 11,
                  ),
                ),
              ] else
                Text(
                  t('usageDetail'),
                  style: const TextStyle(
                    color: Color(0xFF8b9cae),
                    fontSize: 11,
                  ),
                ),
            ],
          ],
        ),
      ),
    );
  }
}

/// Yellow highlight that fades out over ~3.2s, used by the deep-link focus to
/// draw the eye to the target message. Owns its own animation; calls
/// [onFadeComplete] when the fade finishes so the host can drop the highlight
/// id (the _maybeHighlight wrapper then unmounts, leaving the bubble in its
/// normal state - by then the opacity has already reached 0, so there is no
/// visible jump).
class _FocusHighlight extends StatefulWidget {
  final Widget child;
  final VoidCallback? onFadeComplete;
  const _FocusHighlight({required this.child, this.onFadeComplete});

  @override
  State<_FocusHighlight> createState() => _FocusHighlightState();
}

class _FocusHighlightState extends State<_FocusHighlight>
    with SingleTickerProviderStateMixin {
  late final AnimationController _ctrl;
  late final Animation<double> _opacity;

  @override
  void initState() {
    super.initState();
    _ctrl = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 3200),
    );
    _opacity = Tween<double>(
      begin: 0.45,
      end: 0.0,
    ).animate(CurvedAnimation(parent: _ctrl, curve: Curves.easeOut));
    _ctrl.forward().then((_) {
      if (mounted) widget.onFadeComplete?.call();
    });
  }

  @override
  void dispose() {
    _ctrl.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AnimatedBuilder(
      animation: _opacity,
      builder: (_, child) => DecoratedBox(
        decoration: BoxDecoration(
          color: const Color(0xFFa85a25).withValues(alpha: _opacity.value),
          borderRadius: BorderRadius.circular(8),
        ),
        child: child,
      ),
      child: widget.child,
    );
  }
}
