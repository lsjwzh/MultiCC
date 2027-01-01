import 'dart:convert';

import 'package:flutter/material.dart' show Color;

import '../utils/cli_display.dart';
import 'role_tokens.dart';
import 'tool_input_view.dart';
import 'turn_progress.dart';
export 'turn_progress.dart';

enum MessageRole { user, assistant, system }

/// 系统注入消息的前缀 —— 服务端 `src/session/delivery.js` 的 SYSTEM_PREFIX。
/// 后台任务完成、延迟条件已到、内置任务已中断… 引擎把它们写成 role=user 的历史
/// 记录，但没人打过这些字：渲染成系统卡而不是用户气泡（见 widgets/message_bubble.dart）。
const String kSystemInjectPrefix = '🔇';

/// 无人值守（unattended mode）插入消息的固定标记 —— 契约 docs/unattended-mode.md
/// 的 Backend notes：Rust 内核 `UNATTENDED_TAG` 是同一串字面量，客户端只读硬编码。
/// 监督器插的消息是 `🔇[无人值守 Unattended] <instruction>`；UI-only 轨迹行
/// （role=system, kind=unattended_trace）的正文也以它开头。
const String kUnattendedTag = '[无人值守 Unattended]';

/// 无人值守标记拆出来的正文（🔇 与标记都已去掉）；不是无人值守行时返回 null。
///
/// 宽容解析：带不带 🔇 前缀都认 —— 监督器插的消息由投递层加 🔇，轨迹行通常
/// 不带。空正文返回空串（调用方据此决定画不画）。
String? parseUnattendedText(String? content) {
  var rest = (content ?? '').trimLeft();
  if (rest.startsWith(kSystemInjectPrefix)) {
    rest = rest.substring(kSystemInjectPrefix.length).trimLeft();
  }
  if (!rest.startsWith(kUnattendedTag)) return null;
  return rest.substring(kUnattendedTag.length).trim();
}

/// 持久化的 UI-only 判定轨迹（`kind: 'unattended_trace'`，role=system）→
/// 一条居中的静音系统行。宽容解析：认 `kind` / `traceKind`，也认「非 user 角色
/// 的正文以标记开头」（后端把轨迹存成 system 行）；role=user 的标记消息是监督器
/// 插话（「🤖 无人值守」卡片），不在这里转换。不是轨迹时返回 null。
ChatMessage? unattendedTraceMessage(Map<String, dynamic> json) {
  final kind = (json['kind'] ?? json['traceKind'] ?? '').toString();
  final explicit = kind == 'unattended_trace';
  final role = (json['role'] ?? '').toString();
  final text = parseUnattendedText(
    (json['content'] ?? json['text'] ?? json['message'] ?? '').toString(),
  );
  if (text == null || text.isEmpty) return null;
  if (!explicit && role == 'user') return null;
  final message = ChatMessage.fromHistory(
    json,
    role: MessageRole.system,
    content: text,
  );
  message.unattendedTrace = true;
  return message;
}

/// 一条只在本机出现的系统行（斜杠回显、WS 系统提示…）；正文带无人值守标记时
/// 落成轨迹行，历史/实时两条路径因此读同一张脸。
ChatMessage systemLineMessage(String text) {
  final trace = parseUnattendedText(text);
  final message = ChatMessage(
    role: MessageRole.system,
    content: trace ?? text,
  );
  message.unattendedTrace = trace != null;
  return message;
}

/// 一条注入消息拆出来的两半：标题（引擎写的【…】标签）和正文。
class SystemInjectParts {
  const SystemInjectParts(this.label, this.body);

  final String label;
  final String body;

  @override
  String toString() => 'SystemInjectParts($label, $body)';
}

/// 拆成「标题 + 正文」，与 Web 端 `public/chat-history-view.js` 的
/// `parseSystemInject` 同一规则（两端要读出同一张卡）。首行是【…】标签时它就是
/// 标题、其余是正文；引擎还有两种不带标签的单行注入（autoContinue 的「继续：…」、
/// bgCheck 的「[后台进程检查] …」），那整行当标题、正文留空，卡片就不画展开控件。
/// 不是注入消息（或只剩一个前缀）时返回 null。
SystemInjectParts? parseSystemInject(String? content) {
  final raw = (content ?? '').trimLeft();
  if (!raw.startsWith(kSystemInjectPrefix)) return null;
  final rest = raw.substring(kSystemInjectPrefix.length).trim();
  if (rest.isEmpty) return null;
  final labelled = RegExp(r'^【([^】\n]+)】[ \t]*\n?').firstMatch(rest);
  if (labelled != null) {
    return SystemInjectParts(
      labelled.group(1)!.trim(),
      rest.substring(labelled.group(0)!.length).trim(),
    );
  }
  final lineBreak = rest.indexOf('\n');
  if (lineBreak < 0) return SystemInjectParts(rest, '');
  return SystemInjectParts(
    rest.substring(0, lineBreak).trim(),
    rest.substring(lineBreak + 1).trim(),
  );
}

/// Token usage information for a message (mirrors Anthropic's usage shape)
class MessageUsage {
  final int inputTokens;
  final int outputTokens;
  final int cacheReadTokens;
  final int cacheCreationTokens;
  final bool estimated;
  final int? contextTokens;
  final int? contextWindow;

  /// Main-model tokens saved by offloading work to sub-roles (Task/Agent/Workflow).
  /// Not carried in the server `usage` payload — computed by the provider from
  /// the `role_token_stats` WS event and injected into the message after the
  /// result arrives. Null until injected; absent when the turn had no sub-role work.
  int? savedMainTokens;

  /// Main/sub-agent token split from the same `role_token_stats` event.
  /// Live-updated while a turn streams and re-attached to the final usage on
  /// result. History replay restores it from the message's persisted
  /// `roleUsage` (only turns with sub usage carry one).
  RoleTokenBreakdown? roleBreakdown;

  MessageUsage({
    this.inputTokens = 0,
    this.outputTokens = 0,
    this.cacheReadTokens = 0,
    this.cacheCreationTokens = 0,
    this.estimated = false,
    this.contextTokens,
    this.contextWindow,
    this.savedMainTokens,
    this.roleBreakdown,
  });

  int get total =>
      inputTokens + outputTokens + cacheReadTokens + cacheCreationTokens;
  bool get isEmpty => total == 0;

  /// Some replayed role splits only carry the estimate flag on the result.
  /// Keep the main role and its detail sheet consistent without changing sub roles.
  RoleTokenBreakdown? get displayBreakdown {
    final split = roleBreakdown;
    if (!estimated || split == null || split.main.estimated) return split;
    return RoleTokenBreakdown(
      main: RoleTokenBucket(
        inputTokens: split.main.inputTokens,
        outputTokens: split.main.outputTokens,
        estimated: true,
        cacheUnknown: true,
      ),
      sub: split.sub,
      mainByProvider: split.mainByProvider,
      subByProvider: split.subByProvider,
    );
  }

  /// The rows the usage line shows, same rule as the web: 主 is the role
  /// split's main bucket (or the plain usage when the split has none); 辅 only
  /// when the sub-agents ran on a separately configured model — otherwise their
  /// work is the main model's usage and folds into 主.
  ({RoleTokenBucket? main, RoleTokenBucket? sub}) get displayRoles {
    final split = displayBreakdown;
    var main = split?.main;
    if (main == null || main.isEmpty) {
      main = RoleTokenBucket(
        inputTokens: inputTokens,
        outputTokens: outputTokens,
        cacheRead: cacheReadTokens,
        cacheWrite: cacheCreationTokens,
        estimated: estimated,
        cacheUnknown: estimated,
      );
    }
    var sub = split?.sub;
    if (sub != null && sub.isEmpty) sub = null;
    if (sub != null && !split!.hasSeparateSubModel) {
      main = RoleTokenBucket(
        inputTokens: main.inputTokens + sub.inputTokens,
        outputTokens: main.outputTokens + sub.outputTokens,
        cacheRead: main.cacheRead + sub.cacheRead,
        cacheWrite: main.cacheWrite + sub.cacheWrite,
        estimated: main.estimated || sub.estimated,
        cacheUnknown: main.cacheUnknown || sub.cacheUnknown,
      );
      sub = null;
    }
    return (main: main.isEmpty ? null : main, sub: sub);
  }

  /// A history message's `usage` plus its persisted `roleUsage` split.
  static MessageUsage? fromHistory(Map<String, dynamic> message) {
    final raw = message['usage'];
    final role = message['roleUsage'];
    if (raw is! Map && role is! Map) return null;
    final usage = raw is Map
        ? MessageUsage.fromJson(Map<String, dynamic>.from(raw))
        : MessageUsage();
    usage.roleBreakdown = RoleTokenBreakdown.fromRole(role);
    return usage;
  }

  factory MessageUsage.fromJson(Map<String, dynamic> json) {
    return MessageUsage(
      estimated: isWeb2ApiEstimate(json),
      contextTokens: (json['context_tokens'] as num?)?.toInt(),
      contextWindow: (json['context_window'] as num?)?.toInt(),
      inputTokens: (json['input_tokens'] as num?)?.toInt() ?? 0,
      outputTokens: (json['output_tokens'] as num?)?.toInt() ?? 0,
      cacheReadTokens: (json['cache_read_input_tokens'] as num?)?.toInt() ?? 0,
      cacheCreationTokens:
          (json['cache_creation_input_tokens'] as num?)?.toInt() ?? 0,
    );
  }
}

/// 这条 assistant 消息是哪个模型产出的 —— 一段会话里可以换过多次线路/模型，
/// 逐条标注才好溯源。
///
/// 服务端在历史 JSON 与实时 `result` 事件里下发同名 `modelAttribution`：
/// `{cli, providerId, providerName, model}`。**四个键都可能缺**（服务端丢掉空值与
/// `_default_`），整个字段也可能不出现（老历史就是这样）—— 那种情况返回 null，
/// 整行不渲染，绝不抛。
/// One model stretch of a turn, from the server timeline: `request` (a model
/// request is in flight, nothing back yet), `thinking`, or `output`. Epoch ms
/// on the same clock as the tool stamps.
class TimelineSpan {
  final String kind;
  final int start;
  final int end;
  const TimelineSpan(this.kind, this.start, this.end);
  int get durationMs => end - start;
}

