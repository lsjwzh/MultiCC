import 'package:flutter/material.dart';

import '../i18n.dart';
import '../models/chat_runtime_state.dart';
import '../models/dispatch_queue.dart';
import '../models/vendor_quota.dart';
import '../theme.dart';
import '../utils/status_presentation.dart';

class PendingUserInputPanel extends StatefulWidget {
  final PendingUserInput input;
  final bool enabled;
  final ValueChanged<String> onAnswer;

  /// secret 模式的提交口（input.isSecret 时生效）：值直存服务端保险箱，
  /// 不走 onAnswer/聊天文本。可选；不传时 secret 卡退化成普通文本框。
  final ValueChanged<String>? onSecretSubmit;

  /// 收起为漂浮球（可选；不传则不显示收起按钮）。收起纯属本地 UI，
  /// 不改变「等待回答」的服务端语义。
  final VoidCallback? onCollapse;

  /// 「已解决 / 忽略」：手动了结这条提问（web 的 `#pending-user-input-dismiss`）。
  /// 与 onCollapse 不同，它会真的改变服务端的等待态 —— 不发回答、不继续原任务。
  /// 可选；不传则不显示该按钮。
  final VoidCallback? onDismiss;

  /// 无人值守 `active` 时整张卡的作答口（选项 / 文本框 / 提交 / 忽略）锁住：
  /// 这段时间由辅助 AI 代为回答（v2 契约）。收起按钮不受影响 —— 它只是本地 UI。
  final bool unattendedLocked;

  const PendingUserInputPanel({
    super.key,
    required this.input,
    required this.enabled,
    required this.onAnswer,
    this.onSecretSubmit,
    this.onCollapse,
    this.onDismiss,
    this.unattendedLocked = false,
  });

  @override
  State<PendingUserInputPanel> createState() => _PendingUserInputPanelState();
}

class _PendingUserInputPanelState extends State<PendingUserInputPanel> {
  final Set<String> _selected = {};
  final TextEditingController _customAnswer = TextEditingController();

  @override
  void initState() {
    super.initState();
    _customAnswer.addListener(_refreshSubmitState);
  }

  void _refreshSubmitState() {
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    _customAnswer
      ..removeListener(_refreshSubmitState)
      ..dispose();
    super.dispose();
  }

