import '../i18n.dart';

/// 「对齐最新」转 AI rebase 时发出去的指令。逐字照抄 Web 的 `syncPrompt()`
/// （public/chat-worktree-sync.js）—— 两端发的是同一条指令，措辞不能各写一份，
/// 否则同一个按钮在两个客户端会让会话做不同的事。
const String worktreeSyncPrompt =
    '请同步本会话的工作区到所属工作目录的最新本地基分支，并解决同步冲突。\n'
    '只在当前会话自己的 worktree 操作，不修改主工作区。执行时重新确认工作区、基分支、Git 状态及是否已有 merge/rebase；有未完成同步则先检查并解决。\n'
    '保留所有未提交、未跟踪文件和独有提交，必要时先建立可恢复的备份或提交；不要使用 reset --hard、clean、强制覆盖或丢弃无法证明已合入的改动。\n'
    '确认没有其他 Git 操作或写入者并发后，用合适的 fast-forward、rebase 或 merge 同步，结合双方意图解决冲突，不盲选 ours/theirs。无法判断归属或冲突含义时保留现场并说明阻碍。\n'
    '完成后运行与改动相关的检查，核验 git status --short 和 HEAD...基分支 的 ahead/behind，确认 behind 为 0；如仍有 ahead 或保留的改动请说明。报告同步结果后继续原任务。';

/// 统一的 worktree「对齐最新」两步协调器（快速同步 → 409 自动切 AI rebase）。
///
/// 1. 工作区已回收（`worktreeMissing` / `hibernated`）、正卡在冲突里、或正在重试
///    上一次未确认送达的 AI 同步指令（`pendingClientMsgId != null`）时，跳过必定
///    409 的快速同步，直接发送 AI rebase 指令（复用同一个幂等 `clientMsgId`）。
/// 2. 其余情况先调 `POST /api/sessions/:id/sync`（快速、零 AI token）：
///    - 200 成功：提示同步结果并刷新 merge-status，结束（不发 AI 消息）。
///    - 409（冲突 / 脏工作区 / 会话忙碌 / 缺 worktree）：刷新 merge-status 并自动
///      切到 AI rebase 指令发送（保留 `clientMsgId` 幂等键）。
///    - 其他错误（网络异常 / 5xx / 400 等）：只报错误，不误发 AI 消息。
/// 3. 单一 [busy] 标志横跨两步，挡住并发连点。
class WorktreeSyncCoordinator {
  bool _busy = false;
  String? _pendingClientMsgId;
  final String Function() _idGenerator;

  WorktreeSyncCoordinator({String Function()? idGenerator})
    : _idGenerator = idGenerator ?? _defaultClientMsgId;

  bool get busy => _busy;
  String? get pendingClientMsgId => _pendingClientMsgId;

  static String _defaultClientMsgId() =>
      'app-worktree-sync-${DateTime.now().microsecondsSinceEpoch}';

  /// 切换会话时清掉上一个会话残留的重试幂等键，避免串到新会话上。
  void resetForSession() {
    _pendingClientMsgId = null;
  }

  Future<void> sync({
    required String sessionId,
    required String Function() currentSessionId,
    required bool reclaimed,
    required bool inConflict,
    required bool Function() isConnected,
    required Future<Map<String, dynamic>> Function(String sessionId) fastSync,
    required Future<void> Function(String sessionId) refreshMergeStatus,
    required String? Function(String text, {String? clientMsgId}) sendAiMessage,
    required void Function(String message) showNotice,
    void Function()? onBusyChanged,
    void Function()? onFastSyncComplete,
    bool Function()? isAlive,
  }) async {
    if (_busy) return;
    final alive = isAlive ?? () => true;
    if (sessionId.isEmpty) {
      showNotice(t('worktreeForceSyncNoSession'));
      return;
    }

    final directAi = reclaimed || inConflict || _pendingClientMsgId != null;
    if (directAi && !isConnected()) {
      showNotice(t('worktreeForceSyncNoSession'));
      return;
    }

    _busy = true;
    onBusyChanged?.call();
    try {
      if (directAi) {
        _sendAiRebase(
          isConnected: isConnected,
          sendAiMessage: sendAiMessage,
          showNotice: showNotice,
        );
        return;
      }

      final Map<String, dynamic> res;
      try {
        res = await fastSync(sessionId);
      } catch (e) {
        if (!alive()) return;
        showNotice(t('syncRequestFailed', {'error': '$e'}));
        return;
      }
      if (!alive() || currentSessionId() != sessionId) return;

      if (res['ok'] == true) {
        final merged = res['merged'] == true;
        showNotice(
          merged
              ? t('syncSuccess', {
                  'base': '${res['baseBranch'] ?? t('baseBranch')}',
                  'n': '${res['commits'] ?? 0}',
                })
              : t('syncAlreadyLatest'),
        );
        onFastSyncComplete?.call();
        await refreshMergeStatus(sessionId);
        return;
      }

      final statusCode = res['statusCode'];
      final is409 =
          statusCode == 409 ||
          res['blocked'] == true ||
          (statusCode == null &&
              (res['conflicts'] as List?)?.isNotEmpty == true);
      if (is409) {
        onFastSyncComplete?.call();
        await refreshMergeStatus(sessionId);
        if (!alive() || currentSessionId() != sessionId) return;
        _sendAiRebase(
          isConnected: isConnected,
          sendAiMessage: sendAiMessage,
          showNotice: showNotice,
        );
        return;
      }

      showNotice(
        t('syncFailed', {'error': '${res['error'] ?? t('unknownError')}'}),
      );
    } finally {
      _busy = false;
      if (alive()) onBusyChanged?.call();
    }
  }

  void _sendAiRebase({
    required bool Function() isConnected,
    required String? Function(String text, {String? clientMsgId}) sendAiMessage,
    required void Function(String message) showNotice,
  }) {
    if (!isConnected()) {
      showNotice(t('worktreeForceSyncNoSession'));
      return;
    }
    try {
      _pendingClientMsgId ??= _idGenerator();
      final id = sendAiMessage(
        worktreeSyncPrompt,
        clientMsgId: _pendingClientMsgId,
      );
      if (id == null) {
        showNotice(
          t('worktreeForceSyncFailed', {'error': t('worktreeForceSyncOffline')}),
        );
        return;
      }
      _pendingClientMsgId = null;
      showNotice(t('worktreeForceSyncSent'));
    } catch (error) {
      showNotice(t('worktreeForceSyncFailed', {'error': '$error'}));
    }
  }
}
