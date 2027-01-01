import 'dart:convert';
import 'package:http/http.dart' as http;

import '../models/git_commit.dart';
import '../models/message.dart';
import '../models/unattended_state.dart';
import 'settings_service.dart';

Map<String, dynamic> sessionAIConfigPatchBody({
  required String provider,
  required String model,
  required String effort,
  bool? claudeWorkflow,
  bool? preferSubtasks,
  SessionProviderSelection? providerSelection,
  SessionSubagent? subagent,
  bool clearSubagent = false,
  String? agent,
  Map<String, String?>? cliAccounts,
}) {
  final body = <String, dynamic>{
    'provider': provider,
    // Always present: a manual selection explicitly clears a previous Auto
    // pool instead of accidentally leaving it active on the server.
    'providerSelection': providerSelection?.toJson(),
    'model': model,
    'effort': effort,
    if (claudeWorkflow != null) 'claudeWorkflow': claudeWorkflow,
    if (preferSubtasks != null) 'preferSubtasks': preferSubtasks,
  };
  if (agent != null) body['agent'] = agent;
  if (cliAccounts != null && cliAccounts.isNotEmpty) {
    body['cliAccounts'] = cliAccounts;
  }
  if (clearSubagent) {
    body['subagent'] = null;
  } else if (subagent != null && !subagent.isEmpty) {
    body['subagent'] = subagent.toJson();
    // 面板判定「跟随全局默认、用户没动」才会带 inherited：明说出来，切车道时
    // switch-cli 刚套上的家族默认原样存回去仍算继承（与 web 的 subagentInherited
    // 同一个字段），不会被降成单独设置。
    if (subagent.inherited) body['subagentInherited'] = true;
  }
  return body;
}

/// 删除会话被工作区安全规则挡下（服务端 409，reasons 里带 dirty / unmerged，见
/// `src/routes/session-lifecycle.js` 与 `destroySessionCascade`）。这不代表删不掉：
/// 界面把风险说清楚、用户同意后再带 `force` 重来 —— 和 Web 那条删除一个规矩。
class SessionDeleteBlockedException implements Exception {
  SessionDeleteBlockedException(this.message, this.reasons);

  final String message;
  final List<String> reasons;

  bool get referenced => reasons.contains('task_history_referenced');
  bool get dirty => reasons.contains('dirty');
  bool get unmerged => reasons.contains('unmerged');

  @override
  String toString() => message;
}

class SessionService {
  final SettingsService settings;

  /// Injectable for tests (MockClient); production callers leave it null and
  /// requests go through the package-level `http` functions as before.
  final http.Client? httpClient;

  SessionService({required this.settings, this.httpClient});

  Map<String, String> get _headers {
    final h = <String, String>{'Content-Type': 'application/json'};
    if (settings.token.isNotEmpty) {
      h['X-Access-Token'] = settings.token;
    }
    return h;
  }

  String _url(String path) => settings.buildHttpUrl(path);

  // ── Sessions ──────────────────────────────────────────────────────────────

  Future<List<Session>> fetchSessions() async {
    final uri = Uri.parse(_url('/api/sessions'));
    final client = httpClient;
    final res =
        await (client != null
                ? client.get(uri, headers: _headers)
                : http.get(uri, headers: _headers))
            .timeout(const Duration(seconds: 10));
    if (res.statusCode != 200) throw Exception('${res.statusCode}');
    final list = jsonDecode(utf8.decode(res.bodyBytes)) as List;
    return list
        .map((j) => Session.fromJson(j as Map<String, dynamic>))
        .toList();
  }

  /// P3 · task-bound hidden sessions (任务专属隐藏会话) are ordinary chat
  /// sessions 1:1-owned by a board task: fleet-hidden but directly
  /// addressable. Resolve one by id for the "open full chat" handoff. The
  /// gate is deliberately the server marker, not "any id resolves": aux /
  /// gateway / execution-slot records must never open through the fleet-miss
  /// path (slots are 404-grade by design and stay that way). Fails soft to
  /// null on any error — the caller then keeps its legacy behaviour.
  Future<Session?> fetchTaskBoundSession(String id) async {
    final uri = Uri.parse(_url('/api/sessions/${Uri.encodeComponent(id)}'));
    try {
      final client = httpClient;
      final res =
          await (client != null
                  ? client.get(uri, headers: _headers)
                  : http.get(uri, headers: _headers))
              .timeout(const Duration(seconds: 10));
      if (res.statusCode != 200) return null;
      final j = (jsonDecode(utf8.decode(res.bodyBytes)) as Map)
          .cast<String, dynamic>();
      final marker = j['taskBoundTaskId'];
      if (marker is! String || marker.isEmpty) return null;
      return Session(
        id: (j['id'] ?? id).toString(),
        dirId: j['dirId']?.toString(),
        label: j['label']?.toString(),
        cli: parseCli(j['cli']?.toString()),
        kind: SessionKind.chat,
        cwd: j['cwd']?.toString() ?? '',
        createdAt:
            DateTime.tryParse(j['createdAt']?.toString() ?? '') ??
            DateTime.now(),
        taskBoundTaskId: marker,
        autoCommit: j['autoCommit'] != false,
        autoSync: j['autoSync'] != false,
      );
    } catch (_) {
      return null;
    }
  }

  /// Best-effort visit/seen signal when jumping straight into a task-bound
  /// session (e.g. from an OS notification tap) so the server clears
  /// `task.attention` just like opening the task from the Air list.
  Future<void> markTaskVisited(String taskId) async {
    if (taskId.isEmpty) return;
    final uri = Uri.parse(
      _url('/api/air/tasks/${Uri.encodeComponent(taskId)}/open'),
    );
    try {
      final client = httpClient;
      await (client != null
              ? client.get(uri, headers: _headers)
              : http.get(uri, headers: _headers))
          .timeout(const Duration(seconds: 10));
    } catch (_) {}
  }

  Future<SessionCliConfig> fetchSessionCliConfig(String id) async {
    final res = await http
        .get(Uri.parse(_url('/api/sessions/$id')), headers: _headers)
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    return SessionCliConfig.fromJson(
      jsonDecode(res.body) as Map<String, dynamic>,
    );
  }