  @override
  void didUpdateWidget(covariant PendingUserInputPanel oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.input.requestId != widget.input.requestId) {
      _selected.clear();
      _customAnswer.clear();
    }
  }

  void _submitCustomAnswer() {
    final answer = _customAnswer.text.trim();
    if (!widget.enabled || answer.isEmpty) return;
    if (widget.input.isSecret && widget.onSecretSubmit != null) {
      widget.onSecretSubmit!(answer);
      return;
    }
    widget.onAnswer(answer);
  }

  @override
  Widget build(BuildContext context) {
    final input = widget.input;
    // 作答口统一走这一个判据：连接态 × 无人值守锁。
    final enabled = widget.enabled && !widget.unattendedLocked;
    final question = input.question.isEmpty
        ? t('pendingInputFallback')
        : input.question;
    return Container(
      key: const Key('pending-user-input-panel'),
      width: double.infinity,
      margin: const EdgeInsets.only(bottom: 7),
      padding: const EdgeInsets.all(10),
      decoration: BoxDecoration(
        color: const Color(0xFFfff8eb),
        border: Border.all(color: const Color(0xFFa85a25)),
        borderRadius: BorderRadius.circular(10),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: [
          Row(
            children: [
              Icon(
                input.isSecret
                    ? Icons.lock_outline_rounded
                    : Icons.help_outline_rounded,
                size: 16,
                color: const Color(0xFFa85a25),
              ),
              const SizedBox(width: 6),
              Expanded(
                child: Text(
                  input.isSecret
                      ? t('pendingSecretTitle')
                      : t('pendingInputTitle'),
                  style: const TextStyle(
                    color: Color(0xFFa85a25),
                    fontSize: 12,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              if (widget.onCollapse != null)
                IconButton(
                  key: const Key('pending-collapse'),
                  onPressed: widget.enabled ? widget.onCollapse : null,
                  icon: const Icon(Icons.unfold_less_rounded, size: 18),
                  tooltip: t('pendingInputCollapse'),
                  visualDensity: VisualDensity.compact,
                  padding: EdgeInsets.zero,
                  constraints: const BoxConstraints(
                    minWidth: 28,
                    minHeight: 28,
                  ),
                  color: const Color(0xFFa85a25),
                ),
            ],
          ),
          const SizedBox(height: 6),
          Text(
            question,
            style: const TextStyle(
              color: Color(0xFF233249),
              fontSize: 13,
              height: 1.4,
            ),
          ),
          if (input.reason.isNotEmpty) ...[
            const SizedBox(height: 4),
            Text(
              input.reason,
              style: const TextStyle(
                color: Color(0xFF6f8096),
                fontSize: 11,
                height: 1.35,
              ),
            ),
          ],
          // 无人值守进行中：这张卡由辅助 AI 代答，人手的作答口全部禁用。
          if (widget.unattendedLocked) ...[
            const SizedBox(height: 4),
            Text(
              t('unattendedPendingInputHint'),
              key: const Key('pending-unattended-hint'),
              style: const TextStyle(
                color: Color(0xFFa85a25),
                fontSize: 11,
                fontWeight: FontWeight.w600,
                height: 1.35,
              ),
            ),
          ],
          // secret 模式只收一个值，不渲染选项按钮。
          if (input.options.isNotEmpty && !input.isSecret) ...[
            const SizedBox(height: 8),
            Wrap(
              spacing: 6,
              runSpacing: 6,
              children: input.options
                  .map((option) {
                    if (!input.allowMultiple) {
                      return OutlinedButton(
                        key: Key('pending-option-$option'),
                        onPressed: enabled ? () => widget.onAnswer(option) : null,
                        style: OutlinedButton.styleFrom(
                          foregroundColor: const Color(0xFFa85a25),
                          side: const BorderSide(color: Color(0xFFa85a25)),
                          visualDensity: VisualDensity.compact,
                        ),
                        child: Text(option),
                      );
                    }
                    return FilterChip(
                      key: Key('pending-option-$option'),
                      selected: _selected.contains(option),
                      onSelected: enabled
                          ? (selected) {
                              setState(() {
                                if (selected) {
                                  _selected.add(option);
                                } else {
                                  _selected.remove(option);
                                }
                              });
                            }
                          : null,
                      label: Text(option),
                    );
                  })
                  .toList(growable: false),
            ),
            if (input.allowMultiple) ...[
              const SizedBox(height: 8),
              FilledButton.tonal(
                key: const Key('pending-submit-multiple'),
                onPressed: enabled && _selected.isNotEmpty
                    ? () => widget.onAnswer(
                        input.options.where(_selected.contains).join(', '),
                      )
                    : null,
                child: Text(t('submitAnswer')),
              ),
            ],
          ],
          const SizedBox(height: 8),
          Row(
            crossAxisAlignment: CrossAxisAlignment.end,
            children: [
              Expanded(
                child: TextField(
                  key: Key(
                    input.isSecret ? 'pending-secret-text' : 'pending-free-text',
                  ),
                  controller: _customAnswer,
                  enabled: enabled,
                  minLines: 1,
                  maxLines: input.isSecret ? 1 : 3,
                  obscureText: input.isSecret,
                  autocorrect: !input.isSecret,
                  enableSuggestions: !input.isSecret,
                  textInputAction: TextInputAction.done,
                  onSubmitted: (_) => _submitCustomAnswer(),
                  style: const TextStyle(
                    color: Color(0xFF233249),
                    fontSize: 13,
                  ),
                  decoration: InputDecoration(
                    isDense: true,
                    hintText: input.isSecret
                        ? t('pendingSecretHint')
                        : t('pendingInputFreeTextHint'),
                    hintStyle: const TextStyle(
                      color: Color(0xFF6f8096),
                      fontSize: 11,
                    ),
                    filled: true,
                    fillColor: const Color(0xFFf4f8fd),
                    contentPadding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 9,
                    ),
                    enabledBorder: OutlineInputBorder(
                      borderRadius: BorderRadius.circular(8),
                      borderSide: const BorderSide(color: Color(0xFFdfc990)),
                    ),
                    focusedBorder: OutlineInputBorder(
                      borderRadius: BorderRadius.circular(8),
                      borderSide: const BorderSide(color: Color(0xFFa85a25)),
                    ),
                  ),
                ),
              ),
              const SizedBox(width: 7),
              FilledButton(
                key: const Key('pending-submit-text'),
                onPressed:
                    enabled && _customAnswer.text.trim().isNotEmpty
                    ? _submitCustomAnswer
                    : null,
                child: Text(t('submitAnswer')),
              ),
              // 与提交并排的「已解决 / 忽略」（web 同一行右侧）。用紧凑的
              // TextButton：它是脱困出口，不该和「提交」抢视觉。
              if (widget.onDismiss != null)
                Tooltip(
                  message: t('pendingInputDismissHint'),
                  child: TextButton(
                    key: const Key('pending-dismiss'),
                    onPressed: enabled ? widget.onDismiss : null,
                    style: TextButton.styleFrom(
                      foregroundColor: const Color(0xFF6f8096),
                      visualDensity: VisualDensity.compact,
                      padding: const EdgeInsets.symmetric(horizontal: 8),
                      minimumSize: const Size(0, 32),
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    child: Text(
                      t('pendingInputDismiss'),
                      style: const TextStyle(fontSize: 11),
                    ),
                  ),
                ),
            ],
          ),
        ],
      ),
    );
  }
}

class SessionQueuePanel extends StatefulWidget {
  final SessionQueueState queue;
  final bool enabled;
  final Future<void> Function(String action) onAction;
  final Future<void> Function(String entryId) onCancelQueued;

  /// 「立刻插入」：停掉当前回复并让这条暂存消息马上执行（web 端同名按钮）。
  /// 可选，省略时列表项只显示取消按钮（旧行为）。
  final Future<void> Function(String entryId)? onInsertQueued;

  /// 「移动顺序」：把一条暂存消息落到列表里的新下标（web 端拖动手柄同一动作）。
  /// 可选，省略时列表不给拖动手柄，仍是只能取消的静态列表。
  final Future<void> Function(String entryId, int toIndex)? onReorderQueued;

  /// 「修改正文」：双击一条还没执行的暂存消息，弹出输入框改正文（web 端
  /// 双击同一动作）。可选，省略时行的正文只读、不改。
  final Future<void> Function(String entryId, String text)? onEditQueued;

  const SessionQueuePanel({
    super.key,
    required this.queue,
    required this.enabled,
    required this.onAction,
    required this.onCancelQueued,
    this.onInsertQueued,
    this.onReorderQueued,
    this.onEditQueued,
  });

  @override
  State<SessionQueuePanel> createState() => _SessionQueuePanelState();
}

class _SessionQueuePanelState extends State<SessionQueuePanel> {
  bool _expanded = false;
  bool _busy = false;

  // 文案/图标/色彩全部取自中心 registry，队列面板不再自带一套状态词表。
  StatusSpec _spec(CanonicalStatus state) => statusPresentation[state]!;

  /// 跑一个队列动作。返回 false 表示这次没有成功——面板忙碌、未连接，或
  /// 动作本身被服务端拒绝（失败提示由动作自己弹出）。调用方据此决定要不要
  /// 报「成功」，否则断线或被拒时会弹出一条假的已修改提示。
  Future<bool> _run(Future<void> Function() action) async {
    if (_busy || !widget.enabled) return false;
    setState(() => _busy = true);
    try {
      await action();
      return true;
    } catch (_) {
      // 动作内部已把失败原因弹给用户（_runQueueAction 的 catch），这里吞掉
      // 异常只是阻止调用方再补一条成功提示。
      return false;
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  /// 双击一条还没执行的暂存消息：弹出输入框改正文（web 端 `session-queue-text`
  /// 的 dblclick 同一动作）。改完交回服务端，随下一次 schedule 广播刷新所有端。
  Future<void> _editQueued(SessionQueueItem item) async {
    final controller = TextEditingController(text: item.text);
    final messenger = ScaffoldMessenger.of(context);
    final next = await showDialog<String>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        backgroundColor: const Color(0xFFffffff),
        title: Text(
          t('queuedMessageEditTitle'),
          style: const TextStyle(fontSize: 15, color: Color(0xFF20364d)),
        ),
        content: TextField(
          key: const Key('queued-edit-input'),
          controller: controller,
          autofocus: true,
          maxLines: 5,
          maxLength: 20000,
          style: const TextStyle(color: Color(0xFF233249), fontSize: 13),
          decoration: sheetInputDecoration(
            hint: t('queuedMessageEditHint'),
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
            key: const Key('queued-edit-save'),
            onPressed: () => Navigator.pop(dialogContext, controller.text),
            child: Text(
              t('save'),
              style: const TextStyle(
                color: Color(0xFF1267b5),
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
        ],
      ),
    );
    final edit = widget.onEditQueued;
    if (next == null || edit == null) return;
    final value = next.trim();
    if (value.isEmpty || value == item.text) return;
    final sent = await _run(() => edit(item.entryId, value));
    if (!sent) return;
    messenger.showSnackBar(
      SnackBar(content: Text(t('queuedMessageEdited'))),
    );
  }

  @override
  Widget build(BuildContext context) {
    final queue = widget.queue;
    if (queue.items.isEmpty && !queue.isFrozen) {
      return const SizedBox.shrink();
    }
    return Container(
      key: const Key('session-queue-panel'),
      width: double.infinity,
      margin: const EdgeInsets.only(bottom: 7),
      decoration: BoxDecoration(
        color: const Color(0xFFffffff),
        border: Border.all(
          color: queue.runState == CanonicalStatus.error
              ? const Color(0xFFb64e43)
              : const Color(0xFFccdbea),
        ),
        borderRadius: BorderRadius.circular(10),
        boxShadow: const [
          BoxShadow(
            color: Color(0x55000000),
            blurRadius: 14,
            offset: Offset(0, -4),
          ),
        ],
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          InkWell(
            borderRadius: BorderRadius.circular(10),
            onTap: () => setState(() => _expanded = !_expanded),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              child: Row(
                children: [
                  const Icon(
                    Icons.schedule_send_rounded,
                    size: 15,
                    color: Color(0xFFa85a25),
                  ),
                  const SizedBox(width: 6),
                  Text(
                    t('queuedMessageCount', {'n': '${queue.items.length}'}),
                    style: const TextStyle(
                      color: Color(0xFFa85a25),
                      fontSize: 12,
                    ),
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Builder(
                      builder: (_) {
                        final spec = _spec(queue.runState);
                        // freezeReason 会出现在用户可见文案里，必须先脱敏：
                        // 已知枚举键原样透出，其余去掉路径/URL/长 token 并截断。
                        final reason = queue.isFrozen
                            ? sanitizeReason(queue.freezeReason)
                            : '';
                        return Semantics(
                          label: spec.semanticLabel,
                          child: Text(
                            reason.isEmpty
                                ? '${spec.icon} ${spec.label}'
                                : '${spec.icon} ${spec.label} · $reason',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            textAlign: TextAlign.end,
                            style: const TextStyle(
                              color: Color(0xFF6f8096),
                              fontSize: 11,
                            ),
                          ),
                        );
                      },
                    ),
                  ),
                  Icon(
                    _expanded ? Icons.expand_less : Icons.expand_more,
                    size: 18,
                    color: const Color(0xFF6f8096),
                  ),
                ],
              ),
            ),
          ),
          if (queue.isFrozen)
            Padding(
              padding: const EdgeInsets.fromLTRB(8, 0, 8, 7),
              child: Wrap(
                spacing: 6,
                runSpacing: 4,
                children: [
                  if (queue.canRetry)
                    _QueueActionButton(
                      key: const Key('queue-action-retry'),
                      label: t('retryTask'),
                      onPressed: _busy || !widget.enabled
                          ? null
                          : () => _run(() => widget.onAction('retry')),
                    ),
                  if (queue.canResume)
                    _QueueActionButton(
                      key: const Key('queue-action-resume'),
                      label: t('resumeTask'),
                      onPressed: _busy || !widget.enabled
                          ? null
                          : () => _run(() => widget.onAction('resume')),
                    ),
                  if (queue.canSkip)
                    _QueueActionButton(
                      key: const Key('queue-action-skip'),
                      label: t('skipTask'),
                      onPressed: _busy || !widget.enabled
                          ? null
                          : () => _run(() => widget.onAction('skip')),
                    ),
                  if (queue.canCancelActive)
                    _QueueActionButton(
                      key: const Key('queue-action-cancel'),
                      label: t('cancelTask'),
                      danger: true,
                      onPressed: _busy || !widget.enabled
                          ? null
                          : () => _run(() => widget.onAction('cancel')),
                    ),
                ],
              ),
            ),
          if (_expanded && queue.items.isNotEmpty)
            ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 240),
              child: _list(),
            ),
        ],
      ),
    );
  }

  /// 展开后的暂存列表。能拖排时用 ReorderableListView（手柄只挂在可移动的行
  /// 上），否则退回原来的静态列表——判据和 web 端一致：两条以上、每条都有
  /// entryId（既要当稳定 key，也是移动要提交的标识）且调用方给了回调。
  Widget _list() {
    final items = widget.queue.items;
    if (!_reorderable) {
      return SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(8, 0, 8, 8),
        child: Column(children: [for (final item in items) _row(item)]),
      );
    }
    return ReorderableListView.builder(
      // 面板嵌在输入区里，高度由外层 ConstrainedBox 决定：列表自己算高，免得
      // 抢走外层滚动手势。
      shrinkWrap: true,
      buildDefaultDragHandles: false,
      padding: const EdgeInsets.fromLTRB(8, 0, 8, 8),
      itemCount: items.length,
      onReorder: _handleReorder,
      proxyDecorator: (child, index, animation) => Material(
        color: const Color(0xFFffffff),
        elevation: 3,
        borderRadius: BorderRadius.circular(6),
        child: child,
      ),
      itemBuilder: (context, index) => _row(items[index], dragIndex: index),
    );
  }

  bool get _reorderable =>
      widget.onReorderQueued != null &&
      widget.queue.items.length > 1 &&
      widget.queue.items.every((item) => item.entryId.isNotEmpty);

  /// 只有还没被调度器领取的 pending 条目能移动（服务端 reorderQueued 的守卫
  /// 也是这条）；已经被领走的行不给手柄，省得摆出能拖的样子再被拒。
  bool _movable(SessionQueueItem item) => item.canCancel;

  /// ReorderableListView 给的是「插入位」：往下拖时目标下标要减一，才是这条
  /// 消息最终落到的位置——和服务端按同一份列表算出来的 position 同一语义，
  /// 所以不用再换算。本地不做乐观重排，落点由服务端回来的 schedule 定。
  void _handleReorder(int oldIndex, int newIndex) {
    final to = newIndex > oldIndex ? newIndex - 1 : newIndex;
    if (to == oldIndex) return;
    final item = widget.queue.items[oldIndex];
    if (!_movable(item)) return;
    _run(() => widget.onReorderQueued!(item.entryId, to));
  }

  Widget _row(SessionQueueItem item, {int? dragIndex}) {
    final showHandle = dragIndex != null && _movable(item);
    final row = _rowBody(item, dragIndex: dragIndex, showHandle: showHandle);
    if (!showHandle) return row;
    // 手机上用户的直觉是「长按整行拖」，只靠行首 16px 的小手柄几乎按不中；
    // 整行再挂一层长按起拖（手柄本身仍是按下即拖）。key 必须留在最外层，
    // ReorderableListView 靠它认行。
    return ReorderableDelayedDragStartListener(
      key: ValueKey('queue-row-${item.entryId}'),
      index: dragIndex,
      enabled: !_busy && widget.enabled,
      child: row,
    );
  }

  Widget _rowBody(
    SessionQueueItem item, {
    int? dragIndex,
    required bool showHandle,
  }) {
    return Container(
      // 可拖的行由外层长按监听器带 key，这里不能重复挂同一个 key。
      key: showHandle ? null : ValueKey('queue-row-${item.entryId}'),
      width: double.infinity,
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
      decoration: const BoxDecoration(
        border: Border(top: BorderSide(color: Color(0xFFdce6f1))),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (showHandle)
            ReorderableDragStartListener(
              key: Key('reorder-queued-${item.entryId}'),
              index: dragIndex!,
              enabled: !_busy && widget.enabled,
              // 不能用 Tooltip：手机上它靠长按弹出，弹出那一刻长按识别器赢下
              // 手势竞技场，拖拽识别器被判出局——表现就是「按住有提示，拖了没
              // 反应」。提示文字改走无障碍标签。透明底色把热区撑到 24×24，
              // 免得只有 16px 的图标笔画本身能按中。
              child: Semantics(
                label: t('reorderQueuedMessage'),
                child: const Padding(
                  padding: EdgeInsets.only(right: 3),
                  child: ColoredBox(
                    color: Color(0x00000000),
                    child: SizedBox(
                      width: 24,
                      height: 24,
                      child: Center(
                        child: Icon(
                          Icons.drag_indicator_rounded,
                          size: 16,
                          color: Color(0xFF93a7bb),
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          Expanded(
            child: GestureDetector(
              // 长消息不会把整条队列撑到失控：正文固定在最多 3 行的高度内，
              // 双击弹出输入框查看/修改完整正文。
              onDoubleTap: item.canEdit && widget.onEditQueued != null
                  ? () => _editQueued(item)
                  : null,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [
                  Container(
                    key: Key('queued-text-${item.entryId}'),
                    constraints: const BoxConstraints(maxHeight: 3 * 1.4 * 12),
                    padding: const EdgeInsets.symmetric(horizontal: 2, vertical: 1),
                    child: SingleChildScrollView(
                      child: Text(
                        '${item.position}. ${item.text.isEmpty ? t('queuedMessageFallback') : item.text}',
                        style: const TextStyle(
                          color: Color(0xFF31465b),
                          fontSize: 12,
                          height: 1.4,
                        ),
                      ),
                    ),
                  ),
                  // 处于失败重试中的条目（不是单纯排队）：一行弱提示说明为什么
                  // 不动。和 web 端同一份服务端数据（attempts/lastError），
                  // 没有这行时「工作区恢复失败」这类错误完全看不见。
                  if (item.isRetrying)
                    Padding(
                      key: Key('queued-retry-${item.entryId}'),
                      padding: const EdgeInsets.only(left: 2, top: 2, right: 2),
                      child: Text(
                        t('queueRetrying', {
                          'n': '${item.attempts}',
                          'error': item.lastError!,
                        }),
                        maxLines: 2,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          color: Color(0xFF8a6116),
                          fontSize: 11,
                          height: 1.4,
                        ),
                      ),
                    ),
                ],
              ),
            ),
          ),
          // 插队优先的那条已经在等着抢占执行槽，按钮换成不可点的状态标记，
          // 避免用户重复触发一次中断。
          if (item.priority)
            Padding(
              key: Key('queued-running-${item.entryId}'),
              padding: const EdgeInsets.only(left: 6),
              child: Text(
                t('queuedMessageRunning'),
                style: const TextStyle(color: Color(0xFFa85a25), fontSize: 11),
              ),
            )
          else if (item.canInsert && widget.onInsertQueued != null)
            IconButton(
              key: Key('insert-queued-${item.entryId}'),
              tooltip: t('insertQueuedMessage'),
              visualDensity: VisualDensity.compact,
              iconSize: 17,
              color: const Color(0xFFa85a25),
              onPressed: _busy || !widget.enabled
                  ? null
                  : () => _run(() => widget.onInsertQueued!(item.entryId)),
              icon: const Icon(Icons.bolt_rounded),
            ),
          if (item.canCancel)
            IconButton(
              key: Key('cancel-queued-${item.entryId}'),
              tooltip: t('cancelQueuedMessage'),
              visualDensity: VisualDensity.compact,
              iconSize: 17,
              color: const Color(0xFFc0392b),
              onPressed: _busy || !widget.enabled
                  ? null
                  : () => _run(() => widget.onCancelQueued(item.entryId)),
              icon: const Icon(Icons.close_rounded),
            ),
        ],
      ),
    );
  }
}

class _QueueActionButton extends StatelessWidget {
  final String label;
  final VoidCallback? onPressed;
  final bool danger;

  const _QueueActionButton({
    super.key,
    required this.label,
    required this.onPressed,
    this.danger = false,
  });

  @override
  Widget build(BuildContext context) => OutlinedButton(
    onPressed: onPressed,
    style: OutlinedButton.styleFrom(
      visualDensity: VisualDensity.compact,
      minimumSize: const Size(0, 32),
      foregroundColor: danger
          ? const Color(0xFFc0392b)
          : const Color(0xFF31465b),
      side: BorderSide(
        color: danger ? const Color(0xFFb64e43) : const Color(0xFFccdbea),
      ),
    ),
    child: Text(label),
  );
}

class ChatRuntimeNoticePanel extends StatelessWidget {
  final ApiErrorPolicyState? apiError;
  // GLM/Codex window bar and the DeepSeek balance bar arrive already resolved
  // from the server render — the panel paints them verbatim.
  final VendorQuotaView? limit;
  final VendorQuotaView? balance;
  final VoidCallback? onLimitTap;
  final VoidCallback? onBalanceTap;
  // Vendor bars gated on the provider baseUrl (ark/kimi), each tappable
  // like its web counterpart (install / auth / login / refetch). Zhipu has no
  // slot: its windows come through `limit` via the Provider balance query.
  final VendorQuotaView? arkUsage;
  final VendorQuotaView? kimiUsage;
  final VendorQuotaView? claudeUsage;
  final VendorQuotaView? qoderUsage;
  final VendorQuotaView? opencodeUsage;
  final VendorQuotaView? agyUsage;
  final VendorQuotaView? codexUsage;
  final VoidCallback? onClaudeQuotaTap;
  final VoidCallback? onQoderQuotaTap;
  final VoidCallback? onOpenCodeQuotaTap;
  final VoidCallback? onAgyQuotaTap;
  final VoidCallback? onCodexQuotaTap;
  final VoidCallback? onArkQuotaTap;
  final VoidCallback? onKimiQuotaTap;
  final VoidCallback? onRetry;

  const ChatRuntimeNoticePanel({
    super.key,
    this.apiError,
    this.limit,
    this.balance,
    this.onLimitTap,
    this.onBalanceTap,
    this.arkUsage,
    this.kimiUsage,
    this.claudeUsage,
    this.qoderUsage,
    this.opencodeUsage,
    this.agyUsage,
    this.codexUsage,
    this.onClaudeQuotaTap,
    this.onQoderQuotaTap,
    this.onOpenCodeQuotaTap,
    this.onAgyQuotaTap,
    this.onCodexQuotaTap,
    this.onArkQuotaTap,
    this.onKimiQuotaTap,
    this.onRetry,
  });

  @override
  Widget build(BuildContext context) {
    if (apiError == null &&
        limit == null &&
        balance == null &&
        arkUsage == null &&
        kimiUsage == null &&
        claudeUsage == null &&
        qoderUsage == null &&
        opencodeUsage == null &&
        agyUsage == null &&
        codexUsage == null) {
      return const SizedBox.shrink();
    }
    return Container(
      key: const Key('chat-runtime-notice-panel'),
      width: double.infinity,
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
      decoration: const BoxDecoration(
        color: Color(0xFFf4f8fd),
        border: Border(bottom: BorderSide(color: Color(0xFFdce6f1))),
      ),
      // Slot order matches the web chat.html bar row: opencode, qoder, codex,
      // claude-rate-limit (subscription or routed window), balance, ark,
      // kimi — then the api-error row the web shows in the same panel.
      child: Wrap(
        spacing: 10,
        runSpacing: 6,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          if (agyUsage != null)
            _quotaBarView(agyUsage!, onTap: onAgyQuotaTap, key: const Key('agy-quota-bar')),
          if (opencodeUsage != null)
            _quotaBarView(
              opencodeUsage!,
              onTap: onOpenCodeQuotaTap,
              key: const Key('opencode-quota-bar'),
            ),
          if (qoderUsage != null)
            _quotaBarView(
              qoderUsage!,
              onTap: onQoderQuotaTap,
              key: const Key('qoder-quota-bar'),
            ),
          if (codexUsage != null)
            _quotaBarView(
              codexUsage!,
              onTap: onCodexQuotaTap,
              key: const Key('codex-quota-bar'),
            ),
          if (claudeUsage != null)
            _claudeUsageView(claudeUsage!, onTap: onClaudeQuotaTap),
          if (limit != null)
            _quotaBarView(
              limit!,
              onTap: onLimitTap,
              key: const Key('provider-limit-bar'),
            ),
          if (balance != null)
            _quotaBarView(
              balance!,
              onTap: onBalanceTap,
              key: const Key('provider-balance-bar'),
            ),
          if (arkUsage != null)
            _quotaBarView(
              arkUsage!,
              onTap: onArkQuotaTap,
              key: const Key('ark-quota-bar'),
            ),
          if (kimiUsage != null)
            _quotaBarView(
              kimiUsage!,
              onTap: onKimiQuotaTap,
              key: const Key('kimi-quota-bar'),
            ),
          if (apiError != null) _errorView(apiError!),
          if (apiError?.canManualRetry == true && onRetry != null)
            OutlinedButton.icon(
              key: const Key('api-error-manual-retry'),
              onPressed: onRetry,
              style: OutlinedButton.styleFrom(
                visualDensity: VisualDensity.compact,
                foregroundColor: const Color(0xFFb64e43),
                side: const BorderSide(color: Color(0xFFb64e43)),
              ),
              icon: const Icon(Icons.refresh_rounded, size: 16),
              label: Text(t('retryTask')),
            ),
        ],
      ),
    );
  }

  /// Claude subscription limit bar — merged 5h + weekly/monthly windows (or an
  /// idle / actionable placeholder). Tapping refreshes the usage scrape, or
  /// opens the login window when the scrape reports no session.
  Widget _claudeUsageView(VendorQuotaView v, {VoidCallback? onTap}) =>
      _quotaBarView(v, onTap: onTap, key: const Key('claude-quota-bar'));

  /// A tappable quota bar: tapping refreshes, or opens the login window when
  /// the underlying scrape reports no session. Shared by the Claude, Qoder,
  /// OpenCode and Codex subscription bars (web: `quotaBarClick`).
  Widget _quotaBarView(VendorQuotaView v, {VoidCallback? onTap, Key? key}) {
    final chip = Semantics(
      label: v.tooltip.isNotEmpty ? '${v.text}\n${v.tooltip}' : v.text,
      button: onTap != null,
      child: Text(
        v.text,
        style: TextStyle(color: Color(v.color), fontSize: 11),
      ),
    );
    if (onTap == null) return chip;
    return InkWell(
      key: key,
      onTap: onTap,
      borderRadius: BorderRadius.circular(4),
      child: chip,
    );
  }

  Widget _errorView(ApiErrorPolicyState value) {
    // `message` carries the server-sanitized root cause and the policy action.
    // Falling back to the generic action used to hide DNS/TLS/socket failures.
    final retry = value.message.isNotEmpty
        ? value.message
        : value.rootCause.isNotEmpty
        ? '根因：${value.rootCause}'
        : value.isRetryScheduled
        ? t('serverRetryScheduled')
        : value.userAction;
    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 520),
      child: Text(
        '${value.provider} · ${value.category}'
        '${value.httpStatus == null ? '' : ' · HTTP ${value.httpStatus}'}'
        '${retry.isEmpty ? '' : ' · $retry'}',
        style: TextStyle(
          color: value.isRetryScheduled
              ? const Color(0xFFa85a25)
              : const Color(0xFFb64e43),
          fontSize: 11,
          height: 1.35,
        ),
      ),
    );
  }
}

/// Compact two-way dispatch history dock. It is mounted in ChatView's Stack,
/// so the default collapsed FAB consumes no composer height. Expanding shows
/// at most five rows, with live operations first and recent terminal records
/// filling any remaining slots. The DTO never includes prompt text.
class DispatchQueuePanel extends StatefulWidget {
  final List<DispatchQueueEntry> entries;
  final String Function(String sessionId) resolveName;
  final Future<void> Function()? onRefresh;
  final ValueChanged<DispatchQueueEntry>? onOpenSession;
  final ValueChanged<bool>? onExpandedChanged;
  final bool initiallyExpanded;

  static const int maxRows = 5;

  const DispatchQueuePanel({
    super.key,
    required this.entries,
    required this.resolveName,
    this.onRefresh,
    this.onOpenSession,
    this.onExpandedChanged,
    this.initiallyExpanded = false,
  });

  @override
  State<DispatchQueuePanel> createState() => _DispatchQueuePanelState();
}

class _DispatchQueuePanelState extends State<DispatchQueuePanel> {
  late bool _expanded;

  @override
  void initState() {
    super.initState();
    _expanded = widget.initiallyExpanded;
  }

  @override
  void didUpdateWidget(covariant DispatchQueuePanel oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.initiallyExpanded != widget.initiallyExpanded) {
      _expanded = widget.initiallyExpanded;
    }
  }

  void _setExpanded(bool value) {
    if (_expanded == value) return;
    setState(() => _expanded = value);
    widget.onExpandedChanged?.call(value);
  }

  String _modeLabel(String? mode) {
    switch (mode) {
      case 'sync':
        return t('dispatchModeSync');
      case 'async':
        return t('dispatchModeAsync');
      case 'one_way':
        return t('dispatchModeOneWay');
      default:
        return '';
    }
  }

  String _stateLabel(DispatchQueueEntry e) {
    if (e.terminal) {
      switch (e.status) {
        case 'completed':
          return t('dispatchStateCompleted');
        case 'failed':
          return t('dispatchStateFailed');
        case 'interrupted':
          return t('dispatchStateInterrupted');
        case 'cancelled':
          return t('dispatchStateCancelled');
      }
    }
    switch (e.queueState) {
      case 'queued':
        final pos = e.queuePosition;
        if (pos == null) return t('dispatchStateQueuedNoPos');
        final len = e.queueLength;
        return (len != null && len > 1)
            ? t('dispatchStateQueuedLen', {'pos': '$pos', 'len': '$len'})
            : t('dispatchStateQueued', {'pos': '$pos'});
      case 'started':
      case 'running':
        return t('dispatchStateRunning');
      default:
        return t('dispatchStateUnknown');
    }
  }

  @override
  Widget build(BuildContext context) {
    if (widget.entries.isEmpty) return const SizedBox.shrink();
    final activeCount = widget.entries.where((entry) => !entry.terminal).length;
    if (!_expanded) {
      return Semantics(
        button: true,
        label: t('dispatchQueueExpand'),
        child: Material(
          key: const Key('dispatch-queue-fab'),
          color: const Color(0xFF1267b5),
          shape: const CircleBorder(side: BorderSide(color: Color(0xFF1267b5))),
          elevation: 8,
          child: InkWell(
            customBorder: const CircleBorder(),
            onTap: () => _setExpanded(true),
            child: SizedBox(
              width: 46,
              height: 46,
              child: Stack(
                clipBehavior: Clip.none,
                children: [
                  const Center(
                    child: Icon(
                      Icons.swap_vert_rounded,
                      size: 22,
                      color: Colors.white,
                    ),
                  ),
                  if (activeCount > 0)
                    Positioned(
                      key: const Key('dispatch-active-badge'),
                      right: -4,
                      top: -5,
                      child: Container(
                        constraints: const BoxConstraints(minWidth: 19),
                        height: 19,
                        padding: const EdgeInsets.symmetric(horizontal: 4),
                        alignment: Alignment.center,
                        decoration: BoxDecoration(
                          color: const Color(0xFFc0392b),
                          borderRadius: BorderRadius.circular(10),
                          border: Border.all(color: const Color(0xFFffffff)),
                        ),
                        child: Text(
                          activeCount > 99 ? '99+' : '$activeCount',
                          style: const TextStyle(
                            color: Colors.white,
                            fontSize: 10,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      ),
                    ),
                ],
              ),
            ),
          ),
        ),
      );
    }

    final shown = widget.entries
        .take(DispatchQueuePanel.maxRows)
        .toList(growable: false);
    final rest = widget.entries.length - shown.length;
    final viewportWidth = MediaQuery.sizeOf(context).width;
    final panelWidth = viewportWidth > 388 ? 360.0 : viewportWidth - 28;
    return Container(
      key: const Key('dispatch-queue-panel'),
      width: panelWidth,
      padding: const EdgeInsets.fromLTRB(10, 8, 8, 8),
      decoration: BoxDecoration(
        color: const Color(0xFFf8fbff),
        border: Border.all(color: const Color(0xFFeaf4ff)),
        borderRadius: BorderRadius.circular(10),
      ),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              const Icon(
                Icons.swap_vert_rounded,
                size: 15,
                color: Color(0xFF1267b5),
              ),
              const SizedBox(width: 6),
              Expanded(
                child: Text(
                  t('dispatchRecentTitle', {'n': '${widget.entries.length}'}),
                  style: const TextStyle(
                    color: Color(0xFF1267b5),
                    fontSize: 12,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              if (widget.onRefresh != null)
                IconButton(
                  onPressed: () => widget.onRefresh!(),
                  icon: const Icon(Icons.refresh_rounded, size: 15),
                  tooltip: t('dispatchQueueRefresh'),
                  visualDensity: VisualDensity.compact,
                  padding: EdgeInsets.zero,
                  constraints: const BoxConstraints(
                    minWidth: 28,
                    minHeight: 28,
                  ),
                  color: const Color(0xFF6f8096),
                ),
              IconButton(
                onPressed: () => _setExpanded(false),
                icon: const Icon(Icons.remove_rounded, size: 17),
                tooltip: t('dispatchQueueCollapse'),
                visualDensity: VisualDensity.compact,
                padding: EdgeInsets.zero,
                constraints: const BoxConstraints(minWidth: 28, minHeight: 28),
                color: const Color(0xFF6f8096),
              ),
            ],
          ),
          const SizedBox(height: 4),
          for (final e in shown)
            _DispatchRow(
              entry: e,
              modeLabel: _modeLabel(e.mode),
              stateLabel: _stateLabel(e),
              resolveName: widget.resolveName,
              onOpenSession: widget.onOpenSession,
            ),
          if (rest > 0)
            Padding(
              padding: const EdgeInsets.only(top: 4),
              child: Text(
                t('dispatchQueueMore', {'n': '$rest'}),
                style: const TextStyle(color: Color(0xFF6f8096), fontSize: 11),
              ),
            ),
        ],
      ),
    );
  }
}

class _DispatchRow extends StatelessWidget {
  final DispatchQueueEntry entry;
  final String modeLabel;
  final String stateLabel;
  final String Function(String sessionId) resolveName;
  final ValueChanged<DispatchQueueEntry>? onOpenSession;

  const _DispatchRow({
    required this.entry,
    required this.modeLabel,
    required this.stateLabel,
    required this.resolveName,
    required this.onOpenSession,
  });

  Color get _stateColor {
    if (entry.terminal) {
      if (entry.status == 'completed') return const Color(0xFF1e8a55);
      if (entry.status == 'failed' || entry.status == 'interrupted') {
        return const Color(0xFFb64e43);
      }
      return const Color(0xFF6f8096);
    }
    if (entry.isQueued) return const Color(0xFFa85a25);
    if (entry.queueState == 'started' || entry.queueState == 'running') {
      return const Color(0xFF1e8a55);
    }
    return const Color(0xFF6f8096);
  }

  @override
  Widget build(BuildContext context) {
    final incoming = entry.relation == 'target';
    final rawName = entry.counterpartId;
    // 名字三级回落，与 web 的 displayName() 一字对齐：注册表里查到的名字优先；
    // 查不到（任务板专属 worker 不在 /api/sessions 里，resolveName 只会把 id 原样
    // 还回来）就用投影随身带的 targetLabel；都没有才显示裸 id。
    final resolved = rawName.isEmpty ? '' : resolveName(rawName);
    final projected = rawName.isNotEmpty && rawName == entry.targetSessionId
        ? (entry.targetLabel ?? '')
        : '';
    final name = rawName.isEmpty
        ? t('dispatchUnknownSession')
        : (resolved == rawName && projected.isNotEmpty ? projected : resolved);
    final dirText = incoming
        ? t('dispatchDirIn', {'name': name})
        : t('dispatchDirOut', {'name': name});
    final navigationId = entry.navigationSessionId;
    final row = InkWell(
      key: Key('dispatch-row-${entry.operationId}'),
      onTap: navigationId.isEmpty || onOpenSession == null
          ? null
          : () => onOpenSession!(entry),
      borderRadius: BorderRadius.circular(6),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 3, vertical: 5),
        child: Row(
          children: [
            Icon(
              incoming ? Icons.south_west_rounded : Icons.north_east_rounded,
              size: 14,
              color: incoming
                  ? const Color(0xFF6d4fd1)
                  : const Color(0xFF1267b5),
            ),
            const SizedBox(width: 5),
            Expanded(
              child: Text(
                modeLabel.isEmpty ? dirText : '$dirText · $modeLabel',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(color: Color(0xFF233249), fontSize: 12),
              ),
            ),
            const SizedBox(width: 6),
            Text(
              stateLabel,
              style: TextStyle(color: _stateColor, fontSize: 11),
            ),
            if (navigationId.isNotEmpty && onOpenSession != null) ...[
              const SizedBox(width: 3),
              const Icon(
                Icons.chevron_right_rounded,
                size: 15,
                color: Color(0xFF6f8096),
              ),
            ],
          ],
        ),
      ),
    );
    // 任务绑定对端的悬停提示：解释这个 worker 为什么不在会话列表里、它属于哪个
    // 任务（web 的 dispatchTaskBoundHint）。只在真的点开的是那个目标会话时才给。
    final boundTask = entry.targetTaskBoundTaskId ?? '';
    if (boundTask.isEmpty ||
        navigationId.isEmpty ||
        navigationId != entry.targetSessionId) {
      return row;
    }
    return Tooltip(
      message: t('dispatchTaskBoundHint', {'task': boundTask}),
      child: row,
    );
  }
}
