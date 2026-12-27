// 会话状态展示 helper（cli 品牌色 / 工作台状态色与标签 / 运行时长 / classify 徽章）。
// 自 main_shell.dart 抽出，供 main_shell / session_card 等 widget 共用。

import 'package:flutter/material.dart';

import '../i18n.dart';
import '../models/message.dart';
import '../services/workspace_service.dart';
import 'format.dart';
import 'manual_order.dart';
import 'status_presentation.dart';

// formatRunDuration 现在住在 utils/format.dart（全站唯一一份时长格式），这里只把
// 名字转出去：本文件的老调用方（含 app/test/i18n_test.dart）不必改 import。
export 'format.dart' show formatRunDuration;


/// Prefix a task text with its stable short-code handle: `#CODE · text`.
/// The code (derived server-side from the taskId) stays put while the title
/// evolves, giving a persistent way to refer back to a task. Returns the text
/// unchanged when there is no code (task not yet attributed).
String withTaskCode(String? code, String text) {
  final c = (code ?? '').trim();
  if (c.isEmpty) return text;
  return '#$c · $text';
}

/// Brand color for a session's CLI. One table (app/lib/utils/cli_display.dart,
/// mirrored from the server's src/cli/cli-capability.js DISPLAY) — this was a
/// second switch over the same eleven CLIs.
Color cliBrandColor(SessionCli cli) => cli.color;

// Workspace status board: 一律走中心 registry（utils/status_presentation.dart），
// 本文件不再自带状态色表/图标表——那正是 error 会话在卡片上只有一个灰点、没有
// 错误图标的成因。
StatusSpec wbStatusSpec(String? status) =>
    statusSpecOf(StatusDomain.session, status);

Color wbStatusColor(String? status) => wbStatusSpec(status).color;

String wbStatusLabel(String? status) => wbStatusSpec(status).label;

/// 状态图标：颜色之外必须还有一个非颜色通道（WCAG 1.4.1），异常处必为 ✖。
String wbStatusIcon(String? status) => wbStatusSpec(status).icon;

/// classify 字母的专用文案（比通用状态名更具体：「等待用户」而非「等待中」）。
/// 图标与色彩仍取自 registry，保证与其它展示面同源。返回 null 表示尚无判定，
/// 徽章直接隐藏。
///   D=succeeded · W=wait-user · B=wait-bg · E=api-error · P=processing
/// Legacy C 保留仅为渲染历史记录；它不得暗示客户端自行续跑。
const Map<String, String> _classifyLabelKey = {
  'D': 'classifySucceeded',
  'C': 'classifyContinuing',
  'W': 'classifyWaitingUser',
  'B': 'classifyWaitingBackground',
  'E': 'classifyApiError',
  'P': 'classifyProcessing',
};

({Color color, String label, String emoji})? classifyBadge(String? s) {
  final key = (s ?? '').trim().toUpperCase();
  final labelKey = _classifyLabelKey[key];
  if (labelKey == null) return null;
  final spec = statusPresentation[classifyStatusOf(key)]!;
  return (color: spec.color, label: t(labelKey), emoji: spec.icon);
}

// ── 分类结果的「对外文案」 ──────────────────────────────────────────────────
//
// 一条分类结果在系统通知、聊天条、语音播报里说的必须是同一句话。此前这份文案
// 在 chat_provider（一个 switch）、session_manager（三元表达式）和
// voice_call_service（两句写死的收尾语）里各写了一遍，同一个 B 在通知里说
// 「等待后台」、在分类条上说「后台等待」。
//
// 这张表是 App 侧的唯一来源。同一个字母的表在三处，由
// tests/test-notification-copy.js 钉住：
//   · 服务端推送标题  src/push/notification-copy.js
//   · Web             public/shared/notification-copy.js
//   · App（本文件）    wordKey / voiceKey 指向 i18n 词典里的同一批 key
class ClassifyNotificationCopy {
  const ClassifyNotificationCopy({
    required this.letter,
    required this.type,
    required this.wordKey,
    required this.labelKey,
    required this.voiceKey,
    required this.ding,
    required this.background,
  });