  Future<SessionCliConfig> switchSessionCli(
    String id,
    SessionCli cli, {
    bool fresh = false,
  }) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/sessions/$id/switch-cli')),
          headers: _headers,
          body: jsonEncode({'cli': cli.name, 'fresh': fresh}),
        )
        .timeout(const Duration(seconds: 20));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    return SessionCliConfig.fromJson(
      jsonDecode(res.body) as Map<String, dynamic>,
    );
  }

  // ── CLI install (three-endpoint contract shared with web/CLI) ──────────────

  /// Fetch install specs for all supported CLIs. Returns the parsed response
  /// map `{ok, specs:{<family>:{auto, command?, display?, manual?}}, availability:{<lane>:{available}}}`
  /// — `specs` is keyed by **family** (the upgrade unit is the family's CLI
  /// artifact; see cli_display.dart's `cliFamilyOf`), `availability` by lane
  /// (whether a given id can be spawned). On HTTP error sets `ok: false` +
  /// `error` so callers can degrade gracefully.
  Future<Map<String, dynamic>> fetchCliInstallSpecs() async {
    // 走可注入的 [httpClient]（同本文件 fetchTaskBoundSession 的写法）：控制台的
    // 首启配置卡在「一个 CLI 都没装」时要拿这份命令，widget 测试靠它 stub 掉 wire。
    final client = httpClient;
    final uri = Uri.parse(_url('/api/cli/install-specs'));
    final res =
        await (client != null
                ? client.get(uri, headers: _headers)
                : http.get(uri, headers: _headers))
            .timeout(const Duration(seconds: 10));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  /// Kick off an install for [cli]. Returns the whole parsed response map so
  /// the caller can branch on status: 200 already-installed, 202 started
  /// (jobId), 400 unsupported/manual, 409 already-running (jobId). The HTTP
  /// statusCode is folded into the map as `statusCode` for that branching.
  Future<Map<String, dynamic>> installCli(String cli) async {
    final res = await http
        .post(Uri.parse(_url('/api/cli/$cli/install')), headers: _headers)
        .timeout(const Duration(seconds: 10));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    map['statusCode'] = res.statusCode;
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  /// Poll the status of an install job. Returns `{ok, job:{id, cli, status,
  /// command, startedAt, endedAt, exitCode, error, logTail}}` plus an
  /// `availability` map (keyed by CLI name, each `{available}`). On HTTP
  /// error (e.g. 404 unknown job) sets `ok: false` + `error`.
  Future<Map<String, dynamic>> fetchCliInstallStatus(String jobId) async {
    final res = await http
        .get(
          Uri.parse(_url('/api/cli/install-status/$jobId')),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 10));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  /// 删除会话（`DELETE /api/sessions/:id`）。
  ///
  /// [force] 只用于「工作区里有未提交改动 / 未合入的提交」这种被安全规则挡下的
  /// 情况：服务端默认拒绝（409 + reasons），界面先问一次再带 force 重来。挡住时抛
  /// [SessionDeleteBlockedException]，调用方据此决定要不要二次确认；其余失败照旧
  /// 抛普通异常。
  Future<void> deleteSession(String id, {bool force = false}) async {
    final res = await http
        .delete(
          Uri.parse(_url('/api/sessions/$id${force ? '?force=1' : ''}')),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode < 400) return;
    final body = _tryParseJson(res.body);
    final reasons = ((body?['reasons'] as List?) ?? const [])
        .map((e) => '$e')
        .toList();
    final message = body?['error']?.toString() ?? '${res.statusCode}';
    if (reasons.any(
      (reason) =>
          reason == 'dirty' ||
          reason == 'unmerged' ||
          reason == 'task_history_referenced',
    )) {
      throw SessionDeleteBlockedException(message, reasons);
    }
    throw Exception(message);
  }

  /// Terminal-only: kills the tmux session and respawns the CLI with a fresh
  /// conversation. The server rejects chat sessions here — they use
  /// [restartSpawn], which has the opposite conversation semantics.
  Future<void> restartSession(String id) async {
    final res = await http
        .post(Uri.parse(_url('/api/sessions/$id/restart')), headers: _headers)
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) throw Exception('${res.statusCode}');
  }

  /// Chat-only: destroys the CLI process and the server-side runtime state that
  /// outlives it, so a session wedged mid-turn can be recovered without losing
  /// the conversation — the next message respawns against the same native
  /// session. Returns the server's `before` snapshot of what was torn down.
  Future<Map<String, dynamic>> restartSpawn(String id) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/sessions/$id/restart-spawn')),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 15));
    var map = <String, dynamic>{};
    try {
      final body = jsonDecode(res.body);
      if (body is Map<String, dynamic>) map = body;
    } catch (_) {
      // A tunnel or proxy can answer with HTML; fall through to the status code.
    }
    if (res.statusCode >= 400) {
      throw Exception(map['error'] ?? '${res.statusCode}');
    }
    return map;
  }

  /// Merge a session's worktree branch back into the directory's base branch.
  /// Returns the parsed server response. On conflict (409) the result map
  /// contains `ok: false` and a `conflicts` list.
  Future<Map<String, dynamic>> mergeSession(String id) async {
    final res = await http
        .post(Uri.parse(_url('/api/sessions/$id/merge')), headers: _headers)
        .timeout(const Duration(seconds: 30));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  /// 原生上下文的水位（web 的 `showContextLevel` →
  /// `GET /api/sessions/:id/context-level?plan=1`）。
  ///
  /// `?plan=1` 会额外跑一次强制的 dry-run 整理，代价是 O(文件大小)，所以只有
  /// 用户主动点「查看上下文水位」时才带 —— 这是个只读接口，不会改写转录。
  /// 服务端返回的字段原样带回，翻译成人话交给调用方（两端的措辞要一致）。
  Future<Map<String, dynamic>> fetchContextLevel(
    String id, {
    bool plan = true,
  }) async {
    final res = await http
        .get(
          Uri.parse(
            _url('/api/sessions/$id/context-level${plan ? '?plan=1' : ''}'),
          ),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 30));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  /// Sync: pull the base branch INTO this session's worktree (catch a stale
  /// worktree up to main). Inverse of mergeSession. The HTTP statusCode is
  /// folded into the map as `statusCode` so callers can branch on 409
  /// (conflict / dirty / blocked / missing worktree) vs other failures.
  Future<Map<String, dynamic>> syncSession(String id) async {
    final client = httpClient;
    final uri = Uri.parse(_url('/api/sessions/$id/sync'));
    final res = await (client != null
            ? client.post(uri, headers: _headers)
            : http.post(uri, headers: _headers))
        .timeout(const Duration(seconds: 30));
    Map<String, dynamic> map;
    try {
      final body = jsonDecode(res.body);
      map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    } catch (_) {
      if (res.statusCode < 400) rethrow;
      map = <String, dynamic>{};
    }
    map['statusCode'] = res.statusCode;
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  /// Resolve an in-progress rebase: 'continue' marks conflicts resolved and
  /// proceeds; 'abort' rolls the worktree back to the pre-rebase state. Mirrors
  /// web manage's rebase-resolve flow. On remaining conflicts (409) the result
  /// map carries `ok: false` and an updated `conflicts` list.
  Future<Map<String, dynamic>> rebaseSession(
    String id, {
    String action = 'continue',
  }) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/sessions/$id/rebase')),
          headers: _headers,
          body: jsonEncode({'action': action}),
        )
        .timeout(const Duration(seconds: 30));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  /// Relocate a session to a different directory: drops the old worktree and
  /// creates a fresh one in the target directory's repo. The session keeps its
  /// id but its worktreePath/branch/dirId change. Used when a session's work
  /// belongs under a different project.
  Future<Map<String, dynamic>> relocateSession(
    String id,
    String targetDirId,
  ) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/sessions/$id/relocate')),
          headers: _headers,
          body: jsonEncode({'dirId': targetDirId}),
        )
        .timeout(const Duration(seconds: 30));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  /// Fetch the worktree diff against the directory's base branch. Returns the
  /// parsed server response: `{branch, baseBranch, stat, diff, truncated,
  /// mergeState, error}`. On HTTP error sets `ok: false` + `error`.
  Future<Map<String, dynamic>> fetchDiff(String id) async {
    final res = await http
        .get(Uri.parse(_url('/api/sessions/$id/diff')), headers: _headers)
        .timeout(const Duration(seconds: 20));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  /// Fetch the worktree diff file list against the directory's base branch.
  /// Returns `{baseBranch, branch, files:[{path, oldPath, status, additions,
  /// deletions, binary}], totalFiles, totalAdditions, totalDeletions,
  /// truncated, mergeState, error}`. On HTTP error sets `ok: false` + `error`.
  Future<Map<String, dynamic>> fetchDiffFiles(String id) async {
    final res = await http
        .get(Uri.parse(_url('/api/sessions/$id/diff/files')), headers: _headers)
        .timeout(const Duration(seconds: 20));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  /// Fetch the unified-diff patch for a single file. Returns `{path, patch,
  /// truncated, error}`. `patch` is the raw `git diff --no-color BASE -- path`
  /// text (with `diff --git` header), truncated to 256KB. On HTTP error sets
  /// `ok: false` + `error`.
  Future<Map<String, dynamic>> fetchFileDiff(String id, String path) async {
    final res = await http
        .get(
          Uri.parse(
            _url(
              '/api/sessions/$id/diff/file?path=${Uri.encodeQueryComponent(path)}',
            ),
          ),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 20));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  /// Enqueue an aux AI task. Body: `{id, type, prompt, meta}`. Returns
  /// `{ok, result, error, taskId}`. Pass a [client] so the caller can close it
  /// to cancel the in-flight request (the resulting http.ClientException is
  /// rethrown so the caller can identify it as a cancellation). Timeout 130s
  /// (the aux queue may wait behind other tasks).
  Future<Map<String, dynamic>> enqueueAux({
    required String id,
    required String type,
    required String prompt,
    Map<String, dynamic>? meta,
    http.Client? client,
  }) async {
    final c = client ?? http.Client();
    final ownsClient = client == null;
    final body = <String, dynamic>{'id': id, 'type': type, 'prompt': prompt};
    if (meta != null) body['meta'] = meta;
    try {
      final res = await c
          .post(
            Uri.parse(_url('/api/aux/enqueue')),
            headers: _headers,
            body: jsonEncode(body),
          )
          .timeout(const Duration(seconds: 130));
      final parsed = jsonDecode(res.body);
      final map = parsed is Map<String, dynamic> ? parsed : <String, dynamic>{};
      if (res.statusCode >= 400) {
        map['ok'] = false;
        map['error'] ??= '${res.statusCode}';
      }
      return map;
    } finally {
      if (ownsClient) c.close();
    }
  }

  /// Cancel an aux task by id. Best-effort: swallows all errors. Idempotent
  /// (server always returns `{ok: true}`). Missing/empty id is a no-op.
  Future<void> cancelAux(String taskId) async {
    if (taskId.isEmpty) return;
    try {
      await http
          .post(
            Uri.parse(_url('/api/aux/cancel')),
            headers: _headers,
            body: jsonEncode({'id': taskId}),
          )
          .timeout(const Duration(seconds: 5));
    } catch (_) {
      // Best-effort cancel; ignore.
    }
  }

  Future<Map<String, dynamic>> fetchMergeStatus(String id) async {
    final res = await http
        .get(
          Uri.parse(_url('/api/sessions/$id/merge-status')),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 10));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  // Transport-level liveness for one session: {state: working|idle|stalled,
  // reason, silentMs, phase}. Used by the chat header pill to tell "working"
  // from "idle" and "stalled" at a glance.
  Future<Map<String, dynamic>> fetchLiveness(String id) async {
    final res = await http
        .get(Uri.parse(_url('/api/sessions/$id/liveness')), headers: _headers)
        .timeout(const Duration(seconds: 10));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['state'] = 'unknown';
      map['error'] ??= '${res.statusCode}';
    }
    return map;
  }

  /// Leave a passive note for another session in the same directory. The note
  /// is delivered to the target agent at the start of its next chat turn.
  Future<void> postNote({
    required String fromSessionId,
    required String toSessionId,
    required String body,
  }) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/sessions/$fromSessionId/notes')),
          headers: _headers,
          body: jsonEncode({'toSessionId': toSessionId, 'body': body}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// Switch the model of an existing claude session. Empty string = follow
  /// the server-side /model default. Chat sessions pick it up next turn.
  Future<void> updateSessionModel(String id, String model) async {
    final res = await http
        .patch(
          Uri.parse(_url('/api/sessions/$id')),
          headers: _headers,
          body: jsonEncode({'model': model}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// Switch Claude Code effort for a session. Empty string = follow default.
  /// Supported values: low, medium, high, xhigh, max.
  Future<void> updateSessionEffort(String id, String effort) async {
    final res = await http
        .patch(
          Uri.parse(_url('/api/sessions/$id')),
          headers: _headers,
          body: jsonEncode({'effort': effort}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  Future<SmartTierNudge?> updateSmartTierNudge(
    String id,
    SmartTierNudge? nudge,
  ) async {
    final uri = Uri.parse(_url('/api/sessions/${Uri.encodeComponent(id)}'));
    final body = jsonEncode({'smartTierNudge': nudge?.name});
    final client = httpClient;
    final res = await (client != null
            ? client.patch(uri, headers: _headers, body: body)
            : http.patch(uri, headers: _headers, body: body))
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      throw Exception(_tryParseError(res.body) ?? '${res.statusCode}');
    }
    final record = jsonDecode(res.body) as Map<String, dynamic>;
    return SmartTierNudge.fromJson(record['smartTierNudge']);
  }

  /// Switch provider, model and effort/reasoning level together.
  /// Optionally also set/clear the per-session subagent override in the same
  /// atomic PATCH (subagent = null + clearSubagent = true → server stores null
  /// = 随主).
  Future<void> updateSessionAIConfig(
    String id, {
    required String provider,
    required String model,
    required String effort,
    bool? claudeWorkflow,
    bool? preferSubtasks,
    SessionProviderSelection? providerSelection,
    SessionSubagent? subagent,
    bool clearSubagent = false,
    String? agent,
    Map<String, String?>? cliAccounts,
  }) async {
    final body = sessionAIConfigPatchBody(
      provider: provider,
      providerSelection: providerSelection,
      model: model,
      effort: effort,
      claudeWorkflow: claudeWorkflow,
      preferSubtasks: preferSubtasks,
      subagent: subagent,
      clearSubagent: clearSubagent,
      agent: agent,
      cliAccounts: cliAccounts,
    );
    // 服务端本身几十毫秒就回；放宽到 30s 是给慢隧道/弱网留余量 —— 超时只代表
    // 「没等到回执」，不代表没改成，调用方会按幂等重发一次。
    final client = httpClient;
    final uri = Uri.parse(_url('/api/sessions/$id'));
    final res = await (client != null
            ? client.patch(uri, headers: _headers, body: jsonEncode(body))
            : http.patch(uri, headers: _headers, body: jsonEncode(body)))
        .timeout(const Duration(seconds: 30));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// Switch the per-session provider (cc-switch). Empty string clears the
  /// override → the session falls back to the default login / subscription.
  /// Applies on the next chat turn. Returns the updated model that the server
  /// auto-filled from the new provider's model list (null if the provider
  /// supplies its own default via env).
  Future<String?> updateSessionProvider(String id, String provider) async {
    final res = await http
        .patch(
          Uri.parse(_url('/api/sessions/$id')),
          headers: _headers,
          body: jsonEncode({'provider': provider, 'providerSelection': null}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    try {
      final body = jsonDecode(res.body) as Map<String, dynamic>;
      final m = body['model'];
      return (m is String && m.isNotEmpty) ? m : null;
    } catch (_) {
      return null;
    }
  }

  /// Set the per-session role prompt (system prompt override). Empty string
  /// clears the override → the session inherits the directory default. Applies
  /// on the next chat turn.
  Future<void> updateSessionRolePrompt(String id, String rolePrompt) async {
    final res = await http
        .patch(
          Uri.parse(_url('/api/sessions/$id')),
          headers: _headers,
          body: jsonEncode({'rolePrompt': rolePrompt}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// Read the session's current distilled memory fresh (the aux AI may have
  /// updated it since the dashboard list was loaded).
  Future<String> fetchSessionMemory(String id) async {
    final res = await http
        .get(Uri.parse(_url('/api/sessions/$id')), headers: _headers)
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) return '';
    try {
      final j = jsonDecode(utf8.decode(res.bodyBytes)) as Map<String, dynamic>;
      return (j['memory'] ?? '').toString();
    } catch (_) {
      return '';
    }
  }

  Future<void> updateSessionMemory(String id, String memory) async {
    final res = await http
        .patch(
          Uri.parse(_url('/api/sessions/$id')),
          headers: _headers,
          body: jsonEncode({'memory': memory}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// 会话级「自动提交」开关（对齐 web 的 `updateAutoCommitBtn` + PATCH）。
  ///
  /// body 的键名必须是驼峰 `autoCommit` —— 服务端白名单里是这个名字
  /// （`src/routes/session-profile.js`），写成下划线会被静默忽略、开关看着
  /// 点了但根本不生效。
  Future<void> updateSessionAutoCommit(String id, bool value) async {
    final res = await http
        .patch(
          Uri.parse(_url('/api/sessions/$id')),
          headers: _headers,
          body: jsonEncode({'autoCommit': value}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// 会话级「自动同步」开关（关闭即锁定当前基线，不做自动快进/rebase）。
  Future<void> updateSessionAutoSync(String id, bool value) async {
    final res = await http
        .patch(
          Uri.parse(_url('/api/sessions/$id')),
          headers: _headers,
          body: jsonEncode({'autoSync': value}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  // ── Folder-based memory library (own + shared .md files) ───────────────────
  // Mirrors the web openMemoryEditor(): GET returns {own:{dir,primary,files},
  // shared:{dir,files}, legacy}; each file in `files` is {name, content}.

  Future<Map<String, dynamic>> fetchSessionMemoryFiles(String id) async {
    final res = await http
        .get(Uri.parse(_url('/api/sessions/$id/memory')), headers: _headers)
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    return jsonDecode(utf8.decode(res.bodyBytes)) as Map<String, dynamic>;
  }

  /// Create or overwrite one memory file. Returns the refreshed file list
  /// (each {name, content}) the server echoes back.
  Future<List<Map<String, dynamic>>> putMemoryFile(
    String id, {
    required String scope,
    required String name,
    required String content,
  }) async {
    final res = await http
        .put(
          Uri.parse(_url('/api/sessions/$id/memory')),
          headers: _headers,
          body: jsonEncode({'scope': scope, 'name': name, 'content': content}),
        )
        .timeout(const Duration(seconds: 15));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    final data = jsonDecode(res.body) as Map<String, dynamic>;
    final list = (data['files'] as List? ?? []);
    return list.map((e) => (e as Map).cast<String, dynamic>()).toList();
  }

  /// Delete one memory file. Returns the refreshed file list.
  Future<List<Map<String, dynamic>>> deleteMemoryFile(
    String id, {
    required String scope,
    required String name,
  }) async {
    final res = await http
        .delete(
          Uri.parse(_url('/api/sessions/$id/memory')),
          headers: _headers,
          body: jsonEncode({'scope': scope, 'name': name}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    final data = jsonDecode(res.body) as Map<String, dynamic>;
    final list = (data['files'] as List? ?? []);
    return list.map((e) => (e as Map).cast<String, dynamic>()).toList();
  }

  /// List all active shares for a session.
  Future<List<Map<String, dynamic>>> listShares(String id) async {
    final res = await http
        .get(Uri.parse(_url('/api/sessions/$id/shares')), headers: _headers)
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    final data = jsonDecode(res.body) as Map<String, dynamic>;
    final list = (data['shares'] as List? ?? []);
    return list.map((e) => (e as Map).cast<String, dynamic>()).toList();
  }

  /// Revoke (delete) a share by its token.
  Future<void> deleteShare(String sessionId, String token) async {
    final res = await http
        .delete(
          Uri.parse(_url('/api/sessions/$sessionId/share/$token')),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// Delete a single message from this session's persisted chat history.
  /// Display-history only: the CLI's own transcript/context is not rewritten,
  /// so the model may still "remember" the content. The server broadcasts
  /// chat_msg_deleted afterwards, so callers may also remove it locally and
  /// rely on the broadcast being a no-op idempotent refresh.
  Future<void> deleteMessage(String sessionId, String msgId) async {
    final res = await http
        .delete(
          Uri.parse(_url('/api/sessions/$sessionId/messages/$msgId')),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// Fork a session at [atMessageId] (or at the latest message if null).
  /// Current gateways include the new chat record, even when it is task-bound
  /// and therefore absent from the session list.
  Future<({String id, Session? session})> forkSession(
    String sessionId, {
    String? atMessageId,
    String? configurationSessionId,
  }) async {
    final body = <String, dynamic>{};
    if (atMessageId != null && atMessageId.isNotEmpty) {
      body['atMessageId'] = atMessageId;
    }
    if (configurationSessionId != null) {
      body['configurationSessionId'] = configurationSessionId;
    }
    final uri = Uri.parse(
      _url('/api/sessions/${Uri.encodeComponent(sessionId)}/fork'),
    );
    final client = httpClient;
    final encodedBody = jsonEncode(body);
    final res =
        await (client != null
                ? client.post(uri, headers: _headers, body: encodedBody)
                : http.post(uri, headers: _headers, body: encodedBody))
            .timeout(const Duration(seconds: 20));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    final d = jsonDecode(utf8.decode(res.bodyBytes)) as Map<String, dynamic>;
    final newId = (d['sessionId'] ?? d['id'])?.toString();
    if (newId == null || newId.isEmpty) {
      throw Exception('missing forked session id');
    }
    final record = d['session'];
    final session = record is Map<String, dynamic> && record['kind'] == 'chat'
        ? Session.fromJson({...record, 'id': newId})
        : null;
    return (id: newId, session: session);
  }

  Future<Map<String, dynamic>> createShare(
    String id, {
    required String access,
    String? password,
    int? expiresAt,
  }) async {
    // 链接根域用 App 当前连接的服务器地址（含 https），与服务器保持一致。
    final body = <String, dynamic>{
      'access': access,
      'publicBaseUrl': _url(''),
    };
    if (password != null && password.isNotEmpty) body['password'] = password;
    if (expiresAt != null) body['expiresAt'] = expiresAt;
    final res = await http
        .post(
          Uri.parse(_url('/api/sessions/$id/share')),
          headers: _headers,
          body: jsonEncode(body),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    return jsonDecode(res.body) as Map<String, dynamic>;
  }

  /// Fetch the persisted chat history for a session. Returns the raw message
  /// maps (role/content/ts/tools/cost) in their server-side order — the index
  /// of each entry is the authoritative index for [shareMessages].
  Future<List<Map<String, dynamic>>> fetchHistory(String id) async {
    final res = await http
        .get(Uri.parse(_url('/api/sessions/$id/history')), headers: _headers)
        .timeout(const Duration(seconds: 15));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    final data = jsonDecode(res.body) as Map<String, dynamic>;
    final list = (data['messages'] as List? ?? []);
    return list.map((e) => (e as Map).cast<String, dynamic>()).toList();
  }

  /// Fetch a window of history centered on [messageId] from
  /// `GET /api/sessions/:id/history?around=<messageId>`. Used by the deep-link
  /// focus flow (task-board message -> open chat scrolled to that message): the
  /// server returns the page containing the target plus `found` / `hasMore` /
  /// `hasNewer` flags. `found` is false when the message was trimmed from
  /// history. The raw message maps reuse [ChatMessage.fromHistory] at the call
  /// site, the same parser as [fetchHistory].
  Future<
    ({
      List<Map<String, dynamic>> messages,
      bool found,
      bool hasMore,
      bool hasNewer,
    })
  >
  fetchHistoryAround(
    String sessionId,
    String messageId, {
    bool historyArchive = false,
  }) async {
    final res = await http
        .get(
          Uri.parse(
            _url(
              '/api/sessions/${Uri.encodeComponent(sessionId)}/history'
              '?around=${Uri.encodeQueryComponent(messageId)}&historyScope=${historyArchive ? 'archive' : 'display'}',
            ),
          ),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 15));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    final data = jsonDecode(res.body) as Map<String, dynamic>;
    final list = (data['messages'] as List? ?? []);
    return (
      messages: list.map((e) => (e as Map).cast<String, dynamic>()).toList(),
      found: data['found'] == true,
      hasMore: data['hasMore'] == true,
      hasNewer: data['hasNewer'] == true,
    );
  }

  /// Create a read-only snapshot share of selected messages (by index into the
  /// session history). Returns the share record incl. `url`.
  Future<Map<String, dynamic>> shareMessages(
    String id, {
    required List<int> indices,
    String? password,
    String? label,
  }) async {
    final body = <String, dynamic>{'indices': indices};
    if (password != null && password.isNotEmpty) body['password'] = password;
    if (label != null && label.isNotEmpty) body['label'] = label;
    final res = await http
        .post(
          Uri.parse(_url('/api/sessions/$id/share-messages')),
          headers: _headers,
          body: jsonEncode(body),
        )
        .timeout(const Duration(seconds: 15));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    return jsonDecode(res.body) as Map<String, dynamic>;
  }

  Future<void> updateSessionLabel(String id, String? label) async {
    final res = await http
        .patch(
          Uri.parse(_url('/api/sessions/$id')),
          headers: _headers,
          body: jsonEncode({'label': label ?? ''}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// 手动了结一条「等待用户回答」的提问（web 的 `#pending-user-input-dismiss`
  /// 「已解决 / 忽略」走的就是这个接口）：不发送回答、不继续原任务，只把这条
  /// 历史或已处理的问题从等待态里放出来。
  ///
  /// 服务端的 409 带 `{ok:false, code}`——会话还在跑、提问已变化、还有外部任务
  /// 在等——那是给人看的结论而不是传输故障，所以和 200 一样原样返回给调用方，
  /// 说法由界面决定；只有 5xx 才算传输层出错。
  Future<Map<String, dynamic>> dismissUserInput(
    String id,
    String requestId,
  ) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/sessions/$id/user-input/dismiss')),
          headers: _headers,
          body: jsonEncode({'requestId': requestId}),
        )
        .timeout(const Duration(seconds: 15));
    if (res.statusCode >= 500) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    final decoded = jsonDecode(res.body);
    return decoded is Map<String, dynamic> ? decoded : <String, dynamic>{};
  }

  /// 把安全弹窗里填写的值直存服务端保险箱（web 的 chat-secret-submit.js
  /// 走的同一接口）。值只进 POST body —— 永远不进聊天消息、不经过 LLM API。
  /// 与 dismissUserInput 同一错误约定：4xx 的 `{error}` 是给人看的结论
  /// （名称不合法等），原样返回；只有 5xx 才抛传输异常。
  Future<Map<String, dynamic>> saveSecret(
    String name,
    String value, {
    String? sessionId,
  }) async {
    final body = <String, dynamic>{'name': name, 'value': value};
    if (sessionId != null && sessionId.isNotEmpty) {
      body['sessionId'] = sessionId;
    }
    final res = await http
        .post(
          Uri.parse(_url('/api/secrets')),
          headers: _headers,
          body: jsonEncode(body),
        )
        .timeout(const Duration(seconds: 15));
    if (res.statusCode >= 500) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    final decoded = jsonDecode(res.body);
    return decoded is Map<String, dynamic> ? decoded : <String, dynamic>{};
  }

  /// Fetch this session's dispatch summary (durable operations joined with the
  /// target session's queue state — the authoritative projection).
  /// relation=both covers both directions: dispatches this session owns (sent
  /// to workers) and dispatches targeting it (received from commanders).
  /// `recentTerminalLimit=5` bounds terminal history without letting it evict
  /// live work inside the endpoint's established response cap.
  /// Throws on transport/HTTP failure; the caller keeps the last snapshot.
  Future<List<Map<String, dynamic>>> fetchDispatchQueue(String id) async {
    final res = await http
        .get(
          Uri.parse(
            _url(
              '/api/sessions/$id/dispatches?activeOnly=false&relation=both&recentTerminalLimit=5',
            ),
          ),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    final body = jsonDecode(res.body);
    final list = body is Map<String, dynamic> ? body['dispatches'] : null;
    if (list is! List) return const [];
    return list
        .whereType<Map>()
        .map((m) => Map<String, dynamic>.from(m))
        .toList();
  }

  // ── Unattended mode ──────────────────────────────────────────────────────

  /// GET `/api/sessions/:id/unattended` → `{ok, unattended, limits}`.
  /// [httpClient] is honoured so widget/service tests can stub the transport.
  Future<UnattendedSnapshot> fetchUnattended(String id) async {
    final uri = Uri.parse(
      _url('/api/sessions/${Uri.encodeComponent(id)}/unattended'),
    );
    final client = httpClient;
    final res = await (client != null
            ? client.get(uri, headers: _headers)
            : http.get(uri, headers: _headers))
        .timeout(const Duration(seconds: 10));
    final decoded = _tryParseJson(utf8.decode(res.bodyBytes));
    if (res.statusCode >= 400) {
      throw Exception(
        decoded?['error']?.toString() ?? '${res.statusCode}',
      );
    }
    return UnattendedSnapshot.fromJson(decoded ?? const {});
  }

  /// POST `/api/sessions/:id/unattended` with `{action, ...}` → same shape as
  /// [fetchUnattended]. Throws on transport/HTTP failure so the caller can show
  /// the server's reason (`goal_required`, 409 states, …).
  Future<UnattendedSnapshot> postUnattended(
    String id,
    Map<String, dynamic> body,
  ) async {
    final uri = Uri.parse(
      _url('/api/sessions/${Uri.encodeComponent(id)}/unattended'),
    );
    final client = httpClient;
    final res = await (client != null
            ? client.post(uri, headers: _headers, body: jsonEncode(body))
            : http.post(uri, headers: _headers, body: jsonEncode(body)))
        .timeout(const Duration(seconds: 30));
    final decoded = _tryParseJson(utf8.decode(res.bodyBytes));
    if (res.statusCode >= 400) {
      throw Exception(
        decoded?['error']?.toString() ??
            decoded?['code']?.toString() ??
            '${res.statusCode}',
      );
    }
    return UnattendedSnapshot.fromJson(decoded ?? const {});
  }

  /// POST `{action: 'clear'}`：结束本次无人值守并清除会话上的设置。
  /// 服务端成功时回 `{ok, unattended: null, limits}`；仍是 active 的话会回
  /// 409 `invalid_state`，原样抛给调用方展示。
  Future<UnattendedSnapshot> clearUnattended(String id) =>
      postUnattended(id, const {'action': 'clear'});

  // ── Directories ──────────────────────────────────────────────────────────

  Future<List<Directory>> fetchDirectories() async {
    final uri = Uri.parse(_url('/api/directories'));
    final client = httpClient;
    final res =
        await (client != null
                ? client.get(uri, headers: _headers)
                : http.get(uri, headers: _headers))
            .timeout(const Duration(seconds: 10));
    if (res.statusCode != 200) throw Exception('${res.statusCode}');
    final list = jsonDecode(utf8.decode(res.bodyBytes)) as List;
    return list
        .map((j) => Directory.fromJson(j as Map<String, dynamic>))
        .toList();
  }

  Future<Directory> createDirectory({
    required String name,
    required String path,
  }) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/directories')),
          headers: _headers,
          body: jsonEncode({'name': name, 'path': path}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    return Directory.fromJson(jsonDecode(res.body) as Map<String, dynamic>);
  }

  /// List subdirectories for the directory picker. If [path] is a partial (its
  /// parent exists but the full path doesn't), the server returns the parent's
  /// children whose name prefix-matches the trailing segment.
  Future<List<Map<String, String>>> fetchFsList(String path) async {
    try {
      final res = await http
          .get(
            Uri.parse(
              _url('/api/fs/list?path=${Uri.encodeQueryComponent(path)}'),
            ),
            headers: _headers,
          )
          .timeout(const Duration(seconds: 10));
      if (res.statusCode != 200) return [];
      final data = jsonDecode(res.body) as Map<String, dynamic>;
      final entries = (data['entries'] as List? ?? []);
      return entries
          .map<Map<String, String>>(
            (e) => {
              'name': (e['name'] ?? '').toString(),
              'path': (e['path'] ?? '').toString(),
            },
          )
          .toList();
    } catch (_) {
      return [];
    }
  }

  Future<Map<String, dynamic>> fetchMemo(String dirId) async {
    final res = await http
        .get(Uri.parse(_url('/api/directories/$dirId/memo')), headers: _headers)
        .timeout(const Duration(seconds: 10));
    if (res.statusCode != 200) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    return jsonDecode(res.body) as Map<String, dynamic>;
  }

  Future<void> saveMemo(String dirId, String text) async {
    final res = await http
        .put(
          Uri.parse(_url('/api/directories/$dirId/memo')),
          headers: _headers,
          body: jsonEncode({'text': text}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  Future<void> sendMemoLine(String dirId, String sessionId, String text) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/directories/$dirId/memo/send')),
          headers: _headers,
          body: jsonEncode({'sessionId': sessionId, 'text': text}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  Future<void> updateDirectoryName(String id, String name) async {
    final res = await http
        .patch(
          Uri.parse(_url('/api/directories/$id')),
          headers: _headers,
          body: jsonEncode({'name': name}),
        )
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// Push all of a directory's worktree branches (and the base branch) to the
  /// configured git remote. Returns the parsed server response: on success
  /// `{ok: true, pushed, before: {ahead, remote, remoteBranch}, ...}`. On HTTP
  /// error sets `ok: false` + `error` + structured `code` / `remote`.
  Future<Map<String, dynamic>> pushDirectory(String id) async {
    final res = await http
        .post(Uri.parse(_url('/api/directories/$id/push')), headers: _headers)
        .timeout(const Duration(seconds: 60));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  /// Fetch directory push preflight info (remote host, provider, saved credential status).
  Future<Map<String, dynamic>> fetchDirectoryPushInfo(String id) async {
    final res = await http
        .get(
          Uri.parse(_url('/api/directories/$id/push-info')),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 20));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  /// Sync (fetch + pull --rebase --autostash) a directory's base branch from remote.
  Future<Map<String, dynamic>> syncDirectory(
    String id, {
    String mode = 'rebase',
  }) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/directories/$id/sync')),
          headers: _headers,
          body: jsonEncode({'mode': mode}),
        )
        .timeout(const Duration(seconds: 90));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  /// Bind or update a directory's Git remote URL (any Git host: GitHub/GitLab/Gitee/custom).
  Future<Map<String, dynamic>> setDirectoryRemote(
    String id,
    String url, {
    String name = 'origin',
  }) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/directories/$id/remote')),
          headers: _headers,
          body: jsonEncode({'action': 'set', 'name': name, 'url': url}),
        )
        .timeout(const Duration(seconds: 30));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  /// Create a remote repository on a connected GitHub/GitLab/Gitee host and bind it as origin.
  Future<Map<String, dynamic>> createDirectoryRemote(
    String id, {
    required String originKey,
    required String repoName,
    bool isPrivate = true,
    String description = '',
  }) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/directories/$id/remote')),
          headers: _headers,
          body: jsonEncode({
            'action': 'create',
            'originKey': originKey,
            'repoName': repoName,
            'private': isPrivate,
            'description': description,
          }),
        )
        .timeout(const Duration(seconds: 40));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  /// Save encrypted Git remote credentials for any HTTP(S) Git host.
  Future<Map<String, dynamic>> saveGitCredential({
    required String originKey,
    required String username,
    required String token,
    String note = '',
  }) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/git/credentials')),
          headers: _headers,
          body: jsonEncode({
            'originKey': originKey,
            'username': username,
            'token': token,
            'note': note,
          }),
        )
        .timeout(const Duration(seconds: 30));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  Future<Map<String, dynamic>> startGithubDeviceFlow() async {
    final res = await http
        .post(
          Uri.parse(_url('/api/git/auth/github/device/start')),
          headers: _headers,
          body: jsonEncode({}),
        )
        .timeout(const Duration(seconds: 25));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  Future<Map<String, dynamic>> pollGithubDeviceFlow(String deviceCode) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/git/auth/github/device/poll')),
          headers: _headers,
          body: jsonEncode({'deviceCode': deviceCode}),
        )
        .timeout(const Duration(seconds: 25));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  /// List uncommitted files in a directory's main working tree (dir.path), so
  /// the UI can warn before a session worktree merge tangles with dirty main.
  /// Returns `{files: [{status, path}, ...]}`.
  Future<Map<String, dynamic>> fetchUncommitted(String id) async {
    final res = await http
        .get(
          Uri.parse(_url('/api/directories/$id/uncommitted')),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 15));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  /// Quick-commit-all on the directory's main working tree. Used by the "未提交"
  /// warning affordance to clear a dirty main before merging session branches.
  /// `message` optional; server falls back to an auto message when empty.
  Future<Map<String, dynamic>> commitAll(String id, {String? message}) async {
    final res = await http
        .post(
          Uri.parse(_url('/api/directories/$id/commit')),
          headers: _headers,
          body: jsonEncode({'message': message ?? ''}),
        )
        .timeout(const Duration(seconds: 30));
    final body = jsonDecode(res.body);
    final map = body is Map<String, dynamic> ? body : <String, dynamic>{};
    if (res.statusCode >= 400) {
      map['ok'] = false;
      map['error'] ??= _tryParseError(res.body) ?? '${res.statusCode}';
    }
    return map;
  }

  Future<void> deleteDirectory(String id, {bool force = true}) async {
    final qs = force ? '?force=1' : '';
    final res = await http
        .delete(Uri.parse(_url('/api/directories/$id$qs')), headers: _headers)
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
  }

  /// Create a new session inside a directory. Server does not spawn the
  /// underlying CLI until the WebSocket connects.
  Future<Session> createSessionInDir({
    required String dirId,
    required SessionCli cli,
    required SessionKind kind,
    String? label,
    String? model,
    String? provider,
    String? effort,
    bool claudeWorkflow = false,
    bool preferSubtasks = false,
    String? agent,
    String? rolePrompt,
    Map<String, String?>? cliAccounts,
  }) async {
    final body = <String, dynamic>{'cli': cli.name, 'kind': kind.name};
    if (label != null && label.isNotEmpty) body['label'] = label;
    if (model != null && model.isNotEmpty) body['model'] = model;
    if (provider != null) body['provider'] = provider;
    if (claudeWorkflow) body['claudeWorkflow'] = true;
    if (preferSubtasks) body['preferSubtasks'] = true;
    if (effort != null && effort.isNotEmpty) body['effort'] = effort;
    if (agent != null && agent.isNotEmpty) body['agent'] = agent;
    if (rolePrompt != null && rolePrompt.isNotEmpty) {
      body['rolePrompt'] = rolePrompt;
    }
    if (cliAccounts != null && cliAccounts.isNotEmpty) {
      body['cliAccounts'] = cliAccounts;
    }
    final client = httpClient;
    final uri = Uri.parse(_url('/api/directories/$dirId/sessions'));
    final res = await (client != null
            ? client.post(uri, headers: _headers, body: jsonEncode(body))
            : http.post(uri, headers: _headers, body: jsonEncode(body)))
        .timeout(const Duration(seconds: 10));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    return Session.fromJson(jsonDecode(res.body) as Map<String, dynamic>);
  }

  String? _tryParseError(String body) =>
      _tryParseJson(body)?['error']?.toString();

  Map<String, dynamic>? _tryParseJson(String body) {
    try {
      final j = jsonDecode(body);
      if (j is Map) return j.cast<String, dynamic>();
    } catch (_) {}
    return null;
  }

  // ── Git history (server /api/git/*) ────────────────────────────────────────

  /// Commit history for a session's worktree ([sessionId]) or a directory's
  /// repo ([dirId]) - same params as the web manage git tree. `limit` clamps
  /// to 100 server-side; [allBranches] adds `--all` so commits living only on
  /// sibling worktree branches show too.
  Future<List<GitCommit>> fetchGitLog({
    String? dirId,
    String? sessionId,
    int limit = 50,
    bool allBranches = false,
  }) async {
    final q = StringBuffer('limit=$limit');
    if (dirId != null) {
      q.write('&dirId=${Uri.encodeQueryComponent(dirId)}');
    }
    if (sessionId != null) {
      q.write('&sessionId=${Uri.encodeQueryComponent(sessionId)}');
    }
    if (allBranches) q.write('&all=1');
    final res = await http
        .get(Uri.parse(_url('/api/git/log?$q')), headers: _headers)
        .timeout(const Duration(seconds: 15));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    final commits = (jsonDecode(res.body) as Map)['commits'] as List? ?? [];
    return commits
        .map((e) => GitCommit.fromJson(Map<String, dynamic>.from(e as Map)))
        .toList();
  }

  Future<List<GitCommitFile>> fetchGitCommitFiles({
    String? dirId,
    String? sessionId,
    required String hash,
  }) async {
    final q = StringBuffer('hash=${Uri.encodeQueryComponent(hash)}');
    if (dirId != null) q.write('&dirId=${Uri.encodeQueryComponent(dirId)}');
    if (sessionId != null) {
      q.write('&sessionId=${Uri.encodeQueryComponent(sessionId)}');
    }
    final res = await http
        .get(Uri.parse(_url('/api/git/commit-files?$q')), headers: _headers)
        .timeout(const Duration(seconds: 20));
    if (res.statusCode >= 400) {
      throw Exception(_tryParseError(res.body) ?? '${res.statusCode}');
    }
    final files = (jsonDecode(res.body) as Map)['files'] as List? ?? [];
    return files
        .map((e) => GitCommitFile.fromJson(Map<String, dynamic>.from(e as Map)))
        .toList();
  }

  /// Diff + stat of one commit, resolved against the same repo as
  /// [fetchGitLog]. `diff` is raw patch text (server caps it at 1MB and sets
  /// `truncated` when it had to cut).
  Future<GitCommitDiff> fetchGitCommitDiff({
    String? dirId,
    String? sessionId,
    required String hash,
    String? file,
  }) async {
    final q = StringBuffer('hash=${Uri.encodeQueryComponent(hash)}');
    if (file != null) q.write('&file=${Uri.encodeQueryComponent(file)}');
    if (dirId != null) {
      q.write('&dirId=${Uri.encodeQueryComponent(dirId)}');
    }
    if (sessionId != null) {
      q.write('&sessionId=${Uri.encodeQueryComponent(sessionId)}');
    }
    final res = await http
        .get(Uri.parse(_url('/api/git/commit-diff?$q')), headers: _headers)
        .timeout(const Duration(seconds: 20));
    if (res.statusCode >= 400) {
      final err = _tryParseError(res.body);
      throw Exception(err ?? '${res.statusCode}');
    }
    return GitCommitDiff.fromJson(jsonDecode(res.body) as Map<String, dynamic>);
  }

  /// Uncommitted files of a directory's main checkout, the same list the web
  /// Air directory card shows (session worktrees are already filtered out
  /// server-side).
  Future<List<GitDirtyFile>> fetchDirectoryDirtyFiles(String dirId) async {
    final res = await http
        .get(
          Uri.parse(
            _url('/api/git/directory-status?dirId=${Uri.encodeQueryComponent(dirId)}'),
          ),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 15));
    if (res.statusCode >= 400) {
      throw Exception(_tryParseError(res.body) ?? '${res.statusCode}');
    }
    final files = (jsonDecode(res.body) as Map)['dirtyFiles'] as List? ?? [];
    return files
        .map((e) => GitDirtyFile.fromJson(Map<String, dynamic>.from(e as Map)))
        .toList();
  }

  /// Working-tree diff of one uncommitted file (vs HEAD; untracked files as an
  /// all-added patch).
  Future<GitWorkingDiff> fetchDirectoryFileDiff(
    String dirId,
    String path,
  ) async {
    final q =
        'dirId=${Uri.encodeQueryComponent(dirId)}&path=${Uri.encodeQueryComponent(path)}';
    final res = await http
        .get(Uri.parse(_url('/api/git/directory-file-diff?$q')), headers: _headers)
        .timeout(const Duration(seconds: 20));
    if (res.statusCode >= 400) {
      throw Exception(_tryParseError(res.body) ?? '${res.statusCode}');
    }
    return GitWorkingDiff.fromJson(
      Map<String, dynamic>.from(jsonDecode(res.body) as Map),
    );
  }

  /// On-demand plain-language progress explanation ("说人话").
  Future<Map<String, dynamic>> explainProgress(
    String sessionId, {
    String? messageId,
    Map<String, dynamic>? progress,
  }) async {
    final payload = <String, dynamic>{};
    if (messageId != null && messageId.trim().isNotEmpty) {
      payload['messageId'] = messageId.trim();
    }
    if (progress != null) {
      payload['progress'] = progress;
    }
    final res = await http
        .post(
          Uri.parse(
            _url('/api/sessions/${Uri.encodeComponent(sessionId)}/explain-progress'),
          ),
          headers: _headers,
          body: jsonEncode(payload),
        )
        .timeout(const Duration(seconds: 25));
    if (res.statusCode >= 400) {
      throw Exception(_tryParseError(res.body) ?? '${res.statusCode}');
    }
    return Map<String, dynamic>.from(jsonDecode(res.body) as Map);
  }
}
