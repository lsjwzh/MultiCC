part of 'chat_provider.dart';

const Map<String, String> _bareChatErrorKeys = {
  'task_switching': 'taskSwitchingRefused',
  'air_request_failed': 'chatErrAirRequestFailed',
  'workspace_directory_missing': 'chatErrWorkspaceDirectoryMissing',
  'workspace_directory_path_missing': 'chatErrWorkspaceDirectoryMissing',
  'workspace_directory_not_found': 'chatErrWorkspaceDirectoryMissing',
  'workspace_git_repo_missing': 'chatErrWorkspaceGitRepoMissing',
  'workspace_base_branch_missing': 'chatErrWorkspaceBaseBranchMissing',
  'workspace_branch_missing': 'chatErrWorkspaceBranchMissing',
  'workspace_worktree_missing': 'chatErrWorkspaceWorktreeMissing',
  'session_workspace_unavailable': 'chatErrSessionWorkspaceUnavailable',
};

String _humanizeChatErrorText(String text) {
  final key = _bareChatErrorKeys[text.trim()];
  if (key == null) return text;
  final translated = t(key);
  return translated == key ? text : translated;
}

bool _isRecoverableCodexReconnectErrorText(String text) {
  // 与 public/chat-event-controller.js 的同名判定逐字对齐：前缀是车道展示名，2026-09-24
  // 改名后一次性车道写 "Codex Exec 出错："（原来 "Codex"），三种拼法都收，否则一次
  // 瞬时重连会被当成真错误画进对话。
  return RegExp(
        r'^(?:Codex|Codex Exp|Codex Exec) 出错：Reconnecting\.\.\.\s*\d+/\d+\s*\(',
      ).hasMatch(text) &&
      (text.contains('stream disconnected before completion') ||
          text.contains('response.completed'));
}

// ── Staged user sends: a sent message waiting for the server's FIFO verdict ─
//
// 对齐 web 的 stagedUserBubbles：sendMessage 不再立刻把用户气泡画进对话区，而是
// 先暂存，等服务端的 session_queue 事件裁决这条是「立即执行」还是「进 FIFO 队列」。
// 进队列的不在对话区占位（只在队列面板出现），等它真正开始执行（event=started）再
// 回填气泡；被取消（event=queued_cancelled）则丢弃。一个兜底定时器保证服务端迟迟
// 不回裁决（断连/丢事件）时消息也不会凭空消失 —— 但它只在「从未收到任何权威裁决」
// 时生效：queued:true 一旦到达，这条已确定进了 durable FIFO，兜底被取消并封死，
// 永远不会把它画进对话区。

const int _kQueuePreviewLimit = 20000;

void _applyPreviewText(StagedUserSend staged, String preview) {
  if (preview.isEmpty) return;
  // Server queue snapshots truncate text at 20,000 UTF-16 units; never
  // overwrite an unedited longer staged message with its own truncated prefix.
  if (preview.length >= _kQueuePreviewLimit &&
      staged.text.startsWith(preview)) {
    return;
  }
  staged.text = preview;
}

/// 一条已发送、等待 FIFO 裁决的用户消息。
@visibleForTesting
class StagedUserSend {
  final String clientMsgId;
  String text;

  /// 服务端 admit 后回填；started / queued_cancelled 用它精确匹配暂存条目。
  String? entryId;

  bool resolved = false;

  /// 服务端已权威裁决「进 durable FIFO」（event=queued 且 queued!=false）。
  /// 置位后兜底定时器被取消且永久失效 —— 队列消息只属于队列面板。
  bool queuedVerdict = false;

  /// 兜底：服务端没在合理时间内裁决时，回退乐观显示，避免消息消失。
  Timer? fallbackTimer;

  StagedUserSend(this.clientMsgId, this.text);
}

/// [resolveStagedQueueEvent] 对一条暂存给出的动作。
enum StagedResolution { keep, commit, discard }