  /// 规范化的分类字母（未知/空一律落到 W）。
  final String letter;

  /// 推送/通知的种类：succeeded | waiting | error（null = 无可播报）。
  final String? type;

  /// 通知标题里那半句话的词典 key。
  final String wordKey;

  /// 分类条 / 徽章上的短标签 key（比 wordKey 更短、更少动作含义）。
  final String labelKey;

  /// 播报句子的词典 key（null = 这一档无可播报，如 C/P）。
  final String? voiceKey;

  /// 提示音/本地通知的桶：succeeded | waiting | error（null = 不响）。
  final String? ding;

  /// 是否在等后台任务（B）：够用来区分「等你操作」和「你不用管」。
  final bool background;
}

/// 字母 → 文案。C 已退役（服务端解析时折成 W），保留仅为了历史记录照样能渲染。
const Map<String, ClassifyNotificationCopy> _classifyCopy = {
  'D': ClassifyNotificationCopy(
    letter: 'D', type: 'succeeded', wordKey: 'classifySucceeded',
    labelKey: 'classifySucceeded', voiceKey: 'voiceExecutionSucceeded',
    ding: 'succeeded', background: false,
  ),
  // C 已退役：服务端解析时折成 W。历史记录里存着的 C 说的话跟 W 一样，但既不
  // 播报也不响铃；短标签仍用「继续中」，因为它确实是在跑而不是在等人。
  'C': ClassifyNotificationCopy(
    letter: 'C', type: 'waiting', wordKey: 'waitingAction',
    labelKey: 'classifyContinuing', voiceKey: null,
    ding: null, background: false,
  ),
  'W': ClassifyNotificationCopy(
    letter: 'W', type: 'waiting', wordKey: 'waitingAction',
    labelKey: 'classifyWaitingUser', voiceKey: 'voiceWaitingAction',
    ding: 'waiting', background: false,
  ),
  // B 与 W 的 push type 都是 waiting，说的却不是一回事：B 没什么在等用户。
  'B': ClassifyNotificationCopy(
    letter: 'B', type: 'waiting', wordKey: 'classifyWaitingBackground',
    labelKey: 'classifyWaitingBackground', voiceKey: 'voiceWaitingBackground',
    ding: 'waiting', background: true,
  ),
  'E': ClassifyNotificationCopy(
    letter: 'E', type: 'error', wordKey: 'errorOccurred',
    labelKey: 'classifyApiError', voiceKey: 'voiceApiInterrupted',
    ding: 'error', background: false,
  ),
  'P': ClassifyNotificationCopy(
    letter: 'P', type: null, wordKey: 'classifyProcessing',
    labelKey: 'classifyProcessing', voiceKey: null,
    ding: null, background: false,
  ),
};

/// 推送种类 / 旧服务端的粗粒度 state → 字母。
const Map<String, String> _letterOfNotificationType = {
  'succeeded': 'D', 'completed': 'D', 'waiting': 'W',
  'waiting_background': 'B', 'error': 'E', 'running': 'P',
};

/// 分类字母（或粗粒度的 succeeded/waiting/error）→ 对外文案。
/// 认不出的字母按 W 兜底（与 vocab 的 classifyDisplay 一致：绝不说成成功），
/// 认不出的词按 succeeded 兜底（旧服务端的粗粒度 state 老规矩）。
ClassifyNotificationCopy classifyNotificationCopy(String? spec) {
  final raw = (spec ?? '').trim();
  final letter = _letterOfNotificationType[raw.toLowerCase()];
  return _classifyCopy[raw.toUpperCase()] ?? _classifyCopy[letter] ?? _classifyCopy['W']!;
}