/// Server-stamped per-turn model timeline (every lane). [origin] is the turn
/// submit time, so the trajectory strip starts where the turn really started
/// instead of at the first tool. Mirrors `timeline` in src/chat/turn-timeline.js.
class TurnTimeline {
  static const kinds = ['request', 'thinking', 'output'];
  final int origin;
  final List<TimelineSpan> spans;
  const TurnTimeline(this.origin, this.spans);

  /// null when absent or malformed (legacy history); bad spans are dropped.
  static TurnTimeline? fromJson(dynamic raw) {
    if (raw is! Map || raw['origin'] is! num) return null;
    final spans = <TimelineSpan>[];
    final list = raw['spans'];
    if (list is List) {
      for (final item in list) {
        if (item is! Map) continue;
        final kind = item['k'];
        final s = item['s'];
        final e = item['e'];
        if (kind is! String || !kinds.contains(kind) || s is! num || e is! num || e < s) continue;
        spans.add(TimelineSpan(kind, s.toInt(), e.toInt()));
      }
    }
    return TurnTimeline((raw['origin'] as num).toInt(), spans);
  }
}

class ModelAttribution {
  final String? cli;
  final String? providerId;
  final String? providerName;
  final String? model;

  const ModelAttribution({
    this.cli,
    this.providerId,
    this.providerName,
    this.model,
  });

  /// 解析一份归属记录；不是 Map、或四个键全空时返回 null（= 没有可说的）。
  /// `_default_` 是服务端的「未显式选择」哨兵值，等于没说 —— 一并丢掉。
  static ModelAttribution? fromJson(dynamic raw) {
    if (raw is! Map) return null;
    final attribution = ModelAttribution(
      cli: _meaningful(raw['cli']),
      providerId: _meaningful(raw['providerId']),
      providerName: _meaningful(raw['providerName']),
      model: _meaningful(raw['model']),
    );
    return attribution.isEmpty ? null : attribution;
  }

  bool get isEmpty =>
      cli == null && providerId == null && providerName == null && model == null;

  static String? _meaningful(dynamic value) {
    final text = value?.toString().trim();
    if (text == null || text.isEmpty || text == '_default_') return null;
    return text;
  }

  @override
  String toString() =>
      'ModelAttribution($cli, $providerId, $providerName, $model)';
}

class ToolCall {
  final String id;
  final String name;
  String inputJson;
  String? result;
  bool isError;
  bool isDone;

  /// Wall-clock epoch ms stamped by the live event handlers (mirror of the
  /// web's chat-event-controller): startedAt at content_block_start, endedAt
  /// at the matching tool_result. New history persists both stamps; legacy
  /// messages have neither, so [durationMs] stays null there — unknown, never
  /// fabricated.
  int? startedAt;
  int? endedAt;

  ToolCall({
    required this.id,
    required this.name,
    this.inputJson = '',
    this.result,
    this.isError = false,
    this.isDone = false,
    this.startedAt,
    this.endedAt,
  });

  /// Measured wall-clock span when both stamps exist; null (unknown) otherwise,
  /// including a clock skew where endedAt lands before startedAt.
  int? get durationMs {
    final a = startedAt, b = endedAt;
    if (a == null || b == null || b < a) return null;
    return b - a;
  }

  Map<String, dynamic>? get parsedInput {
    try {
      if (inputJson.isEmpty) return null;
      final decoded = jsonDecode(inputJson);
      return decoded is Map<String, dynamic>
          ? decoded
          : Map<String, dynamic>.from(decoded as Map);
    } catch (_) {
      return null;
    }
  }

  String get description {
    final p = parsedInput;
    if (p == null) return '';
    return extractToolSummary(name, p);
  }
}

class ChatMessage {
  final MessageRole role;
  String content;
  final List<ToolCall> toolCalls;
  final DateTime timestamp;
  bool isStreaming;
  double? cost;
  MessageUsage? usage;

  /// Which model produced this assistant reply (线路 + 车道 + 模型). Parsed from
  /// the history record or attached from the live `result` frame — both routes
  /// must show the same line. Null = the server said nothing, and the bubble
  /// renders no attribution row at all.
  ModelAttribution? modelAttribution;

  /// Server-authored manifest of MultiCC-managed context references for this
  /// turn. It intentionally contains source metadata only; message bodies are
  /// fetched from the authenticated context endpoint when the user opens them.
  Map<String, dynamic>? contextTrace;

  /// Stable history id assigned by the server (e.g. "mxxxxxx-n"). null while
  /// the message is still streaming / not yet persisted. Used for per-message
  /// delete and for tagging live bubbles via the chat_msg_meta WS event.
  String? id;

  /// Wall-clock time from user submit to AI reply completion (ms).
  /// Stamped by the server (cs.turnStartedAt → result) and persisted in
  /// chat_history; shown under each assistant bubble as "任务耗时".
  int? durationMs;

  /// Server-stamped model timeline (request / thinking / output spans) for
  /// the trajectory strip. null for legacy history.
  TurnTimeline? timeline;

  /// Live structured execution progress pushed during an active turn.
  TurnProgress? turnProgress;

  /// Client-generated correlation id carried through the durable FIFO. Unlike
  /// [id] this exists before persistence, so delayed chat_msg_meta events can
  /// tag the exact optimistic bubble instead of whichever user bubble is last.
  /// A live Auto route note is the one line that learns it late: the server
  /// only mints the key of the persisted record when the verdict is broadcast,
  /// so the note that is already on screen adopts it then (AutoRouteLine.settle).
  String? clientMsgId;

  /// Durable interrupted-draft marker (server: `partial` in the unified
  /// history DTO — a mid-turn checkpoint that was never finalized, e.g. the
  /// host shut down or the run was cancelled). Distinct from [isStreaming]:
  /// streaming is computed live and means "still producing"; partial is
  /// persisted and means "stopped, will never continue".
  bool isPartial;

  /// Which task this message came from, plus the turn/execution that produced
  /// it. A task shell shows one timeline built out of several executions, so a
  /// message's meaning depends on its origin — the same sentence from 「修登录页」
  /// and from 「迁移数据库」 is two different pieces of evidence. Quoting carries
  /// this along (see services/message_quote.dart).
  ///
  /// Who the source session and message are is not always known at render time:
  /// the server decides a turn's task attribution when the turn **ends**, so
  /// these are filled by the `chat_history_annotation` event after the bubble is
  /// already on screen (web does the same via chat-history-view's
  /// stampProvenance / annotateAttribution).
  String? taskId;
  String? taskName;
  String? taskShortCode;
  String? turnId;
  String? auxRunId;

  /// Source session + message id for a shell bubble. A shell bubble's [id] is
  /// the composite `<sourceSessionId>:<sourceMessageId>`; both halves are kept
  /// so the quote can name the message the way the task-context reader does.
  String? sourceSessionId;
  String? sourceMessageId;

  /// UI-only 无人值守判定轨迹（role=system, kind=unattended_trace）：持久化并
  /// 实时广播，但从不进模型上下文。渲染成居中的静音行（含「🤖 无人值守」徽标）。
  bool unattendedTrace;

  ChatMessage({
    required this.role,
    this.content = '',
    List<ToolCall>? toolCalls,
    DateTime? timestamp,
    this.isStreaming = false,
    this.isPartial = false,
    this.cost,
    this.usage,
    this.modelAttribution,
    this.contextTrace,
    this.id,
    this.durationMs,
    this.timeline,
    this.turnProgress,
    this.clientMsgId,
    this.taskId,
    this.taskName,
    this.taskShortCode,
    this.turnId,
    this.auxRunId,
    this.sourceSessionId,
    this.sourceMessageId,
    this.unattendedTrace = false,
  }) : toolCalls = toolCalls ?? [],
       timestamp = timestamp ?? DateTime.now();

  /// [role] / [content] override what the record itself says, for a record
  /// whose line is **derived** rather than persisted — an Auto route note
  /// carries the structured verdict plus a plain fallback content, and the chat
  /// shows the formatted verdict instead (`historyRecordMessage` in
  /// providers/admission_notes.dart). Every other field still comes from [json].
  ChatMessage.fromHistory(
    Map<String, dynamic> json, {
    MessageRole? role,
    String? content,
  }) : role = role ?? (json['role'] == 'user' ? MessageRole.user : MessageRole.assistant),
      content = content ?? (json['content'] ?? '').toString(),
      toolCalls = _parseHistoryTools(json['tools']),
      timestamp = json['ts'] != null
          ? DateTime.fromMillisecondsSinceEpoch((json['ts'] as num).toInt())
          : DateTime.now(),
      isStreaming = json['streaming'] == true,
      isPartial = json['partial'] == true,
      cost = (json['cost'] as num?)?.toDouble(),
      usage = MessageUsage.fromHistory(json),
      modelAttribution = ModelAttribution.fromJson(json['modelAttribution']),
      contextTrace = json['contextTrace'] is Map
          ? Map<String, dynamic>.from(json['contextTrace'] as Map)
          : null,
      id = (json['id']?.toString().isNotEmpty ?? false)
          ? json['id'].toString()
          : null,
      durationMs = (json['durationMs'] as num?)?.toInt(),
      timeline = TurnTimeline.fromJson(json['timeline']),
      turnProgress = TurnProgress.fromJson(json['turnProgress']),
      clientMsgId = (json['clientMsgId']?.toString().isNotEmpty ?? false)
          ? json['clientMsgId'].toString()
          : null,
      taskId = _nonEmpty(json['taskId']),
      taskName = _nonEmpty(json['taskName']),
      taskShortCode = _nonEmpty(json['taskShortCode']),
      turnId = _nonEmpty(json['turnId']),
      auxRunId = _nonEmpty(json['auxRunId']),
      sourceSessionId = _nonEmpty(json['sourceSessionId']),
      sourceMessageId = _nonEmpty(json['sourceMessageId']),
      unattendedTrace = false;

  /// Absent and empty mean the same thing to every reader of these fields:
  /// unknown. Normalising here keeps "no task" a single representation.
  static String? _nonEmpty(dynamic value) {
    final text = value?.toString();
    return (text == null || text.isEmpty) ? null : text;
  }