/// [resolveStagedQueueEvent] 的裁决结果：对哪条暂存做什么动作，以及是否给它绑定
/// 服务端 entryId。
@visibleForTesting
class StagedVerdict {
  final StagedUserSend? target;
  final StagedResolution resolution;
  final String? bindEntryId;

  const StagedVerdict(this.target, this.resolution, {this.bindEntryId});
  static const keep = StagedVerdict(null, StagedResolution.keep);
}

/// 纯裁决器：给定暂存列表与一个 session_queue 事件，决定要 commit / discard / keep
/// 哪条（及是否绑定 entryId）。无副作用，可单测。
///
/// 关联依赖「发送顺序 = admit 裁决顺序」：同会话的 scheduler 串行 admit，所以把每个
/// `event='queued'` 依次绑到最早一条未绑定的暂存是可靠的。
@visibleForTesting
StagedVerdict resolveStagedQueueEvent(
  List<StagedUserSend> staged,
  String event,
  Map<String, dynamic> payload,
) {
  StagedUserSend? firstUnbound() {
    for (final s in staged) {
      if (s.entryId == null && !s.resolved) return s;
    }
    return null;
  }

  StagedUserSend? byEntryId(String id) {
    for (final s in staged) {
      if (s.entryId == id && !s.resolved) return s;
    }
    return null;
  }

  StagedUserSend? byClientMsgId(String id) {
    for (final s in staged) {
      if (s.clientMsgId == id && !s.resolved) return s;
    }
    return null;
  }

  final rawEntry = payload['entryId']?.toString();
  final entryId = (rawEntry != null && rawEntry.isNotEmpty) ? rawEntry : null;
  final rawClient = payload['clientMsgId']?.toString();
  final clientMsgId = (rawClient != null && rawClient.isNotEmpty)
      ? rawClient
      : null;

  switch (event) {
    case 'queued':
      // 重放幂等：这个 entryId 已绑过一条暂存（同一事件重复到达 / WS 重放），
      // 仅对 queued:true 保持幂等；若同一 entryId 随后收到 queued:false（例如
      // 队列解冻后立即执行），必须放行 commit。
      if (payload['queued'] != false &&
          entryId != null &&
          byEntryId(entryId) != null) {
        return StagedVerdict.keep;
      }
      // New servers carry clientMsgId, which remains exact even when an earlier
      // pre-FIFO progress event already committed another bubble. Legacy frames
      // retain the original serial-admission fallback.
      final target = entryId != null && byEntryId(entryId) != null
          ? byEntryId(entryId)
          : (clientMsgId == null
                ? firstUnbound()
                : byClientMsgId(clientMsgId));
      if (target?.entryId != null &&
          entryId != null &&
          target?.entryId != entryId) {
        return StagedVerdict.keep;
      }
      // queued:false = 立即执行 → 显示气泡；queued:true = 进队列 → 暂存等 started。
      final resolution = payload['queued'] == false
          ? StagedResolution.commit
          : StagedResolution.keep;
      return StagedVerdict(target, resolution, bindEntryId: entryId);
    case 'started':
    case 'claimed':
      // 这条队列消息开始执行：优先按 entryId 命中，兼容缺 entryId 时回退 clientMsgId。
      final target = (entryId == null ? null : byEntryId(entryId)) ??
          (clientMsgId == null ? null : byClientMsgId(clientMsgId));
      return StagedVerdict(
        target,
        target == null ? StagedResolution.keep : StagedResolution.commit,
      );
    case 'queued_edited':
      final target = (entryId == null ? null : byEntryId(entryId)) ??
          (clientMsgId == null ? null : byClientMsgId(clientMsgId));
      return StagedVerdict(target, StagedResolution.keep);
    case 'queued_cancelled':
      // 用户在队列面板取消了这条：丢弃暂存，不显示气泡。
      final target = entryId == null ? null : byEntryId(entryId);
      return StagedVerdict(
        target,
        target == null ? StagedResolution.keep : StagedResolution.discard,
      );
    default:
      return StagedVerdict.keep;
  }
}