/// 通知标题里那半句话（"MultiCC · 会话: 等待操作" 的后半句）。
///
/// [goalState] 是 D 的子状态（achieved/interact，服务端只在终局成功那一帧
/// 带上）：有它时标题说更细的那句（达成目标 / 需要交互，与服务端推送标题、
/// Air 任务行同词），认不出的值退回原词——子状态从不自己发明措辞。
String classifyNotificationWord(String? spec, [String? goalState]) {
  final copy = classifyNotificationCopy(spec);
  if (copy.letter == 'D' && goalState != null) {
    final subKey = goalStateLabelKeys[goalState];
    if (subKey != null) return t(subKey);
  }
  return t(copy.wordKey);
}

/// 播报句子；这一档无可播报（C/P）时返回空串。
String classifyNotificationVoice(String? spec) {
  final key = classifyNotificationCopy(spec).voiceKey;
  return key == null ? '' : t(key);
}

/// 「判定已暂停」 pill: the caveat that goes next to a judgement the classifier
/// can no longer revise. Shared so the chat bar, the fleet cards and the
/// dashboard all say it the same way.
///
/// Deliberately outline-only and grey: this is not a state of the *session*, it
/// is a caveat about the label beside it. Tinting it red/amber would read as an
/// error of its own — the very confusion it exists to prevent.
Widget verdictStaleChip() {
  return Container(
    padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
    decoration: BoxDecoration(
      border: Border.all(color: const Color(0xFFa0aec0)),
      borderRadius: BorderRadius.circular(4),
    ),
    child: Text(
      '⏸ ${t('auxVerdictPaused')}',
      style: const TextStyle(
        color: Color(0xFF6f8096),
        fontSize: 9.5,
        fontWeight: FontWeight.w700,
      ),
    ),
  );
}

/// A small classify-state pill. Shows the state emoji (+ optional label) tinted
/// by state, with the current task goal as a tooltip. Empty widget when the
/// session has no classify verdict.
///
/// A verdict Aux can no longer revise is marked, not hidden: [SessionStatus]
/// carries the classifier's health, and when it is down the pill keeps its state
/// color (the last thing it said is still the best description we have) but
/// gains [verdictStaleChip] and a tooltip that says why — otherwise a two-day-old
/// goal reads as a live judgement, which is exactly the question this answers.
Widget classifyChip(SessionStatus? live, {bool showLabel = true}) {
  final b = classifyBadge(live?.classifyState);
  if (b == null) return const SizedBox.shrink();
  final goal = live?.goal;
  final chip = Container(
    padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
    decoration: BoxDecoration(
      color: b.color.withValues(alpha: 0.15),
      border: Border.all(color: b.color.withValues(alpha: 0.4)),
      borderRadius: BorderRadius.circular(4),
    ),
    child: Text(
      showLabel ? '${b.emoji} ${b.label}' : b.emoji,
      style: TextStyle(
        color: b.color,
        fontSize: 9.5,
        fontWeight: FontWeight.w700,
      ),
    ),
  );
  final stale = live?.auxUnhealthy == true;
  final badge = stale
      ? Row(
          mainAxisSize: MainAxisSize.min,
          children: [chip, const SizedBox(width: 4), verdictStaleChip()],
        )
      : chip;
  final tip = [
    if (goal != null && goal.isNotEmpty) goal,
    if (stale) t('auxVerdictPausedHint'),
  ].join('\n');
  return tip.isEmpty ? badge : Tooltip(message: tip, child: badge);
}

/// Transport-level liveness → tint/label/emoji (mirrors classifyBadge but for
/// the working/idle/stalled verdict from GET /api/sessions/:id/liveness).
/// A null state hides the badge.
({Color color, String label, String emoji})? livenessBadge(String? state) {
  switch (state) {
    case 'working':
      return (
        color: const Color(0xFF2ba67a),
        label: t('livenessWorking'),
        emoji: '🟢',
      );
    case 'idle':
      return (
        color: const Color(0xFFa85a25),
        label: t('livenessIdle'),
        emoji: '🟡',
      );
    case 'stalled':
      return (
        color: const Color(0xFFb64e43),
        label: t('livenessStalled'),
        emoji: '🔴',
      );
    case 'unknown':
      return (
        color: const Color(0xFF6f8096),
        label: t('livenessUnknown'),
        emoji: '⚪',
      );
    default:
      return null;
  }
}