  /// Apply a `chat_history_annotation` record in place — the fields the server
  /// only knows once the turn has ended. Absent keys leave the current value
  /// alone: an annotation about a task must not wipe a known source session.
  void applyAttribution(Map<String, dynamic> record) {
    taskId = _nonEmpty(record['taskId']) ?? taskId;
    taskName = _nonEmpty(record['taskName']) ?? taskName;
    taskShortCode = _nonEmpty(record['taskShortCode']) ?? taskShortCode;
    turnId = _nonEmpty(record['turnId']) ?? turnId;
    auxRunId = _nonEmpty(record['auxRunId']) ?? auxRunId;
    // The two source halves are **client-derived addressing hints**, not facts
    // from the server: ChatShellView composites the event with whichever
    // execution session is currently active, and a message can well belong to an
    // earlier one (that is precisely why the fallback match exists). So they may
    // only fill a hole — overwriting a known session would make the quote's
    // `sessionId:messageId` handle resolve to a different conversation.
    sourceSessionId ??= _nonEmpty(record['sourceSessionId']);
    sourceMessageId ??= _nonEmpty(record['sourceMessageId']);
  }

  static List<ToolCall> _parseHistoryTools(dynamic tools) {
    if (tools is! List) return [];
    return tools.map((t) {
      final tc = ToolCall(
        id: (t['id'] ?? '').toString(),
        name: (t['name'] ?? '').toString(),
        // jsonEncode, not toString(): parsedInput feeds jsonDecode, and a Dart
        // map's "{command: pwd}" toString is not JSON.
        inputJson: t['input'] != null ? jsonEncode(t['input']) : '',
        result: t['result']?.toString(),
        isError: t['is_error'] == true,
        isDone: true,
        // Server-stamped timing (turns persisted after the tool-stamp change)
        // makes replay durations measured; older sessions have neither.
        startedAt: (t['startedAt'] as num?)?.toInt(),
        endedAt: (t['endedAt'] as num?)?.toInt(),
      );
      return tc;
    }).toList();
  }
}

/// Returns the one authoritative live tail carried by a reconnect history
/// page. The server marks only the final assistant entry as `streaming:true`.
ChatMessage? streamingAssistantTail(List<ChatMessage> messages) {
  if (messages.isEmpty) return null;
  final tail = messages.last;
  return tail.role == MessageRole.assistant && tail.isStreaming ? tail : null;
}

/// Which CLI binary this session drives.
enum SessionCli {
  claude,
  claudeExp,
  codex,
  codexExp,
  opencode,
  zcode,
  qoder,
  codebuddy,
  dsh,
  grok,
  agy,
  commandcode,
  pi,
  builtin,
}

/// Interactive TUI terminal, or stream-json chat.
enum SessionKind { terminal, chat }

SessionCli? tryParseCli(String? s) {
  switch (s) {
    case 'claude':
      return SessionCli.claude;
    case 'claude-exp':
      return SessionCli.claudeExp;
    case 'codex':
      return SessionCli.codex;
    case 'codex-exp':
      return SessionCli.codexExp;
    case 'opencode':
      return SessionCli.opencode;
    case 'zcode':
      return SessionCli.zcode;
    case 'qoder':
      return SessionCli.qoder;
    case 'codebuddy':
      return SessionCli.codebuddy;
    case 'dsh':
      return SessionCli.dsh;
    case 'commandcode':
      return SessionCli.commandcode;
    case 'pi':
      return SessionCli.pi;
    case 'grok':
      return SessionCli.grok;
    case 'agy':
      return SessionCli.agy;
    case 'builtin':
      return SessionCli.builtin;
    default:
      return null;
  }
}

SessionCli parseCli(String? s) {
  return tryParseCli(s) ?? SessionCli.claude;
}

SessionKind _parseKind(String? s) =>
    s == 'chat' ? SessionKind.chat : SessionKind.terminal;

extension SessionCliX on SessionCli {
  String get name => switch (this) {
    SessionCli.claudeExp => 'claude-exp',
    SessionCli.codex => 'codex',
    SessionCli.codexExp => 'codex-exp',
    SessionCli.opencode => 'opencode',
    SessionCli.zcode => 'zcode',
    SessionCli.qoder => 'qoder',
    SessionCli.codebuddy => 'codebuddy',
    SessionCli.dsh => 'dsh',
    SessionCli.grok => 'grok',
    SessionCli.agy => 'agy',
    SessionCli.commandcode => 'commandcode',
    SessionCli.pi => 'pi',
    SessionCli.builtin => 'builtin',
    SessionCli.claude => 'claude',
  };

  /// Provider pool this CLI maps to. codex has its own pool;
  /// claude/opencode/zcode share the Anthropic-compatible 'claude' pool.
  /// Qoder CN owns its account/BYOK settings and does not expose a MultiCC pool.
  /// Gemini / Grok ride the ACP lane like opencode and use their own vendor
  /// login (gemini login / grok login), so they too expose no pool.
  bool get isCodexFamily =>
      this == SessionCli.codex || this == SessionCli.codexExp;
  bool get isClaudeFamily =>
      this == SessionCli.claude || this == SessionCli.claudeExp;

  String get appType => isCodexFamily ? 'codex' : 'claude';
  String get poolKey => isCodexFamily
      ? 'codex'
      : isClaudeFamily
      ? 'claude'
      : name;

  /// Human-readable label for UI display. The names live in ONE table
  /// (`kCliDisplays`, app/lib/utils/cli_display.dart) mirrored from the server's
  /// src/cli/cli-capability.js DISPLAY — this getter is the only source the UI
  /// reads, and an id the table does not know keeps its own name.
  String get displayName => cliDisplayName(name);

  /// Brand colour of the CLI's chip/badge, from that same table.
  Color get color => cliDisplayColor(name);

  /// 展示表里的 `deprecated` 列（历史产物只剩别名，不会再被选中）。
  bool get isDeprecatedLane => cliDeprecated(name);

  /// 淘汰后该换成谁（非淘汰车道为 null），用于那句「该用哪条」的提示。
  SessionCli? get replacedByLane => tryParseCli(cliReplacedBy(name));

  /// Vendor-auth CLIs (qoder / WorkBuddy / DSH / Gemini / Grok) own their
  /// account and model config; they expose no multicc provider pool. The list is
  /// the `providerless` column of the shared CLI table, not a fifth copy of it.
  bool get supportsProvider => !cliProviderless(name);
  bool get supportsAgent =>
      isClaudeFamily ||
      this == SessionCli.opencode ||
      this == SessionCli.qoder ||
      this == SessionCli.codebuddy;
  bool get supportsSubagent => isClaudeFamily || isCodexFamily;
  Map? get _effortSpec {
    final spec = (_serverEfforts ?? _offlineEfforts)[canonicalCliLane(name)];
    if (this == SessionCli.agy && spec?['concreteModels'] is Map &&
        DateTime.now().difference(_effortsAt) >= const Duration(minutes: 10)) return _offlineEfforts['agy'];
    return spec;
  }
  bool get supportsEffort => effortOptions.isNotEmpty ||
      (_effortSpec?['modelLevels'] as Map?)?.values.any((levels) => levels is List && levels.isNotEmpty) == true;

  Map? _modelEffortSpec(String? agyAccountId) {
    if (this != SessionCli.agy || agyAccountId == null || agyAccountId.isEmpty) return _effortSpec;
    final entry = _agyAccountEfforts[agyAccountId];
    if (entry != null && DateTime.now().difference(entry.$1) < const Duration(minutes: 10)) return entry.$2;
    return _offlineEfforts['agy'];
  }

  String agyModelLabel(String model, String? effort, {String? agyAccountId}) {
    final labels = _modelEffortSpec(agyAccountId)?['concreteModels'] as Map?;
    return (labels?['$model-$effort'] ?? labels?[model] ?? model) as String;
  }
  String get effortFieldLabel => _effortSpec?['label'] as String? ?? '';
  String get defaultEffort => _effortSpec?['default'] as String? ?? '';
  List<String> get effortOptions => effortOptionsForModel(null);

  List<String> effortOptionsForModel(String? model, {String? agyAccountId}) {
    final spec = _modelEffortSpec(agyAccountId);
    if (spec == null) return const [];
    final id = (model ?? '').split('[').first.trim().toLowerCase();
    final family = spec['disabledModelFamily'] as String?;
    if (family != null && (id == family || id.startsWith('$family-'))) return const [];
    final suffixes = spec['tierSuffixes'] as List?;
    if (suffixes != null && suffixes.whereType<String>().any(id.endsWith)) return const [];
    final levels = (spec['modelLevels'] as Map?)?[id] ?? spec['levels'];
    return (levels as List).whereType<String>().where((v) => v != 'ultracode' || !isClaudeFamily).toList();
  }
}

// 未连接或旧版服务没有返回目录时，保留客户端的离线选择。
Map<String, Map>? _serverEfforts;
DateTime _effortsAt = DateTime.fromMillisecondsSinceEpoch(0);
void readCliEfforts(Object? value) {
  _effortsAt = DateTime.now();
  _serverEfforts = value is Map ? {
    for (final entry in value.entries)
      if (entry.value is Map && entry.value['levels'] is List) entry.key.toString(): entry.value as Map,
  } : null;
}

final _agyAccountEfforts = <String, (DateTime, Map)>{};
void readAgyEfforts(Object? spec, {String? accountId}) {
  if (spec is Map && spec['levels'] is List) {
    if (accountId != null && accountId.isNotEmpty) {
      _agyAccountEfforts[accountId] = (DateTime.now(), spec);
      return;
    }
    _effortsAt = DateTime.now();
    _serverEfforts = {...(_serverEfforts ?? _offlineEfforts), 'agy': spec};
  }
}