/// 用户气泡的插入位：永远在「正在流式输出的助手气泡」之前，而不是列表末尾。
///
/// 暂存的 commit 时机（FIFO 裁决、4s 断连兜底、admission 进度回填）都可能
/// 晚于 message_start——那时 ensureAssistantMsg 已把正在回答这条消息的助手
/// 气泡 append 到了列表尾。盲目 add 会把用户消息画到它的回答下面（前端
/// 「助手消息在用户消息上面」的根因）。无流式尾巴或尾巴不在列表里（防御）
/// 时照常 append。
@visibleForTesting
int userBubbleInsertIndex(
  List<ChatMessage> messages,
  ChatMessage? streamingTail,
) {
  if (streamingTail != null) {
    final idx = messages.lastIndexOf(streamingTail);
    if (idx >= 0) return idx;
  }
  return messages.length;
}

/// 纯裁决器：queue-action 的 HTTP 响应 schedule 能否覆盖当前（WS 驱动的）队列
/// 状态。规则是本地因果序而非时间戳——服务器先广播 WS 事件、后写 HTTP 响应，
/// 所以「请求期间有 session_queue 事件到达」⇒ 该事件至少与响应同源同新，响应
/// 里的旧 schedule（例如 insert_queued 的 pre-tick 快照仍把已认领条目列为
/// queued）绝不能再覆盖它；返回 null 表示跳过，交给 WS 流对账。无事件交错
/// （典型：WS 断开）时才应用响应 schedule 作为兜底，条目同样立即消失。
///
/// [wsSeqAtRequest] = 发起 POST 前的事件计数；[wsSeqNow] = 应用响应时的计数。
@visibleForTesting
SessionQueueState? applyActionSchedule(
  SessionQueueState current,
  Map<String, dynamic> schedule,
  int wsSeqAtRequest,
  int wsSeqNow,
) {
  if (wsSeqNow != wsSeqAtRequest) return null;
  final snapshot = Map<String, dynamic>.from(schedule);
  snapshot['event'] = 'action';
  snapshot['items'] = snapshot['queued'];
  return SessionQueueState.fromEvent(snapshot, previous: current);
}

/// Staged send 生命周期持有者：暂存、断连兜底定时器与权威 FIFO 裁决
/// （[resolveStagedQueueEvent]）收在一处，让时序语义可以脱离真实 socket 单测。
///
/// 契约（与 web stagedUserBubbles 一致）：
///   • queued:false   → 立即 commit（画气泡）；
///   • queued:true    → 绑 entryId、取消并封死兜底；保持隐藏，只在队列面板出现；
///   • started/claimed 同 entryId → 此时且仅此时 commit 一次；
///   • queued_cancelled → discard，永不出现；
///   • 一直没有任何裁决 → 兜底定时器到点乐观 commit（断连时不让消息凭空消失）。
@visibleForTesting
class StagedSendTracker {
  StagedSendTracker({
    required this.onCommit,
    Duration fallbackTimeout = const Duration(seconds: 4),
  }) : _fallbackTimeout = fallbackTimeout;

  /// 把一条暂存画成对话区用户气泡 —— 每条被 commit 的暂存恰好回调一次；
  /// 进队列后被取消的永不回调。
  final void Function(StagedUserSend staged) onCommit;
  final Duration _fallbackTimeout;
  final List<StagedUserSend> _staged = [];

  /// 还没走完生命周期的暂存（只读视图，供断言）。
  List<StagedUserSend> get pending => List.unmodifiable(_staged);

  void stage(String clientMsgId, String text) {
    final staged = StagedUserSend(clientMsgId, text);
    _staged.add(staged);
    // 兜底只在「从未收到任何权威 FIFO 裁决」时生效：queuedVerdict 一旦置位
    // （且定时器已被取消）就绝不能再 commit。
    staged.fallbackTimer = Timer(_fallbackTimeout, () {
      if (!staged.resolved && !staged.queuedVerdict) commit(staged);
    });
  }