/// 回合进行中的细分阶段（服务端 liveness 的 `stage`，来自各 CLI 统一的
/// turn-timeline）：request 请求已发出尚无回包 / thinking 推理流 / output
/// 回答或工具参数流 / tool 工具执行。只对 working 生效；没有 stage 时退回
/// 代理的 `proxyPhase == 'request'`（直连/代理会话没有 timeline 的情形），
/// 再没有就保持原来的「产出中」。
///
/// 不支持逐帧流式的 CLI（codex 系只在 item.completed 才吐推理）在 request
/// 段里可能其实是在想，服务端用 `stagePrecise=false` 标出来，这里就写成
/// 「请求/思考中」，不去声称一定是纯网络等待。
({Color color, String label, String emoji}) livenessStageBadge(
  Map<String, dynamic>? verdict,
) {
  final working = livenessBadge('working')!;
  var stage = verdict?['stage'] as String?;
  if (stage == null && verdict?['proxyPhase'] == 'request') stage = 'request';
  final precise = verdict?['stagePrecise'] != false;
  switch (stage) {
    case 'request':
      return (
        color: working.color,
        label: t(
          precise ? 'livenessRequesting' : 'livenessRequestingOrThinking',
        ),
        emoji: working.emoji,
      );
    case 'thinking':
      return (
        color: working.color,
        label: t('livenessThinking'),
        emoji: working.emoji,
      );
    case 'tool':
      return (
        color: working.color,
        label: t('livenessToolRunning'),
        emoji: working.emoji,
      );
    default:
      return working;
  }
}

/// Chat-page policy for [livenessChip]: only working (a turn is running) and
/// stalled (stuck) are worth showing. idle and unknown are the resting states,
/// so the chat screen renders no chip for them at all.
///
/// "Line" here means the status strip under the header, not a row of its own:
/// when the classifier bar is present the chip takes that bar's state slot
/// (「目标 · 请求/思考中 · 8s · ✕ 取消」), so a running turn costs zero extra
/// height instead of stacking two strips that both say "it is running".
bool chatLivenessDeservesLine(String? state) =>
    state == 'working' || state == 'stalled';

/// 分类条右侧两个动作药丸的显隐规则，对齐 web 的
/// `can-mark-done = (state|P)==='W'` / `can-cancel-task = isStreaming && (state|P)==='P'`
/// （public/chat-live-ui.js）。
///
/// W（等待用户）给的是「✓ 执行成功」——一轮跑完了、在等人，用户可以替它收尾；
/// P（处理中）仅在真有在途回合（[isStreaming] == true）时给「✕ 取消」——
/// classifyState 是异步语义读数，在 assessing、Aux 故障或调度恢复前可能停留在
/// P，但此时并无可中止的在途回合，绝不能露出指向历史 turnId 的假取消按钮。
/// 其余状态（D 完成 / E 出错 / B 后台等待 / C 历史续跑）两个按钮都不给。
({bool canMarkDone, bool canCancelTask}) classifyBarActions(
  String? state, {
  bool isStreaming = false,
}) {
  final s = (state ?? '').trim().toUpperCase();
  final normalized = s.isEmpty ? 'P' : s;
  return (
    canMarkDone: normalized == 'W',
    canCancelTask: isStreaming && normalized == 'P',
  );
}