const _offlineEfforts = <String, Map>{
  'claude': {
    "label": "Effort",
    "levels": ["low", "medium", "high", "xhigh", "max"],
    "default": "medium",
    "modelLevels": {
      "claude-opus-4-6": ["low", "medium", "high", "max"],
      "claude-sonnet-4-6": ["low", "medium", "high", "max"],
      "claude-haiku-4-5": [],
      "claude-haiku-4-5-20251001": []
    }
  },
  'codex': {"label": "Reasoning Level", "levels": ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"], "default": "xhigh"},
  'opencode': {"label": "Variant", "levels": ["", "minimal", "low", "medium", "high", "max"], "default": ""},
  'pi': {"label": "Thinking Level", "levels": ["", "off", "minimal", "low", "medium", "high", "xhigh"], "default": ""},
  'agy': {
    "label": "Thinking Level",
    "levels": ["", "low", "medium", "high", "xhigh", "max"],
    "default": "",
    "disabledModelFamily": "gemini-pro-orchestrator",
    "tierSuffixes": ["-low", "-medium", "-high", "-xhigh", "-max"],
    "modelLevels": {
      "gemini-4-neon": ["", "low", "medium", "high", "xhigh"],
      "gemini-4-hydrogen": ["", "low", "medium", "high", "xhigh"],
      "gemini-4-carbon": ["", "low", "medium", "high"],
      "gemini-4-argon": ["", "low", "medium", "high"],
      "gemini-3.8-flash": ["", "low", "medium", "high"],
      "claude-opus-5-5": ["", "low", "medium", "high"],
      "claude-sonnet-5-5": ["", "low", "medium", "high"],
      "gpt-oss-120b": ["", "medium"]
    }
  },
  'qoder': {"label": "Reasoning Effort", "levels": ["", "low", "medium", "high", "xhigh", "max"], "default": ""},
  'codebuddy': {"label": "Reasoning Effort", "levels": ["", "minimal", "low", "medium", "high", "xhigh", "max"], "default": ""},
};


extension SessionKindX on SessionKind {
  String get name => this == SessionKind.chat ? 'chat' : 'terminal';
}

/// Claude model choices for new sessions / live switching.
/// Empty value = follow the user's /model default on the server machine.
/// Offline fallback only — the live list comes from ClaudeModelsService
/// (GET /api/claude/models, extracted from the installed CLI's bundle).
/// Keep in sync with CLAUDE_MODEL_OPTIONS in public/shared/models.js.
const kClaudeModelOptions = <MapEntry<String, String>>[
  MapEntry('', '默认（跟随 Claude 设置）'),
  MapEntry('claude-opus-5-5', 'Opus 5.5'),
  MapEntry('claude-opus-5', 'Opus 5'),
  MapEntry('claude-opus-5[1m]', 'Opus 5 (1M context)'),
  MapEntry('claude-opus-4-8', 'Opus 4.8'),
  MapEntry('claude-sonnet-5-5', 'Sonnet 5.5'),
  MapEntry('claude-sonnet-5', 'Sonnet 5'),
  MapEntry('claude-sonnet-4-6', 'Sonnet 4.6'),
  MapEntry('claude-fable-5-2', 'Fable 5.2'),
  MapEntry('claude-fable-5-1', 'Fable 5.1'),
  MapEntry('claude-fable-5', 'Fable 5'),
  MapEntry('claude-fable-5[1m]', 'Fable 5 (1M context)'),
  MapEntry('claude-haiku-5-5', 'Haiku 5.5'),
  MapEntry('claude-haiku-4-5-20251001', 'Haiku 4.5'),
];

/// Stable Qoder CN routing tiers. Concrete model availability remains owned by
/// the signed-in Qoder account and can still be entered through “Custom”.
const kQoderModelOptions = <MapEntry<String, String>>[
  MapEntry('', '默认（跟随 Qoder CN 设置）'),
  MapEntry('auto', 'Auto（智能路由）'),
  MapEntry('ultimate', 'Ultimate（极致）'),
  MapEntry('performance', 'Performance（性能）'),
  MapEntry('efficient', 'Efficient（经济）'),
  MapEntry('lite', 'Lite（轻量）'),
];

/// Static WorkBuddy (codebuddy) catalog: tier aliases plus concrete vendor
/// model ids. The CLI has no --list-models and entitlements vary per account,
/// so unknown ids simply fall back to the CLI's own default. Mirrors
/// CODEBUDDY_MODEL_OPTIONS in public/chat-ai-config.js.
const kCodebuddyModelOptions = <MapEntry<String, String>>[
  MapEntry('', '默认（跟随 WorkBuddy 设置）'),
  MapEntry('default-model', 'default（默认档）'),
  MapEntry('fast-model', 'fast（快速档）'),
  MapEntry('balanced-model', 'balanced（均衡档）'),
  MapEntry('primary-model', 'primary（主力档）'),
  MapEntry('deep-model', 'deep（深度档）'),
  MapEntry('gpt-5.6-sol', 'gpt-5.6-sol'),
  MapEntry('gpt-5.6-terra', 'gpt-5.6-terra'),
  MapEntry('gpt-5.6-luna', 'gpt-5.6-luna'),
  MapEntry('gpt-5.5', 'gpt-5.5'),
  MapEntry('gpt-5.4', 'gpt-5.4'),
  MapEntry('gpt-5.3-codex', 'gpt-5.3-codex'),
  MapEntry('gemini-3.5-flash', 'gemini-3.5-flash'),
  MapEntry('glm-5.3', 'glm-5.3'),
  MapEntry('glm-5.2', 'glm-5.2'),
  MapEntry('kimi-k3', 'kimi-k3'),
  MapEntry('kimi-k2.6', 'kimi-k2.6'),
  MapEntry('minimax-m3', 'minimax-m3'),
];

/// DeepSeek Harness (dsh) model whitelist; mirrors DSH_MODELS on the server.
const kDshModelOptions = <MapEntry<String, String>>[
  MapEntry('', '默认（跟随 DSH 配置）'),
  MapEntry('deepseek-v4-flash', 'deepseek-v4-flash'),
  MapEntry('deepseek-v4-pro', 'deepseek-v4-pro'),
];

/// Grok Build offline fallback; the live list is `grok models`
/// (GrokModelsService, GET /api/grok/models). Mirrors GROK_MODEL_OPTIONS in
/// public/chat-ai-config.js.
/// Offline fallback only — the live list is `commandcode --list-models`
/// (CommandCodeModelsService, GET /api/commandcode/models).
const kCommandCodeModelOptions = <MapEntry<String, String>>[
  MapEntry('', '默认（DeepSeek Flash）'),
  MapEntry('deepseek/deepseek-v4-flash', 'deepseek/deepseek-v4-flash'),
  MapEntry('deepseek/deepseek-v4-pro', 'deepseek/deepseek-v4-pro'),
  MapEntry('deepseek/deepseek-v4.1-flash', 'deepseek/deepseek-v4.1-flash'),
  MapEntry('deepseek/deepseek-flash', 'deepseek/deepseek-flash'),
];

const kGrokModelOptions = <MapEntry<String, String>>[
  MapEntry('', '默认（跟随 Grok 配置）'),
  MapEntry('grok-4.6', 'grok-4.6'),
  MapEntry('grok-4.5', 'grok-4.5'),
];

String claudeModelShortName(String? model) {
  if (model == null || model.isEmpty) return '默认';
  for (final e in kClaudeModelOptions) {
    if (e.key == model) return e.value;
  }
  return model;
}

String modelShortNameForCli(SessionCli cli, String? model) {
  if (cli.isClaudeFamily) return claudeModelShortName(model);
  if (cli == SessionCli.pi && (model == null || model.isEmpty)) {
    return '默认（跟随 Pi 配置）';
  }
  if (cli == SessionCli.builtin && (model == null || model.isEmpty)) {
    return '默认（跟随 Provider / AI 助手配置）';
  }
  if (cli == SessionCli.qoder) {
    for (final option in kQoderModelOptions) {
      if (option.key == (model ?? '')) return option.value;
    }
  }
  if (cli == SessionCli.codebuddy) {
    for (final option in kCodebuddyModelOptions) {
      if (option.key == (model ?? '')) return option.value;
    }
  }
  if (cli == SessionCli.dsh) {
    for (final option in kDshModelOptions) {
      if (option.key == (model ?? '')) return option.value;
    }
  }
  if (cli == SessionCli.grok) {
    for (final option in kGrokModelOptions) {
      if (option.key == (model ?? '')) return option.value;
    }
  }
  return model ?? '';
}

/// Display name for a session's model. For an alias-mapped relay, prefer the
/// provider's real model name (e.g. GLM5.2) over the claude-* alias: [aliasMap]
/// is the picked provider's `aliasMap` (tier → {model, name}); [model] may be a
/// tier key ('opus') or a wire model id a tier maps to ('claude-opus-4-8').
/// Falls back to [modelShortNameForCli] when no alias name applies.
String modelDisplayName(SessionCli cli, String? model, {Map? aliasMap}) {
  if (model == null || model.isEmpty) return modelShortNameForCli(cli, model);
  if (aliasMap != null) {
    final direct = aliasMap[model];
    if (direct is Map) {
      final n = direct['name']?.toString();
      if (n != null && n.isNotEmpty) return n;
    }
    for (final v in aliasMap.values) {
      if (v is Map && v['model']?.toString() == model) {
        final n = v['name']?.toString();
        if (n != null && n.isNotEmpty) return n;
      }
    }
  }
  return modelShortNameForCli(cli, model);
}

String effortShortNameForCli(SessionCli cli, String? effort) {
  if (!cli.supportsEffort) return '';
  final v = (effort == null || effort.isEmpty) ? cli.defaultEffort : effort;
  if ((cli == SessionCli.opencode || cli == SessionCli.codebuddy || cli == SessionCli.pi) &&
      v.isEmpty) {
    return 'Default';
  }
  if (cli.isCodexFamily ||
      cli == SessionCli.pi ||
      cli == SessionCli.opencode ||
      cli == SessionCli.qoder ||
      cli == SessionCli.codebuddy) {
    switch (v) {
      case 'off':
        return 'Off';
      case 'minimal':
        return 'Minimal';
      case 'low':
        return 'Low';
      case 'medium':
        return 'Medium';
      case 'high':
        return 'High';
      case 'xhigh':
        return 'Extra high';
      case 'max':
        return 'Max';
      case 'ultra':
        return 'Ultra';
    }
  }
  return v;
}

/// Per-session Task-tool subagent override (claude-proxy routing).
/// {providerId, model} routes subagent requests to a different provider+model;
/// null/empty = 随主 (follow the main provider). Mirrors server `session.subagent`.
class SessionSubagent {
  final String? providerId;
  final String? model;
  // Real wire model id the proxy forwards upstream (tier alias resolved, e.g.
  // opus → glm-5.2). Server-computed; display-only, so not sent back on save.
  final String? effectiveModel;

  /// 这条线路来自「家族全局默认」（同步写下来的，或建任务时服务端按默认套上的），
  /// 不是任务自己单独设的。见 subagent_defaults_service.dart 的契约。
  final bool inherited;

  const SessionSubagent({
    this.providerId,
    this.model,
    this.effectiveModel,
    this.inherited = false,
  });

  factory SessionSubagent.fromJson(dynamic j) => j is Map
      ? SessionSubagent(
          providerId: j['providerId']?.toString(),
          model: j['model']?.toString(),
          effectiveModel: j['effectiveModel']?.toString(),
          inherited: j['inherited'] == true,
        )
      : const SessionSubagent();

  SessionSubagent copyWith({
    String? providerId,
    String? model,
    String? effectiveModel,
    bool? inherited,
  }) => SessionSubagent(
    providerId: providerId ?? this.providerId,
    model: model ?? this.model,
    effectiveModel: effectiveModel ?? this.effectiveModel,
    inherited: inherited ?? this.inherited,
  );

  /// `inherited` 不回传：服务端按「与现路由是否同一条」判定继承标记，客户端把
  /// 它原样发回去反而可能把一条用户自己改过的路由也标成继承。
  Map<String, dynamic> toJson() => {
    'providerId': providerId ?? '',
    'model': model ?? '',
  };

  bool get isEmpty =>
      (providerId == null || providerId == '') &&
      (model == null || model == '');
}

/// One concrete route in an Auto Provider pool. The virtual Auto selection is
/// never used as a provider id; each turn resolves to one of these routes.
class SessionProviderCandidate {
  final bool claudeWorkflow;
  final String? effort;
  final String providerId;
  final String? model;
  final int priority;
  final bool enabled;

  /// Difficulty ladder rung this route serves (`t1` = simplest), only present on
  /// a pool that routes by difficulty. The editor's own chip value (1..K) never
  /// travels — the wire carries these keys, compacted in ascending order by
  /// [serializeAutoRouting] exactly like public/auto-provider-editor.js.
  final String? tier;

  /// Which CLI lane serves this route (`claude`, `codex-exp`, …). Absent on a
  /// single-lane pool; present on every candidate of a cross-CLI one — the
  /// server fills the session's own lane in for rows that leave it blank, and
  /// refuses a cross-CLI save whose rows do not name a lane. The App only
  /// displays it; which lane a route belongs to is not editable here, but it
  /// must survive a re-save untouched.
  final String? cli;

  /// Let the runtime pick this route's model per turn from the price ladder
  /// instead of pinning [model] (server: `provider_auto_model_requires_routing`).
  /// Only legal when the pool carries a `routing` block (any role, any tiering)
  /// and mutually exclusive with a pinned model, so a legacy pool never carries
  /// it.
  final bool autoModel;

  const SessionProviderCandidate({
    this.claudeWorkflow = false,
    this.effort,
    required this.providerId,
    this.model,
    required this.priority,
    this.enabled = true,
    this.tier,
    this.cli,
    this.autoModel = false,
  });

  factory SessionProviderCandidate.fromJson(Map<dynamic, dynamic> json) =>
      SessionProviderCandidate(
        effort: json['effort'] == 'ultracode' ? 'xhigh' : json['effort'] as String?,
        claudeWorkflow: json['claudeWorkflow'] == true || json['effort'] == 'ultracode',
        providerId: json['providerId']?.toString() ?? '',
        model: json['model']?.toString(),
        priority: (json['priority'] as num?)?.toInt() ?? 1,
        enabled: json['enabled'] != false,
        tier: (json['tier']?.toString().trim().isEmpty ?? true)
            ? null
            : json['tier'].toString().trim(),
        cli: (json['cli']?.toString().trim().isEmpty ?? true)
            ? null
            : json['cli'].toString().trim(),
        autoModel: json['autoModel'] == true,
      );

  Map<String, dynamic> toJson() => {
    'providerId': providerId,
    'model': model == null || model!.isEmpty ? null : model,
    if (effort != null && effort!.isNotEmpty) 'effort': effort,
    if (claudeWorkflow) 'claudeWorkflow': true,
    'priority': priority,
    'enabled': enabled,
    // Absent on an unrouted pool: the server DTO is a wire contract and an
    // untouched pool must keep emitting byte-identical JSON.
    if (tier != null) 'tier': tier,
    // Same rule for the cross-CLI and price-mode fields: only the pools that
    // have them write them, and an unknown lane id is carried, not dropped.
    if (cli != null) 'cli': cli,
    if (autoModel) 'autoModel': true,
  };
}

/// The difficulty-routing block of an Auto pool (server:
/// src/providers/auto-provider-config.js `validateRouting`): every message is
/// first classified by the [provider] (`jev`) into one of [tiers], and the tier
/// picks the route. [onUnknown] is what an unjudged message falls back to.
///
/// [model], [timeoutMs] and [escalation] are knobs the App editor does not
/// expose; they are carried through so re-saving from the phone never silently
/// resets what the API or the web editor configured. `null` means "the stored
/// pool did not carry this key", which is why they are nullable rather than
/// defaulted — an absent knob must stay absent on the wire.
class SessionProviderRouting {
  static const String defaultApiKeyName = 'vercel-api-key';

  final int version;
  final String provider;
  final String apiKeyName;

  /// `null` = the stored pool did not carry the key, so a save must not write
  /// it: 'strong' is the server default and the web editor only emits this when
  /// it was already there or the user picked something else.
  final String? onUnknown;
  final List<String> tiers;
  final String? model;
  final int? timeoutMs;
  final Map<String, double>? escalation;

  /// How the ladder is decided: `'price'` ranks the lines from the shared price
  /// table every turn (then [tiers] is empty and no candidate carries a tier),
  /// `null` is the hand-tagged ladder — which is also what the server writes for
  /// a manual pool, so a routing block that predates tiering round-trips byte for
  /// byte. An unknown future value is carried, never interpreted.
  final String? tiering;

  // ── 智能切换（routing.provider == 'smart'）独有的旋钮 ───────────────────
  //
  // 和上面的 model/timeoutMs 一样：`null` = 存下来的块本来就没这个键，保存时
  // 不能凭空补上。老池子（jev / price / manual）这些键一个都不写。
  /// `'aux'` / `'jev'` / `'local'`：难度交给谁判断。
  final String? evaluator;

  /// `'quality'` / `'balanced'` / `'quota_saver'`。
  final String? preference;

  /// AI 是否可以自己调推理强度（false 时候选不写 `effort`）。
  final bool? allowAutoEffort;

  /// 任务中重新评估的间隔（毫秒；0 = 每轮）。
  final int? reevalIntervalMs;

  /// 写给 AI 的额外选线规则（≤1000 字；evaluator 为 local 时不写）。
  final String? customRules;

  /// `'exclude'`（排除若干原始线路）或 `'include'`（只用候选里的线路）。
  final String? poolMode;

  /// 排除的线路（`cli:providerId`）；只在 [poolMode] == 'exclude' 时有意义。
  final List<String>? excludedProviders;

  const SessionProviderRouting({
    this.version = 1,
    this.provider = 'jev',
    this.apiKeyName = defaultApiKeyName,
    this.onUnknown,
    this.tiers = const [],
    this.model,
    this.timeoutMs,
    this.escalation,
    this.tiering,
    this.evaluator,
    this.preference,
    this.allowAutoEffort,
    this.reevalIntervalMs,
    this.customRules,
    this.poolMode,
    this.excludedProviders,
  });

  /// Whether the ladder is the price table's rather than the pool's own.
  bool get priceTiered => tiering == 'price';

  /// 智能切换（服务端把 provider 写成 smart / tiering 写成 intelligence）。
  bool get smart => provider == 'smart' || tiering == 'intelligence';

  /// What the router does with a message it could not judge; the server reads a
  /// missing key as 'strong'.
  String get resolvedOnUnknown => onUnknown ?? 'strong';

  factory SessionProviderRouting.fromJson(Map<dynamic, dynamic> json) {
    final rawTiers = json['tiers'];
    final rawEscalation = json['escalation'];
    return SessionProviderRouting(
      version: (json['version'] as num?)?.toInt() ?? 1,
      provider: json['provider']?.toString() ?? 'jev',
      apiKeyName: (json['apiKeyName']?.toString().trim().isEmpty ?? true)
          ? defaultApiKeyName
          : json['apiKeyName'].toString().trim(),
      onUnknown: (json['onUnknown']?.toString().trim().isEmpty ?? true)
          ? null
          : json['onUnknown'].toString().trim(),
      tiers: rawTiers is List
          ? [
              for (final tier in rawTiers)
                if (tier?.toString().trim().isNotEmpty ?? false)
                  tier.toString().trim(),
            ]
          : const [],
      model: (json['model']?.toString().trim().isEmpty ?? true)
          ? null
          : json['model'].toString().trim(),
      timeoutMs: (json['timeoutMs'] as num?)?.toInt(),
      escalation: rawEscalation is Map
          ? {
              for (final entry in rawEscalation.entries)
                if (entry.value is num)
                  entry.key.toString(): (entry.value as num).toDouble(),
            }
          : null,
      tiering: (json['tiering']?.toString().trim().isEmpty ?? true)
          ? null
          : json['tiering'].toString().trim(),
      evaluator: _nonEmpty(json['evaluator']),
      preference: _nonEmpty(json['preference']),
      allowAutoEffort: json['allowAutoEffort'] is bool
          ? json['allowAutoEffort'] as bool
          : null,
      reevalIntervalMs: (json['reevalIntervalMs'] as num?)?.toInt(),
      customRules: _nonEmpty(json['customRules']),
      poolMode: _nonEmpty(json['poolMode']),
      excludedProviders: json['excludedProviders'] is List
          ? [
              for (final item in json['excludedProviders'] as List)
                if (item?.toString().trim().isNotEmpty ?? false)
                  item.toString().trim(),
            ]
          : null,
    );
  }

  static String? _nonEmpty(Object? value) {
    final text = value?.toString().trim();
    return text == null || text.isEmpty ? null : text;
  }

  Map<String, dynamic> toJson() => {
    'version': version,
    'provider': provider,
    'apiKeyName': apiKeyName,
    if (onUnknown != null) 'onUnknown': onUnknown,
    // Only a price-tiered block writes it: a manual pool's routing JSON stays
    // exactly the JSON it was before tiering existed.
    if (tiering != null) 'tiering': tiering,
    'tiers': tiers,
    if (model != null) 'model': model,
    if (timeoutMs != null) 'timeoutMs': timeoutMs,
    if (escalation != null) 'escalation': escalation,
    // 智能切换的旋钮同样「absent 不写」：非 smart 块照旧逐字节不变。
    if (evaluator != null) 'evaluator': evaluator,
    if (preference != null) 'preference': preference,
    if (allowAutoEffort != null) 'allowAutoEffort': allowAutoEffort,
    if (reevalIntervalMs != null) 'reevalIntervalMs': reevalIntervalMs,
    if (customRules != null) 'customRules': customRules,
    if (poolMode != null) 'poolMode': poolMode,
    if (excludedProviders != null) 'excludedProviders': excludedProviders,
  };
}

/// Additive session-level Auto Provider contract. `Session.provider` remains
/// the concrete manual fallback for backwards compatibility.
class SessionProviderSelection {
  final int version;
  final String mode;
  final String protocol;
  final List<SessionProviderCandidate> candidates;
  final int maxAttempts;
  final bool sticky;
  final bool allowCrossTrust;

  /// 额度优先（preferMaxQuota）：两条线路都有额度读数时，剩余额度多的那条
  /// 优先接任务。默认开；老数据读不出来就是开（`!= false`，和服务端一致）。
  final bool preferMaxQuota;

  /// Present only on a pool that routes by difficulty; absent (not null-on-wire)
  /// keeps a plain ordered pool byte-identical to what it always sent.
  final SessionProviderRouting? routing;

  /// When a cross-CLI pool leaves the session's current lane: `'failover'`
  /// (only when no line on this lane is usable — the server's default) or
  /// `'routing'` (whenever the per-turn pick lives on another lane). Only
  /// written for a cross-CLI pool: the server reads a missing key as failover,
  /// and a single-lane pool must not carry it at all.
  final String? cliSwitch;

  /// Which local preset this pool came from (cosmetic, like the web pill's
  /// label). Optional: absent on pools saved before presets recorded their
  /// origin, and never part of the routing policy.
  final String? presetId;

  const SessionProviderSelection({
    this.version = 1,
    this.mode = 'auto',
    required this.protocol,
    required this.candidates,
    required this.maxAttempts,
    this.sticky = true,
    this.allowCrossTrust = false,
    this.preferMaxQuota = true,
    this.routing,
    this.cliSwitch,
    this.presetId,
  });

  /// Whether any candidate names its lane — the server's own `crossCli` test,
  /// and the condition under which [cliSwitch] belongs on the wire.
  bool get isCrossCli =>
      candidates.any((candidate) => (candidate.cli ?? '').isNotEmpty);

  bool get isSmart =>
      mode == 'auto' &&
      (routing?.provider == 'smart' || routing?.tiering == 'intelligence');

  Map<String, dynamic> toJson() => {
    'version': version,
    'mode': mode,
    'protocol': protocol,
    'candidates': candidates.map((candidate) => candidate.toJson()).toList(),
    'maxAttempts': maxAttempts,
    'sticky': sticky,
    'preferMaxQuota': preferMaxQuota,
    'allowCrossTrust': allowCrossTrust,
    if (cliSwitch != null) 'cliSwitch': cliSwitch,
    if (routing != null) 'routing': routing!.toJson(),
    if (presetId != null) 'presetId': presetId,
  };

  /// Same pool, with the preset it came from stamped on it. Everything else is
  /// carried over so a save from the phone never downgrades the pool.
  SessionProviderSelection withPreset(String preset) => SessionProviderSelection(
    version: version,
    protocol: protocol,
    candidates: candidates,
    maxAttempts: maxAttempts,
    sticky: sticky,
    allowCrossTrust: allowCrossTrust,
    preferMaxQuota: preferMaxQuota,
    routing: routing,
    cliSwitch: cliSwitch,
    presetId: preset,
  );
}

SessionProviderSelection? parseProviderSelection(dynamic json) {
  if (json is! Map || json['mode'] != 'auto') return null;
  final protocol = json['protocol']?.toString() ?? '';
  final rawCandidates = json['candidates'];
  if (protocol.isEmpty || rawCandidates is! List) return null;
  final candidates = rawCandidates
      .whereType<Map>()
      .map(SessionProviderCandidate.fromJson)
      .where((candidate) => candidate.providerId.isNotEmpty)
      .toList(growable: false);
  if (candidates.length < 2) return null;
  final rawRouting = json['routing'];
  return SessionProviderSelection(
    version: (json['version'] as num?)?.toInt() ?? 1,
    protocol: protocol,
    candidates: candidates,
    maxAttempts: (json['maxAttempts'] as num?)?.toInt() ?? 2,
    sticky: json['sticky'] != false,
    allowCrossTrust: json['allowCrossTrust'] == true,
    preferMaxQuota: json['preferMaxQuota'] != false,
    // A difficulty-routed pool must survive the trip through the App: dropping
    // the block here would let the next save from the phone quietly downgrade
    // it to a plain ordered pool.
    routing: rawRouting is Map
        ? SessionProviderRouting.fromJson(rawRouting)
        : null,
    cliSwitch: (json['cliSwitch']?.toString().trim().isEmpty ?? true)
        ? null
        : json['cliSwitch'].toString().trim(),
    // Cosmetic provenance: keeping it on the round trip means a config saved
    // from the phone does not strip the preset label the web pill resolves.
    presetId: (json['presetId']?.toString().trim().isEmpty ?? true)
        ? null
        : json['presetId'].toString().trim(),
  );
}

class SessionCliState {
  final bool hasNativeSession;
  final int? lastActivatedAt;
  final int? updatedAt;
  final String? model;
  final String? provider;
  final SessionProviderSelection? providerSelection;
  final String? effort;
  final String? agent;

  const SessionCliState({
    this.hasNativeSession = false,
    this.lastActivatedAt,
    this.updatedAt,
    this.model,
    this.provider,
    this.providerSelection,
    this.effort,
    this.agent,
  });

  factory SessionCliState.fromJson(dynamic json) {
    final map = json is Map ? json : const {};
    return SessionCliState(
      hasNativeSession: map['hasNativeSession'] == true,
      lastActivatedAt: (map['lastActivatedAt'] as num?)?.toInt(),
      updatedAt: (map['updatedAt'] as num?)?.toInt(),
      model: map['model']?.toString(),
      provider: map['provider']?.toString(),
      providerSelection: parseProviderSelection(map['providerSelection']),
      effort: map['effort']?.toString(),
      agent: map['agent']?.toString(),
    );
  }
}

class CliHandoff {
  final String? id;
  final SessionCli fromCli;
  final SessionCli toCli;
  final String status;
  final String? reason;
  final bool reusedTarget;

  const CliHandoff({
    this.id,
    required this.fromCli,
    required this.toCli,
    required this.status,
    this.reason,
    this.reusedTarget = false,
  });

  factory CliHandoff.fromJson(Map<dynamic, dynamic> json) => CliHandoff(
    id: json['id']?.toString(),
    fromCli: parseCli(json['fromCli']?.toString()),
    toCli: parseCli(json['toCli']?.toString()),
    status: json['status']?.toString() ?? '',
    reason: json['reason']?.toString(),
    reusedTarget: json['reusedTarget'] == true,
  );
}

Map<SessionCli, SessionCliState> parseCliStates(dynamic json) {
  if (json is! Map) return const {};
  final result = <SessionCli, SessionCliState>{};
  for (final entry in json.entries) {
    final cli = tryParseCli(entry.key.toString());
    if (cli != null) result[cli] = SessionCliState.fromJson(entry.value);
  }
  return result;
}

Map<SessionCli, bool> parseCliAvailability(dynamic json) {
  if (json is! Map) return const {};
  final result = <SessionCli, bool>{};
  for (final entry in json.entries) {
    final cli = tryParseCli(entry.key.toString());
    if (cli == null) continue;
    final value = entry.value;
    result[cli] = value is Map ? value['available'] == true : value == true;
  }
  return result;
}

/// 「下一轮生效」的那一份待应用配置（服务端 `pendingConfiguration`）。
///
/// 忙碌中的会话不能立刻换 CLI / 线路，服务端把这次选择存成一份待应用配置，下一轮
/// 开始时才真正落地（`src/session/pending-configuration.js`）。它同时是用户此刻
/// **看到**的意图：Web 端一律按它显示（聊天页的 `desiredConfig`、Air 药丸的
/// `shown` 都拿它覆盖当前配置），否则「切了 CLI 却还显示旧的 CLI，Provider 也跟着
/// 旧的那条走」——用户以为已经切过去了。
class SessionPendingConfiguration {
  final SessionCli cli;
  final bool fresh;
  final String? provider;
  final String? providerName;
  final SessionProviderSelection? providerSelection;
  final String? model;
  final bool claudeWorkflow;
  final bool preferSubtasks;
  final String? effort;
  final String? agent;
  final SessionSubagent? subagent;

  const SessionPendingConfiguration({
    required this.cli,
    this.fresh = false,
    this.provider,
    this.providerName,
    this.providerSelection,
    this.model,
    this.claudeWorkflow = false,
    this.preferSubtasks = false,
    this.effort,
    this.agent,
    this.subagent,
  });

  factory SessionPendingConfiguration.fromJson(Map<String, dynamic> json) {
    final profile = json['profile'] is Map
        ? Map<String, dynamic>.from(json['profile'] as Map)
        : const <String, dynamic>{};
    return SessionPendingConfiguration(
      cli: parseCli(json['cli']?.toString()),
      fresh: json['fresh'] == true,
      provider: profile['provider']?.toString(),
      // providerName 不落在 profile 里：它是服务端为了显示随地解析出来的只读名字
      // （Air 的 taskDetail / open 会在 pending 上挂一个，见 air-routes.js）。
      providerName: json['providerName']?.toString(),
      providerSelection: parseProviderSelection(profile['providerSelection']),
      model: profile['model']?.toString(),
      effort: profile['effort'] == 'ultracode' ? 'xhigh' : profile['effort']?.toString(),
      claudeWorkflow: profile['claudeWorkflow'] == true || profile['effort'] == 'ultracode',
      preferSubtasks: profile['preferSubtasks'] == true,
      agent: profile['agent']?.toString(),
      subagent: profile['subagent'] is Map
          ? SessionSubagent.fromJson(
              Map<String, dynamic>.from(profile['subagent'] as Map),
            )
          : null,
    );
  }
}

enum SmartTierNudge {
  up,
  down;

  static SmartTierNudge? fromJson(Object? value) => switch (value) {
    'up' => up,
    'down' => down,
    _ => null,
  };
}

/// Runtime settings returned by GET /api/sessions/:id and switch-cli.
class SessionCliConfig {
  final SessionCli cli;
  final Map<SessionCli, SessionCliState> cliStates;
  final Map<SessionCli, bool> cliAvailability;
  final CliHandoff? pendingCliHandoff;
  final String? provider;
  final SessionProviderSelection? providerSelection;
  final SmartTierNudge? smartTierNudge;
  final String? providerName;
  final String? providerBaseUrl;
  final String? model;
  final String? effectiveModel;
  final String? agyAccountId;
  final bool claudeWorkflow;
  final bool preferSubtasks;
  final String? effort;
  final String? effectiveEffort;
  final String? agent;
  final SessionSubagent? subagent;
  final bool deferred;
  /// 待应用（下轮生效）的那份配置；null = 没有待应用的东西。
  final SessionPendingConfiguration? pending;
  final bool changed;
  final bool reusedTarget;

  const SessionCliConfig({
    required this.cli,
    this.cliStates = const {},
    this.cliAvailability = const {},
    this.pendingCliHandoff,
    this.provider,
    this.providerSelection,
    this.smartTierNudge,
    this.providerName,
    this.providerBaseUrl,
    this.model,
    this.effectiveModel,
    this.agyAccountId,
    this.claudeWorkflow = false,
    this.preferSubtasks = false,
    this.effort,
    this.effectiveEffort,
    this.agent,
    this.subagent,
    this.deferred = false,
    this.pending,
    this.changed = false,
    this.reusedTarget = false,
  });

  /// 待换的车道（下轮生效）。换道面板拿它当初始选中项。
  SessionCli? get pendingCli => pending?.cli;

  factory SessionCliConfig.fromJson(Map<String, dynamic> json) {
    final handoff = json['pendingCliHandoff'];
    return SessionCliConfig(
      cli: parseCli(json['cli']?.toString()),
      cliStates: parseCliStates(json['cliStates']),
      cliAvailability: parseCliAvailability(json['cliAvailability']),
      pendingCliHandoff: handoff is Map ? CliHandoff.fromJson(handoff) : null,
      provider: json['provider']?.toString(),
      providerSelection: parseProviderSelection(json['providerSelection']),
      smartTierNudge: SmartTierNudge.fromJson(json['smartTierNudge']),
      providerName: json['providerName']?.toString(),
      providerBaseUrl: json['providerBaseUrl']?.toString(),
      model: json['model']?.toString(),
      effectiveModel: json['effectiveModel']?.toString(),
      agyAccountId: (json['cliAccounts'] as Map?)?['agy']?.toString(),
      effort: json['effort'] == 'ultracode' ? 'xhigh' : json['effort']?.toString(),
      claudeWorkflow: json['claudeWorkflow'] == true || json['effort'] == 'ultracode',
      preferSubtasks: json['preferSubtasks'] == true,
      effectiveEffort: json['effectiveEffort']?.toString(),
      agent: json['agent']?.toString(),
      subagent: json['subagent'] == null
          ? null
          : SessionSubagent.fromJson(json['subagent']),
      deferred: json['deferred'] == true || json['pendingConfiguration'] is Map,
      pending: json['pendingConfiguration'] is Map
          ? SessionPendingConfiguration.fromJson(
              Map<String, dynamic>.from(json['pendingConfiguration'] as Map),
            )
          : null,
      changed: json['changed'] == true,
      reusedTarget: json['reusedTarget'] == true,
    );
  }
}

class Session {
  final String id;
  final String? dirId;
  final SessionCli cli;
  final SessionKind kind;
  final String? cliSessionId;
  final String? label;
  final String? model;
  final String?
  effectiveModel; // model actually used at spawn time (override > provider > /model default)
  final String? agyAccountId;
  final bool claudeWorkflow;
  final bool preferSubtasks;
  final String? effort; // Claude effort / Codex reasoning level override
  final String?
  effectiveEffort; // concrete effort / reasoning level used for display
  final String? rolePrompt;
  final String? provider; // cc-switch provider id; null = default login
  final SessionProviderSelection? providerSelection;
  final SessionSubagent?
  subagent; // Task-tool subagent provider+model override (claude-proxy)
  final String? agent; // Native --agent for Claude/OpenCode.
  final Map<SessionCli, SessionCliState> cliStates;
  final CliHandoff? pendingCliHandoff;

  /// 下轮才生效的那份配置（服务端 session 行里就有；null = 没有待应用的改动）。
  /// 任务列表/会话卡片按它显示用户**已经选好**的 CLI 与线路。
  final SessionPendingConfiguration? pending;
  final bool?
  streaming; // per-session stream mode (claude chat defaults true; server 2ad82ec)
  final String cwd;
  final DateTime createdAt;
  final bool active;
  final int clients;
  final DateTime? lastActivity;
  final String? type; // 'aux' for the special AuxQueue session
  final String? auxLabel;
  final String? taskBoundTaskId;

  /// 会话级「自动提交」（对齐 web 的 `#auto-commit-btn`）：每轮成功后若该轮
  /// 的勾选仍为真、且工作树确实有事可合，就自动 merge 回基分支。
  ///
  /// 服务端缺省是「开」（`create-record.js` 里是 `autoCommit !== false`），
  /// 所以这里也把「字段缺失」当成 true，而不是 false。
  final bool autoCommit;
  /// 会话级「自动同步」开关（空闲安全快进 + 发消息前无损 rebase；关闭即锁定当前基线）。
  final bool autoSync;

  Session({
    required this.id,
    this.dirId,
    this.cli = SessionCli.claude,
    this.kind = SessionKind.terminal,
    this.cliSessionId,
    this.label,
    this.model,
    this.effectiveModel,
    this.agyAccountId,
    this.claudeWorkflow = false,
    this.preferSubtasks = false,
    this.effort,
    this.effectiveEffort,
    this.rolePrompt,
    this.provider,
    this.providerSelection,
    this.subagent,
    this.agent,
    this.cliStates = const {},
    this.pendingCliHandoff,
    this.pending,
    this.streaming,
    this.cwd = '',
    required this.createdAt,
    this.active = false,
    this.clients = 0,
    this.lastActivity,
    this.type,
    this.auxLabel,
    this.taskBoundTaskId,
    this.autoCommit = true,
    this.autoSync = true,
  });

  factory Session.fromJson(Map<String, dynamic> json) {
    return Session(
      id: (json['id'] ?? '').toString(),
      dirId: json['dirId']?.toString(),
      cli: parseCli(json['cli']?.toString()),
      kind: _parseKind(json['kind']?.toString()),
      cliSessionId: json['cliSessionId']?.toString(),
      label: json['label']?.toString(),
      model: json['model']?.toString(),
      effectiveModel: json['effectiveModel']?.toString(),
      agyAccountId: (json['cliAccounts'] as Map?)?['agy']?.toString(),
      effort: json['effort'] == 'ultracode' ? 'xhigh' : json['effort']?.toString(),
      claudeWorkflow: json['claudeWorkflow'] == true || json['effort'] == 'ultracode',
      preferSubtasks: json['preferSubtasks'] == true,
      effectiveEffort: json['effectiveEffort']?.toString(),
      rolePrompt: json['rolePrompt']?.toString(),
      provider: json['provider']?.toString(),
      providerSelection: parseProviderSelection(json['providerSelection']),
      subagent: json['subagent'] == null
          ? null
          : SessionSubagent.fromJson(json['subagent']),
      agent: json['agent']?.toString(),
      cliStates: parseCliStates(json['cliStates']),
      pendingCliHandoff: json['pendingCliHandoff'] is Map
          ? CliHandoff.fromJson(json['pendingCliHandoff'] as Map)
          : null,
      pending: json['pendingConfiguration'] is Map
          ? SessionPendingConfiguration.fromJson(
              Map<String, dynamic>.from(json['pendingConfiguration'] as Map),
            )
          : null,
      streaming: json['streaming'] == null ? null : json['streaming'] == true,
      cwd: (json['cwd'] ?? '').toString(),
      createdAt: json['createdAt'] != null
          ? DateTime.tryParse(json['createdAt'].toString()) ?? DateTime.now()
          : DateTime.now(),
      active: json['active'] == true,
      clients: (json['clients'] as num?)?.toInt() ?? 0,
      lastActivity: json['lastActivity'] != null
          ? DateTime.tryParse(json['lastActivity'].toString())
          : null,
      type: json['type']?.toString(),
      auxLabel: json['label']?.toString(),
      taskBoundTaskId: json['taskBoundTaskId']?.toString(),
      autoCommit: json['autoCommit'] != false,
      autoSync: json['autoSync'] != false,
    );
  }

  bool get isAux => type == 'aux';

  /// Standard copyWith. Today used for live label updates (session_updated
  /// pushes a new label for a session already rendered in the fleet lists) —
  /// the model is immutable so a rename replaces the list entry instead of
  /// mutating it.
  Session copyWith({
    String? label,
    String? dirId,
    String? model,
    String? effort,
    String? provider,
    String? agent,
    bool? autoCommit,
    bool? autoSync,
  }) {
    return Session(
      id: id,
      dirId: dirId ?? this.dirId,
      cli: cli,
      kind: kind,
      cliSessionId: cliSessionId,
      label: label ?? this.label,
      model: model ?? this.model,
      effectiveModel: effectiveModel,
      agyAccountId: agyAccountId,
      effort: effort ?? this.effort,
      preferSubtasks: preferSubtasks,
      claudeWorkflow: claudeWorkflow,
      effectiveEffort: effectiveEffort,
      rolePrompt: rolePrompt,
      provider: provider ?? this.provider,
      providerSelection: providerSelection,
      subagent: subagent,
      agent: agent ?? this.agent,
      cliStates: cliStates,
      pendingCliHandoff: pendingCliHandoff,
      pending: pending,
      streaming: streaming,
      cwd: cwd,
      createdAt: createdAt,
      active: active,
      clients: clients,
      lastActivity: lastActivity,
      type: type,
      auxLabel: label ?? this.label,
      taskBoundTaskId: taskBoundTaskId,
      autoCommit: autoCommit ?? this.autoCommit,
      autoSync: autoSync ?? this.autoSync,
    );
  }

  bool get isCommander => type == 'commander';
  bool get isChat => kind == SessionKind.chat;
  bool get isTerminal => kind == SessionKind.terminal;

  String get displayName => id.length > 12 ? id.substring(0, 12) : id;
  String get shortCwd {
    if (cwd.isEmpty) return '/';
    final parts = cwd.split('/');
    return parts.last.isEmpty ? '/' : parts.last;
  }
}

/// A working directory (workspace). Holds multiple sessions of any cli/kind.
class Directory {
  final String id;
  final String name;
  final String path;
  final DateTime createdAt;
  final int claudeTerminalCount;
  final int claudeChatCount;
  final int codexTerminalCount;
  final int codexChatCount;
  final int opencodeTerminalCount;
  final int opencodeChatCount;
  final int zcodeTerminalCount;
  final int zcodeChatCount;
  final int qoderTerminalCount;
  final int qoderChatCount;
  final int piTerminalCount;
  final int piChatCount;
  final DirectoryPushState? pushState;

  Directory({
    required this.id,
    required this.name,
    required this.path,
    required this.createdAt,
    this.claudeTerminalCount = 0,
    this.claudeChatCount = 0,
    this.codexTerminalCount = 0,
    this.codexChatCount = 0,
    this.opencodeTerminalCount = 0,
    this.opencodeChatCount = 0,
    this.zcodeTerminalCount = 0,
    this.zcodeChatCount = 0,
    this.qoderTerminalCount = 0,
    this.qoderChatCount = 0,
    this.piTerminalCount = 0,
    this.piChatCount = 0,
    this.pushState,
  });

  factory Directory.fromJson(Map<String, dynamic> json) {
    final counts = (json['counts'] as Map<String, dynamic>?) ?? const {};
    return Directory(
      id: (json['id'] ?? '').toString(),
      name: (json['name'] ?? '').toString(),
      path: (json['path'] ?? '').toString(),
      createdAt: json['createdAt'] != null
          ? DateTime.tryParse(json['createdAt'].toString()) ?? DateTime.now()
          : DateTime.now(),
      claudeTerminalCount: (counts['claude_terminal'] as num?)?.toInt() ?? 0,
      claudeChatCount: (counts['claude_chat'] as num?)?.toInt() ?? 0,
      codexTerminalCount: (counts['codex_terminal'] as num?)?.toInt() ?? 0,
      codexChatCount: (counts['codex_chat'] as num?)?.toInt() ?? 0,
      opencodeTerminalCount:
          (counts['opencode_terminal'] as num?)?.toInt() ?? 0,
      opencodeChatCount: (counts['opencode_chat'] as num?)?.toInt() ?? 0,
      zcodeTerminalCount: (counts['zcode_terminal'] as num?)?.toInt() ?? 0,
      zcodeChatCount: (counts['zcode_chat'] as num?)?.toInt() ?? 0,
      qoderTerminalCount: (counts['qoder_terminal'] as num?)?.toInt() ?? 0,
      qoderChatCount: (counts['qoder_chat'] as num?)?.toInt() ?? 0,
      piTerminalCount: (counts['pi_terminal'] as num?)?.toInt() ?? 0,
      piChatCount: (counts['pi_chat'] as num?)?.toInt() ?? 0,
      pushState: json['pushState'] is Map
          ? DirectoryPushState.fromJson(
              (json['pushState'] as Map).cast<String, dynamic>(),
            )
          : null,
    );
  }

  int get totalSessions =>
      claudeTerminalCount +
      claudeChatCount +
      codexTerminalCount +
      codexChatCount +
      opencodeTerminalCount +
      opencodeChatCount +
      zcodeTerminalCount +
      zcodeChatCount +
      qoderTerminalCount +
      qoderChatCount +
      piTerminalCount +
      piChatCount;
}

class DirectoryPushState {
  final bool available;
  final bool hasRemote;
  final int ahead;
  final int behind;
  final int dirty;
  final String? remote;
  final String? remoteBranch;

  const DirectoryPushState({
    this.available = true,
    this.hasRemote = false,
    this.ahead = 0,
    this.behind = 0,
    this.dirty = 0,
    this.remote,
    this.remoteBranch,
  });

  factory DirectoryPushState.fromJson(Map<String, dynamic> json) {
    return DirectoryPushState(
      available: json['available'] != false,
      hasRemote: json['hasRemote'] == true,
      ahead: (json['ahead'] as num?)?.toInt() ?? 0,
      behind: (json['behind'] as num?)?.toInt() ?? 0,
      dirty: (json['dirty'] as num?)?.toInt() ?? 0,
      remote: json['remote']?.toString(),
      remoteBranch: json['remoteBranch']?.toString(),
    );
  }
}

/// 定时任务的一次触发记录（服务端 `task.runs`，最近的在前、有界）。
///
/// 「上次结果」只有一个格子，回答不了用户真正要问的问题：今天到底跑没跑、总共几次、
/// 哪一次失败、失败原因是什么。字段就为这几个问题而留，不做通用审计日志。
class CronRun {
  final int at; // epoch ms
  final String reason; // 'schedule'（到点）| 'manual'（点了立即运行）
  final String status; // 'ok' | 'queued' | 'error' | ...

  /// 失败原因原文（服务端已截断到 200 字符）。
  final String error;

  const CronRun({
    required this.at,
    this.reason = 'schedule',
    this.status = '',
    this.error = '',
  });

  bool get failed => status == 'error';

  /// 这一次的结局，列表里那一列说的话（与 Web 端 airSchedule* 文案同一套说法）。
  String get outcome {
    if (status == 'queued') return '已入队';
    if (status == 'ok') return '成功';
    return error.isNotEmpty ? error : '失败';
  }

  /// 谁触发的：定时到点，还是用户按的「立即运行」。
  String get source => reason == 'manual' ? '手动' : '定时';

  factory CronRun.fromJson(Map<String, dynamic> json) => CronRun(
    // 时间戳只在是真数字时才算数：脏数据宁可说「—」，也不许在解析里抛异常把
    // 整张规则表带崩（面板会连一条规则都显示不出来）。
    at: json['at'] is num ? (json['at'] as num).toInt() : 0,
    reason: (json['reason'] ?? 'schedule').toString(),
    status: (json['status'] ?? '').toString(),
    error: (json['error'] ?? '').toString(),
  );
}

/// A multicc-native scheduled (cron) task. Mirrors the `toView` shape returned
/// by the server's /api/cron endpoints (see cron-tasks.js).
///
/// Since the Air rework a rule is not a lone timer: every rule owns exactly one
/// fixed Air task, and the runs are delivered into that task. [taskId] is that
/// binding; [taskBindingError] says why it is broken when it is. The runtime
/// fields ([provider] / [model] / [effort]) come from the fixed task, not from
/// the rule — hence they can be null before the binding exists.
class CronTask {
  final String id;
  final String name;
  final String dirId;
  final String dirName;
  final String cli; // 'claude' | 'codex'
  final String? provider;
  final String? model;
  final String? effort;
  final String prompt;
  final String
  cron; // 5-field expression: minute hour day-of-month month day-of-week
  final bool enabled;
  final String createdBy;
  final int? lastRunAt; // epoch ms
  final String? lastStatus; // 'ok' | 'queued' | 'error' | null
  final String lastError;
  final int runCount;

  /// 最近的触发记录（服务端回放上限 10 条，最近的在前）。旧服务端没有这一格时是空表，
  /// 界面照旧只报「上次结果」—— 编不出历史就不摆一个空壳。
  final List<CronRun> runs;

  final int? nextRunAt; // epoch ms

  /// 这条规则的固定 Air 任务。null 表示绑定还没建立起来。
  final String? taskId;

  /// Fixed task's title (falls back to the rule name server-side).
  final String taskTitle;
  final String taskStatus;
  final bool taskReadOnly;
  final String taskBindingError;

  CronTask({
    required this.id,
    required this.name,
    required this.dirId,
    required this.dirName,
    required this.cli,
    required this.prompt,
    required this.cron,
    required this.enabled,
    this.provider,
    this.model,
    this.effort,
    this.createdBy = 'user',
    this.lastRunAt,
    this.lastStatus,
    this.lastError = '',
    this.runCount = 0,
    this.runs = const <CronRun>[],
    this.nextRunAt,
    this.taskId,
    this.taskTitle = '',
    this.taskStatus = '',
    this.taskReadOnly = false,
    this.taskBindingError = '',
  });

  factory CronTask.fromJson(Map<String, dynamic> json) => CronTask(
    id: (json['id'] ?? '').toString(),
    name: (json['name'] ?? '').toString(),
    dirId: (json['dirId'] ?? '').toString(),
    dirName: (json['dirName'] ?? '').toString(),
    cli: (json['cli'] ?? 'claude').toString(),
    provider: json['provider']?.toString(),
    model: json['model']?.toString(),
    effort: json['effort']?.toString(),
    prompt: (json['prompt'] ?? '').toString(),
    cron: (json['cron'] ?? '').toString(),
    enabled: json['enabled'] == true,
    createdBy: (json['createdBy'] ?? 'user').toString(),
    lastRunAt: (json['lastRunAt'] as num?)?.toInt(),
    lastStatus: json['lastStatus']?.toString(),
    lastError: (json['lastError'] ?? '').toString(),
    runCount: (json['runCount'] as num?)?.toInt() ?? 0,
    runs:
        (json['recentRuns'] as List?)
            ?.whereType<Map>()
            .map((entry) => CronRun.fromJson(Map<String, dynamic>.from(entry)))
            .toList(growable: false) ??
        const <CronRun>[],
    nextRunAt: (json['nextRunAt'] as num?)?.toInt(),
    taskId: json['taskId']?.toString(),
    taskTitle: (json['taskTitle'] ?? '').toString(),
    taskStatus: (json['taskStatus'] ?? '').toString(),
    taskReadOnly: json['taskReadOnly'] == true,
    taskBindingError: (json['taskBindingError'] ?? '').toString(),
  );
}