  /// Updates the cached text of a still-staged entry (e.g. after `edit_queued`
  /// succeeds locally or a server queue snapshot delivers edited text).
  void updateText({
    String? entryId,
    String? clientMsgId,
    required String text,
    bool isPreview = false,
  }) {
    if (text.isEmpty) return;
    final eid = entryId?.trim() ?? '';
    final cid = clientMsgId?.trim() ?? '';
    if (eid.isEmpty && cid.isEmpty) return;
    for (final staged in _staged) {
      if (staged.resolved) continue;
      final matchesEntry = eid.isNotEmpty && staged.entryId == eid;
      final matchesClient = cid.isNotEmpty && staged.clientMsgId == cid;
      if (!matchesEntry && !matchesClient) continue;
      if (isPreview) {
        _applyPreviewText(staged, text);
      } else {
        staged.text = text;
      }
    }
  }

  void _syncFromQueueItems(dynamic rawItems) {
    if (rawItems is! List) return;
    for (final raw in rawItems) {
      if (raw is! Map) continue;
      final text = (raw['text'] ?? '').toString();
      if (text.isEmpty) continue;
      updateText(
        entryId: raw['entryId']?.toString(),
        clientMsgId: raw['clientMsgId']?.toString(),
        text: text,
        isPreview: true,
      );
    }
  }

  /// 用一个 session_queue 事件裁决暂存消息：绑 entryId、按需 commit / discard。
  void reconcile(String event, Map<String, dynamic> payload) {
    _syncFromQueueItems(payload['items']);
    final verdict = resolveStagedQueueEvent(_staged, event, payload);
    if (verdict.target != null) {
      if (verdict.bindEntryId != null) {
        verdict.target!.entryId = verdict.bindEntryId;
      }
      final authoritativeText = event == 'queued_edited'
          ? (payload['text'] ?? payload['message'] ?? '').toString()
          : (payload['message'] ?? '').toString();
      if (authoritativeText.isNotEmpty) {
        verdict.target!.text = authoritativeText;
      }
    }
    if (verdict.target == null) return;
    switch (verdict.resolution) {
      case StagedResolution.commit:
        commit(verdict.target!);
      case StagedResolution.discard:
        discard(verdict.target!);
      case StagedResolution.keep:
        // keep + 有目标 = queued:true 的权威裁决：这条确实进了 durable FIFO。
        // 取消并封死兜底定时器 —— 气泡保持隐藏，等 started 才回填。
        final s = verdict.target!;
        s.queuedVerdict = true;
        s.fallbackTimer?.cancel();
        s.fallbackTimer = null;
    }
  }

  /// 把一条暂存落成对话区里的用户气泡（幂等）。
  void commit(StagedUserSend staged) {
    if (staged.resolved) return;
    staged.resolved = true;
    staged.fallbackTimer?.cancel();
    staged.fallbackTimer = null;
    _staged.remove(staged);
    onCommit(staged);
  }

  /// Commits the exact client-correlated send when a pre-FIFO admission event
  /// confirms the server received it. Returns false for another window or a
  /// replay whose bubble was already committed.
  bool commitByClientMsgId(
    String clientMsgId, {
    String? text,
    bool isPreview = false,
  }) {
    for (final staged in List<StagedUserSend>.of(_staged)) {
      if (staged.clientMsgId != clientMsgId) continue;
      if (text != null && text.isNotEmpty) {
        if (isPreview) {
          _applyPreviewText(staged, text);
        } else {
          staged.text = text;
        }
      }
      commit(staged);
      return true;
    }
    return false;
  }

  /// 用户在队列面板取消了这条暂存消息：丢弃，不显示气泡（幂等）。
  void discard(StagedUserSend staged) {
    if (staged.resolved) return;
    staged.resolved = true;
    staged.fallbackTimer?.cancel();
    staged.fallbackTimer = null;
    _staged.remove(staged);
  }

  /// 放弃所有未裁决的暂存（重连用权威历史重建、清空对话、dispose 时调用）。
  void clear() {
    for (final s in _staged) {
      s.fallbackTimer?.cancel();
      s.fallbackTimer = null;
      s.resolved = true;
    }
    _staged.clear();
  }
}