/// A small liveness pill for the chat status strip. `verdict` is the parsed
/// liveness JSON; a null/empty verdict renders nothing. Shows the silent
/// duration on a working/stalled turn so "stuck for 3m" reads at a glance.
Widget livenessChip(Map<String, dynamic>? verdict) {
  final state = verdict == null ? null : verdict['state'] as String?;
  final base = livenessBadge(state);
  if (base == null) return const SizedBox.shrink();
  final b = state == 'working' ? livenessStageBadge(verdict) : base;
  var label = b.label;
  final silentMs = (verdict?['silentMs'] as num?)?.toInt() ?? 0;
  if ((state == 'stalled' || state == 'working') && silentMs >= 5000) {
    final s = (silentMs / 1000).round();
    label += s >= 60 ? ' · ${s ~/ 60}m ${s % 60}s' : ' · ${s}s';
  }
  final reason = verdict?['reason'] as String?;
  final chip = Container(
    padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
    decoration: BoxDecoration(
      color: b.color.withValues(alpha: 0.15),
      border: Border.all(color: b.color.withValues(alpha: 0.4)),
      borderRadius: BorderRadius.circular(4),
    ),
    child: Text(
      '${b.emoji} $label',
      style: TextStyle(
        color: b.color,
        fontSize: 9.5,
        fontWeight: FontWeight.w700,
      ),
    ),
  );
  return (reason != null && reason.isNotEmpty)
      ? Tooltip(message: 'liveness: $state ($reason)', child: chip)
      : chip;
}

DateTime sessionLastInteractionAt(Session session, SessionStatus? live) {
  var best = session.createdAt;
  final saved = session.lastActivity;
  if (saved != null && saved.isAfter(best)) best = saved;
  final liveMs = live?.lastActivity ?? 0;
  if (liveMs > 0) {
    final liveAt = DateTime.fromMillisecondsSinceEpoch(liveMs);
    if (liveAt.isAfter(best)) best = liveAt;
  }
  return best;
}

/// fleet 内部会话列表的排序键：创建时间升序（先建的排前面），createdAt 相同时
/// 用 id 兜底。对齐 web 的 sortSessionsByCreation。
///
/// 刻意不看 lastActivity、更不看实时 [SessionStatus] —— 那两者每来一次流式回复
/// 就变，卡片会被不断抽到最前，列表跳来跳去。createdAt 写入后不再变化，顺序恒定。
/// id 兜底也不是锦上添花：Dart 的 [List.sort] 非稳定排序，比较器只要有并列，
/// 每 5s 一次的 dashboard 轮询就可能把并列项换位。
///
/// 已知与 web 的差异：服务端 DTO 允许 createdAt 为 null（[Session.fromJson] 此时
/// 兜底成 DateTime.now()，会排到组尾；web 的 sessionCreatedMs 兜底成 0，排到组
/// 首）。两侧各自稳定，只是落位不同。当前 151/151 条会话都带 createdAt，够不着；
/// 之所以不动 fromJson 的兜底，是因为 [sessionLastInteractionAt] 也读它，改成
/// 纪元 0 会让「最后活动」显示成几十年前。
int compareSessionsByCreation(Session a, Session b) {
  final byCreation = a.createdAt.compareTo(b.createdAt);
  return byCreation != 0 ? byCreation : a.id.compareTo(b.id);
}

/// 会话列表统一排序：commander（[Session.isCommander]）固定钉在最前、不参与其余
/// 会话的排序；其余会话保持调用方已排好的相对顺序。对齐 web 的
/// sortSessionsPinningCommander。Dart 的 List.sort 非稳定，故用「分区」而非
/// 比较器：commander 与非 commander 各自保留传入顺序再拼接。调用方可先按自己
/// 的规则（如最近交互时间）排好再传入。
List<Session> pinCommanderFirst(List<Session> sessions) {
  final commanders = sessions.where((s) => s.isCommander).toList();
  if (commanders.isEmpty) return sessions;
  final rest = sessions.where((s) => !s.isCommander).toList();
  return [...commanders, ...rest];
}

/// fleet 内部会话列表的最终顺序：先按创建时间升序，叠上用户拖出来的手动顺序
/// [manualOrder]，最后把 commander 钉到最前。
///
/// 三步的次序不是随意的，且与 web 的 renderDirSessionGroups 一字对齐：创建时间是
/// **默认**顺序（用户没拖过的会话按它落位），手动顺序是叠在上面的覆盖层，
/// commander 钉首则是单独一趟——把它塞进比较器会让「commander 也能被拖」变成一句
/// 谎话，也会因为 Dart 的 [List.sort] 非稳定而在并列时抖动。
///
/// provider（[SessionManager.sessionsByKind]）与 widget（_SessionGroup）都走它，
/// 而不是各排各的——两处各写一遍比较器，就意味着改一处漏一处时无人报错。幂等，
/// 重复调用不会改变结果。
List<Session> orderFleetSessions(
  Iterable<Session> sessions, {
  List<String> manualOrder = const [],
}) {
  final byCreation = sessions.toList()..sort(compareSessionsByCreation);
  return pinCommanderFirst(
    applyManualOrder(byCreation, manualOrder, (s) => s.id),
  );
}

/// 把某个目录下的会话按 kind 分成 `{chat: [...], terminal: [...]}` 两组，各组
/// 内部走 [orderFleetSessions]。对齐 web 的 renderDirSessionGroups 分组方式：
/// 只按 kind 分，不再按 cli 分。缺 kind 的按 terminal 处理。
///
/// 抽成纯函数是为了能直接测：[SessionManager] 要连服务和轮询定时器才建得起来，
/// 测不到就等于「排序 helper 有测试、真正决定渲染顺序的调用点没有」。
///
/// [manualOrder] 是该目录下用户拖出来的顺序，**一份平铺的 id 列表**覆盖两个分组
/// ——一个会话只可能落在其中一组里，按组分开存反而要求客户端知道每个 id 属于哪
/// 一组才能写回，而组归属会随 kind 变化。web 也是这么存的（sessionOrder[dirId]），
/// 两侧共用同一份服务端数据，就必须共用这个形状。
Map<String, List<Session>> groupFleetSessionsByKind(
  Iterable<Session> sessions,
  String dirId, {
  List<String> manualOrder = const [],
}) {
  final chats = <Session>[];
  final terminals = <Session>[];
  for (final s in sessions) {
    if (s.dirId != dirId) continue;
    (s.isChat ? chats : terminals).add(s);
  }
  return {
    'chat': orderFleetSessions(chats, manualOrder: manualOrder),
    'terminal': orderFleetSessions(terminals, manualOrder: manualOrder),
  };
}

String formatRelativeTime(DateTime value, {DateTime? now}) {
  final diff = (now ?? DateTime.now()).difference(value);
  if (diff.isNegative || diff.inMinutes < 1) return t('justNow');
  if (diff.inHours < 1) {
    return t('minutesAgo', {'n': '${diff.inMinutes}'});
  }
  if (diff.inDays < 1) {
    return t('hoursAgo', {'n': '${diff.inHours}'});
  }
  return t('daysAgo', {'n': '${diff.inDays}'});
}

// ── 任务运行时长 ────────────────────────────────────────────────────────────
// 从用户发出消息（runStartedAt）算起任务执行了多久；进行中实时累加，终止/等待
// 时冻结到 runEndedAt。返回 null 表示无可用数据。
// 「还在跑吗」与「要不要转圈」是同一个判断，所以读 registry 的 spinner 位，而不
// 是再列一遍 thinking/editing/running 之类的别名。
bool isRunningStatus(String? s) => wbStatusSpec(s).spinner;

Duration? runDuration(SessionStatus? live) {
  if (live == null || live.runStartedAt <= 0) return null;
  final running = isRunningStatus(live.status) && live.runEndedAt <= 0;
  final end = running
      ? DateTime.now().millisecondsSinceEpoch
      : (live.runEndedAt > 0 ? live.runEndedAt : live.runStartedAt);
  final ms = end - live.runStartedAt;
  return Duration(milliseconds: ms < 0 ? 0 : ms);
}


// 运行时长短语（带 ⏱），无数据返回空串。
String runTimeText(SessionStatus? live) {
  final d = runDuration(live);
  return d == null ? '' : '⏱ ${formatRunDuration(d)}';
}
