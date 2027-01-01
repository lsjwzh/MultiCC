import 'dart:async';
import 'dart:convert';

import 'package:http/http.dart' as http;
import 'package:shared_preferences/shared_preferences.dart';

import '../i18n.dart';
import '../models/message.dart';
import '../utils/status_presentation.dart';
import 'settings_service.dart';
import 'session_service.dart';
import 'ws_ticket_service.dart';

/// Air 面自己的词表。**规范状态的词不在这里写第二遍**：它们在注册表的
/// `airLabelKey` 列上（`utils/status_presentation.dart` 的 [StatusSpec.airLabel]，
/// 取词走 [airStatusWord]），Web 侧同一列由 `public/status-presentation.js` 的
/// `airStatusLabels()` 出 —— `air.js` 的 `stateNames` 就是这样构建的，两套界面说同
/// 一件事就得用同一个词。这张表只补 Air 自己那几个值：工作区租约/容量去向、工作流
/// 阶段，以及生命周期词 `active`（它是「目录里有一个任务」，不是 running）。
///
/// 键是服务端原样下发的串，所以别名也得认（`failed` 就是 `error`）：认不出来才落回
/// 原串，那样界面上会蹦一个英文词，看得见。
const Map<String, String> _airOnlyStateKeys = {
  'active': 'airStateActive',
  'workspace_execution_capacity': 'airStateExecCapacity',
  'workspace_resident_capacity': 'airStateResidentCapacity',
  'workspace_restore_capacity': 'airStateRestoreCapacity',
  'planned': 'airStatePlanned',
  'resident': 'airStateResident',
  'retained': 'airStateRetained',
  'hibernated': 'airStateHibernated',
  'reserved': 'airStateReserved',
  'materializing': 'airStateMaterializing',
  'starting': 'airStateStarting',
  'uncertain': 'airStateUncertain',
  'stale': 'airStateStale',
  'inbox': 'airStageInbox',
  'ready': 'airStageReady',
  'doing': 'airStateActive',
  'review': 'airStageReview',
};

/// 整张 Air 词表（原始串 → 词）：规范状态、Air 自己的词、别名合在一起，和 Web
/// `air.js` 的 `stateNames` + `airStatusWordFor()` 两次查找等价。取词一律走
/// [airLabel]，这张表只给需要遍历的地方（和测试）用。
Map<String, String> airStateNames() => {
  for (final status in CanonicalStatus.values)
    status.name: airStatusWord(status),
  for (final entry in _airOnlyStateKeys.entries) entry.key: t(entry.value),
  // 别名键（failed / completed / …）也进表，但取的是被折到的那个状态的词；表里
  // 已经有的键（done → statusAliases 说 succeeded、active → running）不覆盖它 ——
  // Air 自己的词和生命周期判定优先。
  for (final entry in statusAliases.entries)
    if (!_airOnlyStateKeys.containsKey(entry.key) &&
        !CanonicalStatus.values.any((s) => s.name == entry.key))
      entry.key: airStatusWord(entry.value),
};

/// 一个原始串在 Air 面上叫什么。规范状态（含 background）先按名字认，再认 Air
/// 自己的词，最后认别名；都不认就返回 null，交给调用方落回原串。
String? _airWordFor(String key) {
  for (final status in CanonicalStatus.values) {
    if (status.name == key) return airStatusWord(status);
  }
  final override = _airOnlyStateKeys[key];
  if (override != null) return t(override);
  final alias = statusAliases[key];
  return alias != null ? airStatusWord(alias) : null;
}

/// Air 面上一个服务端原始串的词。认不出来的原样透出（界面上会蹦一个英文词，看得
/// 见），空串进空串出。
String airLabel(String? value) {
  final key = (value ?? '').trim();
  if (key.isEmpty) return '';
  return _airWordFor(key) ?? key;
}

/// 页头顶上那排「齐刘海」最多放得下几个。上限由服务端把着（第 6 个回
/// `pin_limit_reached`），这里这个数只用来先把话说在前面。
const int airPinLimit = 5;

/// 任务生命周期动作（归档/恢复、移动、删除）的错误码 → 文案，逐条对着 Web
/// `public/air.js` 的 `TASK_ACTION_ERRORS` 抄。
///
/// 这三个动作是一次性、不可撤销的写，失败原因又几乎全是「现在还不能做」这类
/// 业务判断（任务在跑、工作区有未提交改动、壳被别的任务共用）。服务端只回一个
/// code，把 code 原样丢给用户等于什么都没说；Web 也是先过这张表再退回原文。
const Map<String, String> airTaskActionErrors = {
  'task_busy': '任务正在执行或排队中，等它空闲下来再操作。',
  'task_archived': '任务已归档。',
  'task_deleting': '任务正在删除中，请稍等。',
  'task_delete_timeout': '等待删除结果超时，结果尚未确认，后台可能仍在处理。请稍后刷新列表确认。',
  'title_required': '任务标题不能为空。',
  'title_too_long': '任务标题最多 40 个字符。',
  'task_workspace_dirty': '工作区还有未提交改动，需要再次确认后才能删除。',
  'task_workspace_unmerged': '工作区还有未合并到基分支的提交，需要再次确认后才能删除。',
  'task_workspace_backup_failed': '工作区备份失败，删除已停止。请检查磁盘空间和仓库写入权限后重试。',
  'task_workspace_unverifiable': '无法确认工作区是否可安全删除。请检查仓库、任务分支和工作区状态后重试。',
  'task_session_shared': '会话还被其他任务共享，无法删除。',
  'shell_workspace_referenced': '工作区被其他会话引用，无法删除。',
  'task_shell_shared': '任务的会话壳还挂着别的任务，不能整体移动。',
  'carry_apply_failed': '未提交改动套用到目标仓库失败（两个目录的代码上下文不兼容），任务仍留在原处。',
  'WORKTREE_MIGRATION_SOURCE_DIRTY': '当前工作区有未提交的代码，请先提交或放弃未提交的改动后再跨目录迁移。',
  'dirty': '当前工作区有未提交的代码，请先提交或放弃未提交的改动后再跨目录迁移。',
  'active': '会话仍活跃，请稍后再试。',
  'unmerged': '还有未合并到基分支的提交：请先在任务详情里合并，再移动。',
};

/// 归档 / 恢复 / 移动 / 删除失败。带上服务端的 `error` code，界面才能按
/// [airTaskActionErrors] 说话（Web 的 `taskActionError(error)` 读的也是它）。
class AirTaskActionException implements Exception {
  const AirTaskActionException(
    this.code, {
    this.reasons = const [],
    this.message,
  });

  /// 服务端错误码（`task_busy` 这类），不是 HTTP 状态码。
  final String code;

  /// 同一个工作区可以同时既 dirty、又有未合入提交；删除确认要一次说全。
  final List<String> reasons;

  /// 服务端补充的可读原因；已知错误仍优先使用统一文案。
  final String? message;

  @override
  String toString() =>
      airTaskActionErrors[code] ??
      (message?.trim().isNotEmpty == true
          ? '${message!.trim()}（$code）'
          : '操作失败（$code）。');
}

class AirTaskCapacityException implements Exception {
  const AirTaskCapacityException();
  @override
  String toString() =>
      '此目录已达到 4096 个活跃任务，且没有可自动淘汰的安全任务。请手动删除或归档旧任务，或查看安全清理清单；草稿已保留。';
}

/// 这行卡在哪：先说容量/租约这类会自己好转的原因，没有才说目录是计划态还是已经
/// 备好 —— 同 Web Air 的 `resourceText`。任务行和详情面板都要这一句，所以放在
/// 这里而不是任一处界面代码里。
String airResourceText(Map<String, dynamic>? resource) {
  if (resource == null) return '';
  final capacity = resource['capacityReason']?.toString();
  if (capacity != null && capacity.isNotEmpty) return airLabel(capacity);
  final lease = resource['lease']?.toString();
  if (lease != null && lease.isNotEmpty && lease != 'idle') {
    return airLabel(lease);
  }
  return airLabel(resource['residency']?.toString());
}

/// 「本地 3 · 休眠 8 · 计划 1」—— 逐字对应 Web `public/air-worktrees.js` 的
/// `translate('airWorktreeBreakdown')`。三个数分开说：本地那几个才是真占磁盘的，
/// 休眠的只剩一条分支引用，计划态还没落地（见 [AirWorktreeLifecycle]）。
String airWorktreeBreakdown(AirWorktreeLifecycle life) =>
    '本地 ${life.onDisk} · 休眠 ${life.hibernated} · 计划 ${life.planned}';

/// 目录卡上那行 worktree 摘要：「12 个 Worktree · 本地 3 · 休眠 8 · 计划 1」。
/// 同一份口径 Web 那边也拼一遍（`air-worktrees.js` 的 `summary()`）—— 分母是总数，
/// 分子是三种状态。没有拆解（旧服务）或一个 worktree 都没有时只说总数：三个 0 摆
/// 出来只是噪声，统计卡那行已经说过「0 个 WT」了。
String airWorktreeSummary(AirDirectory directory) {
  final life = directory.worktreeLifecycle;
  final total = directory.worktreeCount > 0
      ? directory.worktreeCount
      : (life?.total ?? 0);
  if (life == null || total == 0) return '$total 个 Worktree';
  return '$total 个 Worktree · ${airWorktreeBreakdown(life)}';
}

/// `/api/air` 的一个工作目录。
///
/// 也可以是一台**导入进来的远端工作区**（[external]）：Web 那边
/// `manage-fleet-sharing.js` 的 `dashboardData()` 把外部舰队铺成同一种目录记录，
/// 于是卡片、详情、会话操作全都走同一条路。这里照做 —— 列表里多出来的只是
/// 卡片上那行「共享工作区」和菜单里那几项远端动作。
class AirDirectory {
  const AirDirectory({
    required this.id,
    required this.name,
    required this.path,
    this.external = false,
    this.externalFleetId,
    this.interactive = false,
    this.worktreeCount = 0,
    this.worktreeLifecycle,
  });

  final String id;
  final String name;
  final String path;

  /// 远端导入进来的工作区（不是本机的目录）。
  final bool external;

  /// 远端那条记录的 id，刷新/移除/重新导入都拿它去 `/api/external-fleets`。
  final String? externalFleetId;

  /// 能不能在远端真的操作。由服务端手里那对授权决定，客户端只读。
  final bool interactive;

  /// Number of unique MultiCC task/session worktrees retained under this
  /// directory. It is inventory for manual linking/cleanup, never an automatic
  /// deletion signal.
  final int worktreeCount;

  /// 这些 worktree 现在各处在什么状态（见 [AirWorktreeLifecycle]）。Web 那边是
  /// `/api/air` 快照的 `directory.worktreeLifecycle`，两端同一份口径。
  ///
  /// 旧服务不给这一格时是 null：那时候只报得出总数，硬说「全是本地」是编数字。
  final AirWorktreeLifecycle? worktreeLifecycle;

  /// 值不值得摆出拆解那块面板：服务端给了这一格、而且这个目录真的有 worktree。
  /// 一个都没有时不摆 —— 统计卡那行「0 个 WT」已经说过了。
  AirWorktreeLifecycle? get visibleWorktreeLifecycle {
    final life = worktreeLifecycle;
    return (life != null && life.total > 0) ? life : null;
  }

  static AirDirectory fromJson(Map<String, dynamic> json) => AirDirectory(
    id: '${json['id']}',
    name: '${json['name'] ?? ''}',
    path: '${json['path'] ?? ''}',
    external: json['external'] == true,
    externalFleetId: json['externalFleetId'] as String?,
    interactive: json['interactive'] == true,
    worktreeCount: (json['worktreeCount'] as num?)?.toInt() ?? 0,
    worktreeLifecycle: AirWorktreeLifecycle.fromJson(
      json['worktreeLifecycle'] as Map<String, dynamic>?,
    ),
  );

  /// 把一台外部舰队铺成目录记录。`path` 位放源站 —— 本机没有它的目录，
  /// 拿真路径填只会让人以为那是本地路径。
  static AirDirectory fromExternalFleet(ExternalFleet fleet) => AirDirectory(
    id: fleet.id,
    name: fleet.name,
    path: fleet.sourceOrigin,
    external: true,
    externalFleetId: fleet.id,
    interactive: fleet.interactive,
    worktreeCount: 0,
  );
}

/// 目录下 worktree 的生命周期拆解。
///
/// 只报「有几个 worktree」看不出这个数是怎么长的：本地真占着磁盘的、已经睡下只剩
/// 一条分支引用的、计划了还没落地的，是三种完全不同的状态 —— 而用户要判断的正是
/// 「要不要现在腾地方」。口径由服务端按 workspace registry 的 residency 折算
/// （`src/workspace/air-routes.js` 的 `lifecycleByDirectory`），客户端只读不推断。
class AirWorktreeLifecycle {
  const AirWorktreeLifecycle({
    this.resident = 0,
    this.retained = 0,
    this.hibernated = 0,
    this.planned = 0,
    this.leased = 0,
    this.onDisk = 0,
    this.total = 0,
  });

  final int resident;
  final int retained;

  /// 本地 checkout 已删、分支与提交保留，下次打开这条任务时按需重建。
  final int hibernated;

  /// 记录建了，worktree 还没落地。
  final int planned;

  /// 此刻正被一条执行中的派发占用 —— 占用的不一定是本地那几份，单独报。
  final int leased;

  /// resident + retained：磁盘上真有这份 checkout，占地方的就是它们。
  final int onDisk;
  final int total;

  /// 快照里没有这一格（旧服务）就返回 null —— 拆解的意义正是区分本地和睡下的，
  /// 编不出来就不说。
  static AirWorktreeLifecycle? fromJson(Map<String, dynamic>? json) {
    if (json == null) return null;
    int read(String key) => (json[key] as num?)?.toInt() ?? 0;
    return AirWorktreeLifecycle(
      resident: read('resident'),
      retained: read('retained'),
      hibernated: read('hibernated'),
      planned: read('planned'),
      leased: read('leased'),
      onDisk: read('onDisk'),
      total: read('total'),
    );
  }
}

/// 自动回收的策略（`/api/air` 快照的 `worktreePolicy`）。面板据此把「多久没用会被
/// 收走」说准，而不是在客户端再猜一个默认值。
class AirWorktreePolicy {
  const AirWorktreePolicy({this.idleMs = 0});

  /// 闲置多久算「可以收」。0 = 自动回收已关闭（`MULTICC_SESSION_HIBERNATE_IDLE_MS=0`）。
  final int idleMs;

  static AirWorktreePolicy fromJson(Map<String, dynamic>? json) =>
      AirWorktreePolicy(idleMs: (json?['idleMs'] as num?)?.toInt() ?? 0);
}

/// 一条工作区分享（`src/fleet-sharing.js` 的 `publicShare`）。
///
/// 「还能导入几次」服务端已经算好了 —— 客户端不去拿 `maxAccesses` 减
/// `accessCount`：这两个数在列表返回之后还会被远端导入改掉，自己算只会算出
/// 一个比真相好看的数。
class FleetShare {
  const FleetShare({
    required this.token,
    required this.url,
    required this.expiresAt,
    required this.maxAccesses,
    required this.accessCount,
    required this.remainingAccesses,
    required this.expired,
    this.description = '',
  });

  final String token;

  /// 完整的分享链接，服务端按请求的 origin 拼好（`/fleet-share/<token>`）。
  final String url;
  final DateTime? expiresAt;
  final int maxAccesses;
  final int accessCount;

  /// 剩余可导入次数，服务端给的。
  final int remainingAccesses;
  final bool expired;
  final String description;

  static FleetShare fromJson(Map<String, dynamic> json) => FleetShare(
    token: '${json['token'] ?? ''}',
    url: '${json['url'] ?? ''}',
    expiresAt: DateTime.tryParse('${json['expiresAt'] ?? ''}'),
    maxAccesses: (json['maxAccesses'] as num?)?.toInt() ?? 0,
    accessCount: (json['accessCount'] as num?)?.toInt() ?? 0,
    remainingAccesses: (json['remainingAccesses'] as num?)?.toInt() ?? 0,
    expired: json['expired'] == true,
    description: '${json['description'] ?? ''}',
  );
}

/// 一台被导入的远端工作区（`src/fleet-sharing.js` 的 `publicExternal`）。
///
/// [interactive] 是「能不能在远端真的操作」：它由服务端手里那对 grant/token
/// 决定，客户端说了不算，所以原样读出来。
class ExternalFleet {
  const ExternalFleet({
    required this.id,
    required this.name,
    required this.sourceOrigin,
    required this.shareUrl,
    required this.sourceFleetId,
    required this.sessionCount,
    required this.interactive,
    this.alias = '',
    this.remoteName = '',
    this.description = '',
  });

  final String id;

  /// 本地别名优先，没有就用远端自己的名字（同 `publicExternal` 的 `name`）。
  final String name;
  final String alias;
  final String remoteName;

  /// 远端实例的源站，卡片上当路径位显示。
  final String sourceOrigin;
  final String shareUrl;
  final String sourceFleetId;
  final int sessionCount;
  final bool interactive;
  final String description;

  static ExternalFleet fromJson(Map<String, dynamic> json) => ExternalFleet(
    id: '${json['id'] ?? ''}',
    name: '${json['name'] ?? ''}',
    alias: '${json['alias'] ?? ''}',
    remoteName: '${json['remoteName'] ?? ''}',
    sourceOrigin: '${json['sourceOrigin'] ?? ''}',
    shareUrl: '${json['shareUrl'] ?? ''}',
    sourceFleetId: '${json['sourceFleetId'] ?? ''}',
    sessionCount: (json['sessionCount'] as num?)?.toInt() ?? 0,
    interactive: json['interactive'] == true,
    description: '${json['description'] ?? ''}',
  );
}

/// `/api/air` 的一行任务。字段跟着 Air 的任务行走：状态、工作流阶段、资源占用
/// 三样是行上唯一要看的东西（见 `public/air.js` 的 `renderOverview`）。
class AirWorktreeChanges {
  const AirWorktreeChanges({this.dirty = false, this.ahead = 0});

  /// 工作区里尚未提交的文件（包含未跟踪文件）。
  final bool dirty;

  /// 当前任务分支领先基分支、尚未合回去的提交数。
  final int ahead;

  bool get pending => dirty || ahead > 0;

  static AirWorktreeChanges? fromJson(Map<String, dynamic>? json) {
    if (json == null) return null;
    return AirWorktreeChanges(
      dirty: json['dirty'] == true,
      ahead: ((json['ahead'] as num?)?.toInt() ?? 0).clamp(0, 1 << 31).toInt(),
    );
  }
}

class AirTask {
  const AirTask({
    required this.id,
    required this.dirId,
    required this.title,
    this.aiTopic,
    required this.status,
    required this.recordType,
    required this.updatedAt,
    required this.readOnly,
    this.lastMessageAt = 0,
    this.workflowStage,
    this.sessionId,
    this.sourceSessionId,
    this.providerName,
    this.runState,
    this.goalState,
    this.resource = const {},
    this.worktreeChanges,
    this.manualTodo = false,
    this.todoIgnored = false,
    this.assigneeEmployeeId,
    this.assigneeName,
    this.assigneeAvatar,
    this.scheduled = false,
    this.scheduleEnabled = true,
    this.cronJobId,
  });

  final String id;
  final String dirId;
  final String title;
  final String? aiTopic;

  /// 生命周期，只有 `active` / `done` / `archived` 三个取值 —— 「执行中」不在里
  /// 面（同 `src/workspace/air-routes.js`）。要问「这一轮在不在跑」看 [runState]。
  final String status;
  final String recordType;
  final int updatedAt;

  /// Latest conversation message. Unlike [updatedAt], metadata-only edits do
  /// not move this clock.
  final int lastMessageAt;
  final bool readOnly;
  final String? workflowStage;
  final String? sessionId;
  final String? sourceSessionId;

  /// 当前任务会话绑定的 Provider 显示名；无绑定时不显示。
  final String? providerName;

  /// 这一轮的运行状态，由队列事件折出来（服务端 `task-board/normalize.js` 的
  /// TASK_RUN_STATES）。客户端只读它，不从 [status] 猜。
  final String? runState;

  /// 「执行成功」的子状态：`achieved`（达成目标）/ `interact`（需要交互），其余
  /// 时刻为 null —— 也就是 ✅ 那一格该说哪三个词里的哪一个。只影响展示文案，
  /// 取值由服务端 classify 在判定 D 时算好（`src/classify/vocab.js`
  /// goalStateForClassify），客户端不回推。[runState] 不是 succeeded 时它必为
  /// null。
  final String? goalState;
  final Map<String, dynamic> resource;

  /// 外层卡片的待交付提示。服务端从 merge-state 缓存投影；null 表示尚未取到，
  /// 不是「已确认干净」。behind 不在这里，它是同步状态而不是未交付改动。
  final AirWorktreeChanges? worktreeChanges;

  /// 用户点过「标记为待办」。清单住在服务端（`air-todos.json`，随快照的
  /// `taskTodos` 下发），由 [AirSnapshot.fromJson] 回填到每一行上，好让
  /// [AirDirectoryTaskFilter.matches] 只看任务本身就能判「待办」。
  final bool manualTodo;

  /// 用户手动「忽略」了这条任务。清单住在服务端（快照的 `taskTodoIgnored`），
  /// 由 [AirSnapshot.fromJson] 回填到每一行上；任务有新动静后服务端会把它从
  /// 清单里拿掉，客户端不自己失效。
  final bool todoIgnored;
  final String? assigneeEmployeeId;
  final String? assigneeName;
  final String? assigneeAvatar;
  final bool scheduled;
  final bool scheduleEnabled;
  final String? cronJobId;

  static AirTask fromJson(
    Map<String, dynamic> json, {
    bool manualTodo = false,
    bool todoIgnored = false,
  }) {
    final assignee = (json['assignee'] as Map?)?.cast<String, dynamic>();
    return AirTask(
      id: '${json['id']}',
      dirId: '${json['dirId']}',
      title: '${json['title'] ?? ''}',
      aiTopic: json['aiTopic'] as String?,
      status: '${json['status'] ?? ''}',
      recordType: '${json['recordType'] ?? ''}',
      updatedAt: (json['updatedAt'] as num?)?.toInt() ?? 0,
      lastMessageAt:
          (json['lastMessageAt'] as num?)?.toInt() ??
          (json['updatedAt'] as num?)?.toInt() ??
          0,
      readOnly: json['readOnly'] == true,
      workflowStage: json['workflowStage'] as String?,
      sessionId: json['sessionId'] as String?,
      sourceSessionId: json['sourceSessionId'] as String?,
      providerName: json['providerName'] as String?,
      runState: json['runState'] as String?,
      goalState: json['goalState'] as String?,
      resource: (json['resource'] as Map?)?.cast<String, dynamic>() ?? const {},
      worktreeChanges: AirWorktreeChanges.fromJson(
        (json['worktreeChanges'] as Map?)?.cast<String, dynamic>(),
      ),
      manualTodo: manualTodo,
      todoIgnored: todoIgnored,
      assigneeEmployeeId: json['assigneeEmployeeId'] as String?,
      assigneeName: assignee?['name'] as String?,
      assigneeAvatar: assignee?['avatar'] as String?,
      scheduled:
          json['scheduled'] == true ||
          ((json['cronJobId'] as String?)?.isNotEmpty ?? false),
      scheduleEnabled: json['scheduleEnabled'] != false,
      cronJobId: json['cronJobId'] as String?,
    );
  }

  /// 乐观更新用：只改用户手动那几格（待办 / 忽略）或刚在本地确认的目标状态，
  /// 其余字段原样带过。
  AirTask copyWith({bool? manualTodo, bool? todoIgnored, String? goalState}) =>
      AirTask(
        id: id,
        dirId: dirId,
        title: title,
        aiTopic: aiTopic,
        status: status,
        recordType: recordType,
        updatedAt: updatedAt,
        lastMessageAt: lastMessageAt,
        readOnly: readOnly,
        workflowStage: workflowStage,
        sessionId: sessionId,
        sourceSessionId: sourceSessionId,
        providerName: providerName,
        runState: runState,
        goalState: goalState ?? this.goalState,
        resource: resource,
        worktreeChanges: worktreeChanges,
        manualTodo: manualTodo ?? this.manualTodo,
        todoIgnored: todoIgnored ?? this.todoIgnored,
        assigneeEmployeeId: assigneeEmployeeId,
        assigneeName: assigneeName,
        assigneeAvatar: assigneeAvatar,
        scheduled: scheduled,
        scheduleEnabled: scheduleEnabled,
        cronJobId: cronJobId,
      );

  /// 「完成」在 Air 里有两个词：工作流阶段走 done，归档走 archived。
  bool get closed => status == 'archived' || workflowStage == 'done';

  String get resourceText => airResourceText(resource);
}

/// `/api/air` 的一次快照。
class AirSnapshot {
  const AirSnapshot({
    required this.directories,
    required this.tasks,
    required this.clis,
    required this.sessions,
    this.taskPins = const [],
    this.taskTodos = const [],
    this.taskTodoIgnored = const [],
    this.externalFleets = const [],
    this.worktreePolicy = const AirWorktreePolicy(),
    this.cursor = '',
    this.taskStats = const {},
    this.lastRuntime,
  });

  final String cursor;
  final Map<String, Map<String, int>> taskStats;

  /// 最近一次实际用过的 CLI · 线路 · 模型（服务端 `/api/air` 的 `lastRuntime`，
  /// 取 lastWorkAt 最新的 chat 会话）。新任务输入区拿它当起点，而不是退回全局默认
  /// 线路 —— 同 Web `acceptSnapshot` 里灌进 quickRuntime 的那一份。旧服务没有这一格。
  final Map<String, dynamic>? lastRuntime;
  bool get indexed => cursor.isNotEmpty;
  int? count(String key, [String? dirId]) =>
      indexed ? (taskStats[dirId ?? 'all']?[key] ?? 0) : null;
  Set<String> get runningDirectoryIds => indexed
      ? {
          for (final e in taskStats.entries)
            if (e.key != 'all' && (e.value['running'] ?? 0) > 0) e.key,
        }
      : const <String>{};

  final List<AirDirectory> directories;
  final List<AirTask> tasks;
  final List<String> clis;

  /// 终端会话（目录首页 Terminal 模式那一份）。只有移动端要用的字段。
  final List<AirSession> sessions;

  /// Pin 住的任务 id，顺序就是用户钉的顺序（Web 页头从左到右 / 侧栏从上到下）。
  /// 清单住在服务端（`air-pins.json`），所以 Web、这台手机、另一台手机看到的是
  /// 同一份 —— 这也是它不放在 SharedPreferences 里的原因。
  final List<String> taskPins;

  /// 手动标记为待办的任务 id（`air-todos.json`），Web 与各台 App 同一份。
  final List<String> taskTodos;

  /// 用户手动忽略的任务 id（服务端过滤后仍是「有效」的忽略）。任务有新动静时
  /// 服务端会把它移出这一格，客户端只读。
  final List<String> taskTodoIgnored;

  /// 导入进来的远端工作区。它们同时也以 [AirDirectory] 的样子出现在
  /// [directories] 里 —— 这里额外留一份原始记录，好知道「别名、分享链接、
  /// 能不能操作」这些目录记录放不下的字段。
  final List<ExternalFleet> externalFleets;

  /// 自动回收 worktree 的策略（闲置阈值）。面板用它把话说准：多久没动过的会被
  /// 自动收起来，用户不必去猜一个默认值。
  final AirWorktreePolicy worktreePolicy;

  static AirSnapshot fromJson(
    Map<String, dynamic> json, {
    List<ExternalFleet> externalFleets = const [],
  }) {
    final todos = ((json['taskTodos'] as List?) ?? const [])
        .map((e) => '$e')
        .toList();
    final todoIds = todos.toSet();
    // 旧服务没有这一格：缺省空清单，等价于「没有任务被忽略」。
    final ignored = ((json['taskTodoIgnored'] as List?) ?? const [])
        .map((e) => '$e')
        .toList();
    final ignoredIds = ignored.toSet();
    return AirSnapshot(
      cursor: json['cursor'] as String? ?? '',
      taskStats: {
        for (final e in (json['taskStats'] as Map? ?? {}).entries)
          '${e.key}': {
            for (final c in (e.value as Map).entries)
              '${c.key}': (c.value as num).toInt(),
          },
      },
      directories: [
        ...((json['directories'] as List?) ?? []).map(
          (e) => AirDirectory.fromJson((e as Map).cast<String, dynamic>()),
        ),
        ...externalFleets.map(AirDirectory.fromExternalFleet),
      ],
      tasks: ((json['tasks'] as List?) ?? []).map((e) {
        final row = (e as Map).cast<String, dynamic>();
        final id = '${row['id']}';
        return AirTask.fromJson(
          row,
          manualTodo: todoIds.contains(id),
          todoIgnored: ignoredIds.contains(id),
        );
      }).toList(),
      clis: ((json['clis'] as List?) ?? const []).map((e) => '$e').toList(),
      sessions: ((json['sessions'] as List?) ?? [])
          .map((e) => AirSession.fromJson((e as Map).cast<String, dynamic>()))
          .toList(),
      taskPins: ((json['taskPins'] as List?) ?? const [])
          .map((e) => '$e')
          .toList(),
      taskTodos: todos,
      taskTodoIgnored: ignored,
      externalFleets: externalFleets,
      worktreePolicy: AirWorktreePolicy.fromJson(
        (json['worktreePolicy'] as Map?)?.cast<String, dynamic>(),
      ),
      lastRuntime: (json['lastRuntime'] as Map?)?.cast<String, dynamic>(),
    );
  }

  /// 这个任务被 pin 住了吗。
  bool isPinned(String? taskId) => taskId != null && taskPins.contains(taskId);

  /// 这个任务被手动标记为待办了吗。
  bool isTodo(String? taskId) => taskId != null && taskTodos.contains(taskId);

  /// 这个任务被手动忽略了吗（清单已由服务端去掉失效的那些）。
  bool isTodoIgnored(String? taskId) =>
      taskId != null && taskTodoIgnored.contains(taskId);

  /// 乐观更新用：拿服务端 / 本地先算好的两份清单重铺每一行。忽略与手动待办在
  /// 服务端是两份独立清单，本地也不互相清除。
  AirSnapshot withTodoLists({List<String>? todos, List<String>? ignored}) {
    final nextTodos = todos ?? taskTodos;
    final nextIgnored = ignored ?? taskTodoIgnored;
    final todoIds = nextTodos.toSet();
    final ignoredIds = nextIgnored.toSet();
    return AirSnapshot(
      directories: directories,
      tasks: [
        for (final task in tasks)
          task.copyWith(
            manualTodo: todoIds.contains(task.id),
            todoIgnored: ignoredIds.contains(task.id),
          ),
      ],
      clis: clis,
      sessions: sessions,
      taskPins: taskPins,
      taskTodos: nextTodos,
      taskTodoIgnored: nextIgnored,
      externalFleets: externalFleets,
      worktreePolicy: worktreePolicy,
      cursor: cursor,
      taskStats: taskStats,
      lastRuntime: lastRuntime,
    );
  }

  /// 乐观更新用：替换其中一条任务（标记达成后本地先翻 goalState）。
  AirSnapshot withTask(AirTask updated) => AirSnapshot(
    directories: directories,
    tasks: [for (final task in tasks) task.id == updated.id ? updated : task],
    clis: clis,
    sessions: sessions,
    taskPins: taskPins,
    taskTodos: taskTodos,
    taskTodoIgnored: taskTodoIgnored,
    externalFleets: externalFleets,
    worktreePolicy: worktreePolicy,
    cursor: cursor,
    taskStats: taskStats,
    lastRuntime: lastRuntime,
  );

  AirDirectory? directoryOf(String? id) {
    for (final directory in directories) {
      if (directory.id == id) return directory;
    }
    return null;
  }

  /// 这个目录背后的远端记录（本机目录返回 null）。
  ExternalFleet? externalFleetOf(String? id) {
    if (id == null) return null;
    for (final fleet in externalFleets) {
      if (fleet.id == id) return fleet;
    }
    return null;
  }

  /// 落在某个目录里的终端会话（Web `air-directory-mode.js` 里
  /// `session.dirId === directoryId` 那一步筛选，两边同一条判据）。服务端已经把
  /// aux / gateway 摘掉了，这里只按目录分。
  List<AirSession> terminalSessionsOf(String? dirId) =>
      sessions.where((s) => s.dirId == dirId).toList();

  /// 落在某个目录里的任务，最后消息最近的在前。
  List<AirTask> tasksOf(String? dirId) {
    final rows = tasks.where((task) => task.dirId == dirId).toList()
      ..sort((a, b) => b.lastMessageAt.compareTo(a.lastMessageAt));
    return rows;
  }

  AirTask? taskOf(String? id) {
    if (id == null) return null;
    for (final task in tasks) {
      if (task.id == id) return task;
    }
    return null;
  }
}

/// 目录首页 Terminal 模式里的一个终端会话。
///
/// `/api/air` 的 `sessions` 只给移动端要用的字段（服务端已经滤掉
/// aux / gateway），打开时拿 id 去会话表里换一个完整的 [Session]；换不到
/// （隐藏记录不在 `/api/sessions` 里）就退回这些字段自己拼一个 ——
/// `TerminalScreen` 要的就是 id 和 label。
class AirSession {
  const AirSession({
    required this.id,
    required this.dirId,
    required this.label,
    required this.cli,
    this.state,
    this.lastActivityAt,
    this.createdAt,
  });

  final String id;
  final String? dirId;
  final String label;
  final String cli;

  /// 服务端折好的三态（`running` / `stopped` / `route_dead`）。老快照没有这个
  /// 字段：null 就不画状态点，也不编一个状态出来。
  final String? state;

  /// 最后一次有输出的时刻（epoch 毫秒）。停了的终端没有运行时，也就没有这个
  /// 时刻 —— null，行上那截「多久没动」直接不出现。
  final int? lastActivityAt;

  final DateTime? createdAt;

  static AirSession fromJson(Map<String, dynamic> json) {
    final id = '${json['id'] ?? ''}';
    final label = '${json['label'] ?? ''}'.trim();
    final state = '${json['state'] ?? ''}'.trim();
    final activity = json['lastActivityAt'];
    final created = json['createdAt'];
    return AirSession(
      id: id,
      dirId: json['dirId']?.toString(),
      // 服务端发的是 `s.label || s.id`，空 label 也兜回 id（同 Web 的行文案）。
      label: label.isEmpty ? id : label,
      cli: '${json['cli'] ?? ''}',
      state: state.isEmpty ? null : state,
      lastActivityAt: activity is num ? activity.toInt() : null,
      createdAt: created is num && created.toInt() > 0
          ? DateTime.fromMillisecondsSinceEpoch(created.toInt())
          : null,
    );
  }

  /// 只够 TerminalScreen 用的最小会话（会话表里查不到时的兜底）。
  ///
  /// 快照现在带 createdAt；只有早于这个字段的服务端才用「现在」顶上 ——
  /// 拿不到真实值也不该让一整行终端打不开。
  Session toSession() => Session(
    id: id,
    dirId: dirId,
    label: label,
    cli: parseCli(cli),
    kind: SessionKind.terminal,
    createdAt: createdAt ?? DateTime.now(),
  );
}

/// 任务的一个角色绑定：名字 + 说明。一个任务最多 8 个，上限由服务端把关
/// （src/task-shell/role-bindings.js），这里不重复实现一遍。
class AirRoleBinding {
  const AirRoleBinding({
    required this.name,
    required this.prompt,
    this.locked = false,
    this.employeeId,
  });

  final String name;
  final String prompt;
  final bool locked;
  final String? employeeId;

  static AirRoleBinding fromJson(Map<String, dynamic> json) => AirRoleBinding(
    name: '${json['name'] ?? ''}',
    prompt: '${json['prompt'] ?? ''}',
    locked: json['locked'] == true,
    employeeId: json['employeeId'] as String?,
  );

  Map<String, dynamic> toJson() => {
    'name': name,
    'prompt': prompt,
    if (locked) 'locked': true,
    if (employeeId != null) 'employeeId': employeeId,
  };
}

/// 任务当前的角色绑定，连同它的版本号。写回时必须带上这个版本 —— 没有它就
/// 成了盲写，两个页面同时改会互相覆盖。
class AirRoleBindings {
  const AirRoleBindings({required this.version, required this.bindings});

  const AirRoleBindings.empty() : version = 0, bindings = const [];

  final int version;
  final List<AirRoleBinding> bindings;

  static AirRoleBindings fromJson(Map<String, dynamic>? json) {
    if (json == null) return const AirRoleBindings.empty();
    return AirRoleBindings(
      version: (json['version'] as num?)?.toInt() ?? 0,
      bindings: ((json['bindings'] as List?) ?? const [])
          .map(
            (e) => AirRoleBinding.fromJson((e as Map).cast<String, dynamic>()),
          )
          .toList(),
    );
  }
}

/// `/api/air` 的客户端。Air 的任务创建是三步事务（建任务 → 绑角色 → 发第一条
/// 消息），所以三步都收在这里，界面不需要知道中间的 clientMsgId 约定。
/// `/api/air/todos/ignore` 的回执：这次是忽略还是取消，加上服务端算好的两份
/// 清单（有效忽略 / 手动待办）与被忽略任务的类型。客户端按它重铺快照，不自己
/// 猜互斥关系 —— 两份清单各自独立。
class AirTodoIgnoreResult {
  const AirTodoIgnoreResult({
    required this.ignored,
    this.kind,
    this.taskIds = const [],
    this.todos = const [],
  });

  final bool ignored;

  /// 被忽略任务的类型：`error` / `waiting`；取消忽略时为 null。
  final String? kind;
  final List<String> taskIds;
  final List<String> todos;
}

class AirService {
  AirService({required this.settings, http.Client? httpClient})
    : _http = httpClient ?? http.Client(),
      _ownsClient = httpClient == null;

  final SettingsService settings;
  final http.Client _http;
  final bool _ownsClient;

  /// 读。写要走 [_post] —— 这里刻意不留一个「可选的方法」参数：它默认 GET 的
  /// 时候，建任务、发第一条消息、加目录三个调用点全都静悄悄变成了带 body 的
  /// GET（body 进不了请求，服务端当它不存在），而界面看起来一切正常。
  Future<Map<String, dynamic>> _get(String path) => _send('GET', path);

  /// 写。第二个参数是请求体，空对象也行 —— 有些路由（核验交付）本来就没有参数。
  Future<Map<String, dynamic>> _post(
    String path, [
    Map<String, dynamic>? body,
  ]) => _send('POST', path, body);

  /// 删。撤销分享、移除共享工作区都是 DELETE，用 `_post` 发过去服务端只会当
  /// 路由不存在。
  Future<Map<String, dynamic>> _delete(String path) => _send('DELETE', path);

  Future<Map<String, dynamic>> _send(
    String method,
    String path, [
    Map<String, dynamic>? body,
  ]) async => _checked(await _request(method, path, body: body));

  WsTicketClient airTickets() => WsTicketClient(
    post: (endpoint, {required headers, required body}) =>
        _http.post(endpoint, headers: headers, body: body),
  );

  static String _airQuery(String path, Map<String, dynamic> query) => Uri(
    path: path,
    queryParameters: {
      for (final e in query.entries)
        if (e.value != null)
          e.key: e.value is Map ? jsonEncode(e.value) : '${e.value}',
    },
  ).toString();

  Future<Map<String, dynamic>?> readAirSync(Map<String, dynamic> query) async {
    final response = await _request('GET', _airQuery('/api/air/sync', query));
    if ([404, 405, 501].contains(response.statusCode)) return null;
    final body = _checked(response);
    // Older demo/proxy implementations may return an unversioned snapshot.
    return body['cursor'] is String ? body : null;
  }

  Future<Map<String, dynamic>> readAirPage(Map<String, dynamic> query) =>
      _get(_airQuery('/api/air/page', query));

  Future<Map<String, dynamic>> readTaskGroups() => _get('/api/air/groups');

  Future<Map<String, dynamic>> saveTaskGroups(
    int revision,
    List<Map<String, dynamic>> folders,
  ) async {
    final response = await _request(
      'POST',
      '/api/air/groups',
      body: {'revision': revision, 'folders': folders},
    );
    if (response.statusCode == 409) {
      throw const AirTaskActionException('group_conflict');
    }
    return _checked(response);
  }

  Future<Map<String, dynamic>> deleteTaskGroup(
    int revision,
    String groupId,
    List<String> taskIds,
  ) async {
    final response = await _request(
      'POST',
      '/api/air/groups/delete',
      body: {
        'revision': revision,
        'groupId': groupId,
        'taskIds': taskIds,
        'confirmed': true,
      },
      taskDeletion: true,
    );
    if (response.statusCode == 409) {
      throw const AirTaskActionException('group_conflict');
    }
    return _checked(response);
  }

  Future<Map<String, dynamic>> readTaskTopics() => _get('/api/air/topics');

  // The gateway allows the auxiliary model up to two minutes per batch.
  Future<Map<String, dynamic>> groupTaskTopics({
    Map<String, dynamic>? body,
  }) async => _checked(
    await _request(
      'POST',
      '/api/air/topics',
      body: body,
      timeout: const Duration(seconds: 130),
    ),
  );

  /// 上一份 `/api/air` 快照的 ETag 与正文。快照每 15 秒轮询一次，绝大多数轮次
  /// 内容没变：带上 If-None-Match，服务端回 304（`src/workspace/air-routes.js`
  /// 的 conditionalBody，Web air.js 同一约定），就不必经隧道再搬一遍 ~900KB。
  String? _snapshotEtag;
  Map<String, dynamic>? _snapshotBody;

  Future<Map<String, dynamic>> _getSnapshot() async {
    final etag = _snapshotEtag;
    final cached = _snapshotBody;
    final response = await _request(
      'GET',
      '/api/air',
      extraHeaders: {if (etag != null && cached != null) 'If-None-Match': etag},
    );
    if (response.statusCode == 304 && cached != null) return cached;
    final result = _checked(response);
    final fresh = response.headers['etag'];
    _snapshotEtag = fresh != null && fresh.isNotEmpty ? fresh : null;
    _snapshotBody = _snapshotEtag == null ? null : result;
    return result;
  }

  Map<String, dynamic> _checked(http.Response response) {
    final result = _decode(response);
    if (response.statusCode >= 400 || result['ok'] == false) {
      if (result['code'] == 'task_shell_task_limit' ||
          result['error'] == 'task_shell_task_limit') {
        throw const AirTaskCapacityException();
      }
      throw Exception(
        result['message'] ?? result['code'] ?? 'HTTP ${response.statusCode}',
      );
    }
    return result;
  }

  Future<http.Response> _request(
    String method,
    String path, {
    Map<String, dynamic>? body,
    Map<String, String> extraHeaders = const {},
    bool taskDeletion = false,
    Duration timeout = const Duration(seconds: 30),
  }) async {
    final uri = Uri.parse(settings.buildHttpUrl(path));
    final headers = {
      'Content-Type': 'application/json',
      'X-Access-Token': settings.token,
      ...extraHeaders,
    };
    final request = switch (method) {
      'GET' => _http.get(uri, headers: headers),
      'PATCH' => _http.patch(
        uri,
        headers: headers,
        body: jsonEncode(body ?? {}),
      ),
      'DELETE' =>
        body == null
            ? _http.delete(uri, headers: headers)
            : _http.delete(uri, headers: headers, body: jsonEncode(body)),
      _ => _http.post(uri, headers: headers, body: jsonEncode(body ?? {})),
    };
    // 删除还要清理执行记录和工作区，可能超过普通请求的 30 秒。
    // 客户端等待结束不代表服务端停止，不能据此判断删除失败或自动重试。
    try {
      return await request.timeout(
        taskDeletion ? const Duration(minutes: 2) : timeout,
      );
    } on TimeoutException {
      if (taskDeletion) {
        throw const AirTaskActionException('task_delete_timeout');
      }
      rethrow;
    }
  }

  Map<String, dynamic> _decode(http.Response response) {
    final raw = utf8.decode(response.bodyBytes);
    try {
      return Map<String, dynamic>.from(jsonDecode(raw) as Map);
    } catch (_) {
      // 拿回一整页 HTML 说明这个请求根本没落到 API 上（旧版服务没有这些路由），
      // 那句话比「无法识别的数据」有用得多。
      throw Exception(
        RegExp(r'<!doctype|<html', caseSensitive: false).hasMatch(raw)
            ? 'Air 服务接口尚未加载，请重启 MultiCC 服务后重试。'
            : 'Air 服务返回了无法识别的数据（HTTP ${response.statusCode}）。',
      );
    }
  }

  /// 任务生命周期写（归档/恢复、移动、删除）。
  ///
  /// 与 [_send] 只差错误那一句：这三条路由的失败响应是 `{ok:false,
  /// error:'task_busy'}`（`src/task-board/relocate.js` 的 `fail`、`lifecycle.js`
  /// 同款），没有 `message`。照 [_send] 那套会退化成「HTTP 409」，把「为什么
  /// 不行」整句丢掉 —— 而这几条恰恰只在这种时候才有话要说。
  Future<Map<String, dynamic>> _lifecycle(
    String method,
    String path, [
    Map<String, dynamic>? body,
  ]) async {
    final response = await _request(
      method,
      path,
      body: body,
      taskDeletion: method == 'DELETE',
    );
    final result = _decode(response);
    if (response.statusCode >= 400 || result['ok'] == false) {
      final reasons = result['reasons'];
      throw AirTaskActionException(
        '${result['error'] ?? result['code'] ?? (reasons is List && reasons.isNotEmpty ? reasons.first : null) ?? 'HTTP ${response.statusCode}'}',
        reasons: reasons is List
            ? reasons.map((reason) => '$reason').toList(growable: false)
            : const [],
        message: result['message'] is String
            ? result['message'] as String
            : null,
      );
    }
    return result;
  }

  /// Search all lifecycle states, including archived conversations.
  ///
  /// `dirId` 为 null = 跨全部目录（控制台那一页）。不带这个参数，而不是带上
  /// `'all'`：服务端把「没给」和「给了一个叫 all 的目录」分得很清楚，后者会被当成
  /// 一个真实目录名去筛，结果是一条都命不中。
  Future<List<String>> searchTaskIds(
    String query, {
    required String? dirId,
    required bool fullText,
  }) async {
    final paths = [
      Uri(
        path: '/api/task-board/search',
        queryParameters: {
          'q': query,
          if (dirId != null) 'dirId': dirId,
          'limit': '20',
        },
      ).toString(),
      if (fullText)
        Uri(
          path: '/api/search/messages',
          queryParameters: {'q': query, 'limit': '20'},
        ).toString(),
    ];
    Future<Map<String, dynamic>?> read(String path) async {
      try {
        return await _get(path);
      } catch (_) {
        return null;
      }
    }

    final replies = await Future.wait(paths.map(read));
    if (replies.every((reply) => reply == null)) {
      throw StateError('Task search unavailable');
    }
    final ids = <String>{};
    for (var i = 0; i < replies.length; i++) {
      for (final hit in (replies[i]?['results'] as List? ?? const [])) {
        if (hit is! Map) continue;
        final values = i == 0
            ? [hit['taskId']]
            : (hit['taskIds'] as List? ?? const []);
        for (final id in values) {
          if (id is String && id.isNotEmpty) ids.add(id);
        }
      }
    }
    return ids.toList();
  }

  Future<Map<String, dynamic>> archiveInactive() =>
      _post('/api/air/archive-inactive', {});

  Future<AirSnapshot> load() async {
    final data = await _getSnapshot();
    // 远端工作区是第二个请求。它不该拖垮整个快照：这台服务要是还没有这条路由
    // （或者网络正抖），本机的工作区照样得列出来，不该一起变成一片空白。
    List<ExternalFleet> externalFleets = const [];
    try {
      externalFleets = await listExternalFleets();
    } catch (_) {
      externalFleets = const [];
    }
    return AirSnapshot.fromJson(data, externalFleets: externalFleets);
  }

  /// 任务行点开时用它换出可以续接的会话：只读（观察来的）任务只能回到它原来的
  /// 会话，不能在这里接管。
  Future<Map<String, dynamic>> openTask(String taskId) =>
      _get('/api/air/tasks/${Uri.encodeComponent(taskId)}?visit=1');

  /// 主动回收这个目录下闲置的 worktree（Web 目录页那个「现在回收」）。
  ///
  /// 只删本地 checkout，分支与提交始终保留，所以这一步不是「删除」。默认只收过了
  /// 闲置阈值的；[force] 连最近用过的也一起收 —— 只有用户明确点了那一下才带它。
  Future<Map<String, dynamic>> reclaimWorktrees(
    String dirId, {
    bool force = false,
  }) => _post('/api/air/worktrees/reclaim', {
    'dirId': dirId,
    if (force) 'force': true,
  });

  /// 同一个端点，但读的是详情而不是会话：`attribution` / `execution` 只在这一份
  /// 响应里，任务行上那份 `/api/air` 快照没有它们。
  Future<Map<String, dynamic>> taskDetails(
    String taskId, {
    String? before,
    String? messageId,
    bool visit = false,
  }) {
    final params = <String, String>{
      if (before != null) 'before': before,
      if (messageId != null) 'messageId': messageId,
      if (visit) 'visit': '1',
    };
    final path = '/api/air/tasks/${Uri.encodeComponent(taskId)}';
    return _get(
      params.isEmpty ? path : '$path?${Uri(queryParameters: params).query}',
    );
  }

  /// Opening a chat must not download the task details transcript.
  /// The server resolves access and returns the small session projection too.
  Future<Session> openTaskSession(
    String taskId, {
    Session? Function(String)? cachedSession,
  }) async {
    final response = await _request(
      'GET',
      '/api/air/tasks/${Uri.encodeComponent(taskId)}/open',
    );
    if (response.statusCode == 404 || response.statusCode == 405) {
      // Compatibility with a host not yet upgraded; still runs inside the
      // loading page, never before navigation.
      final entry = await openTask(taskId);
      final id =
          entry[entry['readOnly'] == true ? 'sourceSessionId' : 'sessionId'];
      if (id is String && id.isNotEmpty) {
        final session =
            cachedSession?.call(id) ??
            await SessionService(
              settings: settings,
              httpClient: _http,
            ).fetchTaskBoundSession(id);
        if (session != null) return session;
      }
    } else {
      final data = _decode(response);
      if (response.statusCode >= 400 || data['ok'] == false) {
        throw Exception(
          data['message'] ?? data['code'] ?? 'HTTP ${response.statusCode}',
        );
      }
      final session = data['session'];
      if (session is Map &&
          session['id'] is String &&
          (session['id'] as String).isNotEmpty &&
          session['kind'] == 'chat') {
        return Session.fromJson(Map<String, dynamic>.from(session));
      }
    }
    throw StateError('无法打开任务会话，请刷新后重试。');
  }

  /// 重新核验本轮代码的合并记录。它只刷新「交付到哪儿了」这条记录，归属本身仍
  /// 以完整交付条件为准（同 Web `reconcileDelivery`）。
  Future<void> reconcileDelivery(String taskId) =>
      _post('/api/air/tasks/${Uri.encodeComponent(taskId)}/delivery/reconcile');

  /// 归档 / 恢复任务。Web Air 的「归档任务 / 恢复任务」就是往这条路由写
  /// `status`（`public/air.js` 的 `archiveTask`）：归档的任务不再执行，随时可以
  /// 恢复成 `active`。
  Future<void> setTaskLifecycle(String taskId, String status) => _lifecycle(
    'POST',
    '/api/task-board/tasks/${Uri.encodeComponent(taskId)}/status',
    {'status': status},
  );

  /// 手动更改任务身份上的标题。它和会话别名是两件事：任务绑定会话只是执行载体，
  /// Web / App 的任务页都通过这条路由改任务板中的正式标题。
  Future<Map<String, dynamic>> renameTask(String taskId, String title) =>
      _lifecycle(
        'POST',
        '/api/task-board/tasks/${Uri.encodeComponent(taskId)}/title',
        {'title': title},
      );

  /// 把任务移到另一个工作目录。返回体带 `carried`：有未提交改动或未跟踪的新
  /// 文件时，它说明这些东西跟着工作区一起带走了多少（`src/task-board/
  /// relocate.js`）。`carried` 缺失代表这次只搬了干净的工作区。
  Future<Map<String, dynamic>> relocateTask(String taskId, String dirId) =>
      _lifecycle(
        'POST',
        '/api/task-board/tasks/${Uri.encodeComponent(taskId)}/relocate',
        {'dirId': dirId},
      );

  /// 删除任务。默认先做安全检查；界面把 dirty / 未合入风险展示给用户并再次确认
  /// 后，以 [force] 重试。强制删除仍不会越过运行中、共享或被引用的保护。
  Future<void> deleteTask(String taskId, {bool force = false}) => _lifecycle(
    'DELETE',
    '/api/task-board/tasks/${Uri.encodeComponent(taskId)}',
    force ? {'force': true} : null,
  );

  /// 线路目录（员工默认线路下拉用），返回 [{id, appType, name}]。
  Future<List<Map<String, dynamic>>> providerRoutes() async {
    final value = await _get('/api/providers');
    return (value['providers'] as List? ?? const [])
        .whereType<Map>()
        .map((e) => Map<String, dynamic>.from(e))
        .toList();
  }

  Future<Map<String, dynamic>> previewTaskRetention(String dirId) => _get(
    '/api/task-board/directories/${Uri.encodeComponent(dirId)}/retention',
  );

  Future<Map<String, dynamic>> deleteTaskRetention(
    String dirId,
    List<String> taskIds,
  ) async => _checked(
    await _request(
      'POST',
      '/api/task-board/directories/${Uri.encodeComponent(dirId)}/retention',
      body: {'taskIds': taskIds},
      taskDeletion: true,
    ),
  );

  /// 钉住 / 取消钉住一个任务，返回钉住之后的整份清单（顺序就是显示顺序）。
  ///
  /// 单点 toggle 而不是「客户端算好整份再提交」：两台设备同时点的时候，只有
  /// 服务端知道该以谁为准（Web 的 `public/air.js` 走的是同一条路）。
  Future<List<String>> toggleTaskPin(String taskId) async {
    final result = await _post('/api/air/pins/toggle', {'taskId': taskId});
    return ((result['taskIds'] as List?) ?? const []).map((e) => '$e').toList();
  }

  /// 标记 / 取消「手动待办」，返回之后的整份清单。同 [toggleTaskPin] 走单点
  /// toggle，服务端（`src/workspace/todos.js`）是唯一的权威。
  Future<List<String>> toggleTaskTodo(String taskId) async {
    final result = await _post('/api/air/todos/toggle', {'taskId': taskId});
    return ((result['taskIds'] as List?) ?? const []).map((e) => '$e').toList();
  }

  /// 忽略 / 取消忽略一条任务，返回服务端算好的三样：这次是忽略还是取消、
  /// 被忽略任务的类型、有效的忽略清单，以及手动待办清单（忽略与手动待办是两份
  /// 独立清单，互不清除）。
  Future<AirTodoIgnoreResult> toggleTaskTodoIgnore(String taskId) async {
    final result = await _post('/api/air/todos/ignore', {'taskId': taskId});
    return AirTodoIgnoreResult(
      ignored: result['ignored'] == true,
      kind: result['kind'] as String?,
      taskIds: ((result['taskIds'] as List?) ?? const [])
          .map((e) => '$e')
          .toList(),
      todos: ((result['todos'] as List?) ?? const []).map((e) => '$e').toList(),
    );
  }

  /// 把「需要交互」的任务标记为达成目标（`goalState: achieved`）。成功后该任务
  /// 离开「等我处理」；不适用时服务端回 409 `mark_achieved_not_applicable`。
  ///
  /// 走 [_lifecycle] 的报错口径：这条路由的失败响应把原因放在 `code` 里，走
  /// [_send] 会退化成一句 `message`（或 HTTP 状态码），宿主就分不出「当前状态
  /// 不能执行」和别的失败。
  Future<void> markTaskAchieved(String taskId) async {
    await _lifecycle('POST', '/api/air/tasks/mark-achieved', {
      'taskId': taskId,
    });
  }

  /// 建任务。第一条消息由 [sendFirstMessage] 单独发出，中途失败时任务已经存在
  /// —— Web Air 会退回目录并把草稿留在会话存储里，这里用同样的顺序。
  ///
  /// 角色不在这里传：它们建完任务后用 [updateRoles] 写下去，因为绑定说的是
  /// 「下一条消息」而不是「这个任务的身份」（同 Web Air）。
  ///
  /// [runtime] 是输入区那颗 AI 药丸里攒下的线路（CLI / Provider / 模型 / 推理
  /// 强度）。它必须跟着创建一起写下去 —— 任务建好之后再补，第一条消息已经按
  /// 默认线路发出去了。空字段不发，交给服务端用目录默认值填。
  ///
  /// [model] / [rolePrompt] 是服务端建任务时认的两个可选字段（Web 那句
  /// `if (!values.model) delete values.model`），空的不发 —— 传空串会把目录的
  /// 默认模型顶成「空模型」，而不是「跟随默认」。角色说明走的是任务上的
  /// `rolePrompt`，不是 [AirRoleBinding] 那套具名绑定 —— 那边说的是「下一条消息
  /// 用哪个角色」，这里说的是「这个任务本身的角色」。
  ///
  /// 删除「新任务」那张简易表单之后，界面上已经没有入口直接传这两个了（模型跟
  /// [runtime] 一起走，角色走 [AirRoleBinding]）；留着是因为服务端这一对字段还在，
  /// 少一层只能靠拼 JSON 才够得着的接口。
  Future<String> createTask({
    required String dirId,
    required String title,
    required String clientMsgId,
    String? cli,
    String? model,
    String? rolePrompt,
    String? assigneeEmployeeId,
    Map<String, dynamic> runtime = const {},
  }) async {
    final result = await _post('/api/air/tasks', {
      'dirId': dirId,
      'title': title,
      'clientMsgId': clientMsgId,
      if (cli != null && cli.isNotEmpty) 'cli': cli,
      // 空的不发：传空串会把目录的默认模型顶成「空模型」，而不是「跟随默认」。
      if (model != null && model.isNotEmpty) 'model': model,
      if (rolePrompt != null && rolePrompt.isNotEmpty) 'rolePrompt': rolePrompt,
      if (assigneeEmployeeId != null && assigneeEmployeeId.isNotEmpty)
        'assigneeEmployeeId': assigneeEmployeeId,
      // runtime 放最后：输入区那条路把模型装在 runtime 里，两处都有值时以它为准。
      ...runtime,
    });
    return '${result['taskId']}';
  }

  /// 获取虚拟员工列表（路线 B Rust Gateway 原生路由 `/api/employees`）。
  Future<List<Map<String, dynamic>>> listEmployees({
    bool includeArchived = false,
  }) async {
    final path = includeArchived
        ? '/api/employees?includeArchived=1'
        : '/api/employees';
    final res = await _get(path);
    final raw = res['employees'];
    if (raw is! List) return const [];
    return raw.whereType<Map>().map((e) => e.cast<String, dynamic>()).toList();
  }

  /// 在第一条消息发送前为新任务对应的会话写入 `cliAccounts`（对齐 Web `air.js`：
  /// `/api/air/tasks` 只接 `runtime` 线路字段，自持多账号车道的 `cliAccounts`
  /// 通过会话 PATCH 落盘）。
  Future<void> patchSessionCliAccounts(
    String sessionId,
    Map<String, String?> cliAccounts,
  ) async {
    await _send('PATCH', '/api/sessions/${Uri.encodeComponent(sessionId)}', {
      'cliAccounts': cliAccounts,
    });
  }

  /// 发第一条消息。无人值守配置挂在**这一条消息**上（不是任务上）：
  /// `unattended: { goal?, criteria?, maxDurationMinutes? }`，契约见
  /// docs/unattended-mode.md。goal 省略时服务端默认用第一条消息正文；criteria
  /// 可选；maxDurationMinutes 由服务端 limits 收口（默认 120，5..1440）。
  Future<void> sendFirstMessage({
    required String taskId,
    required String text,
    required String clientMsgId,
    Map<String, dynamic>? unattended,
  }) => _post('/api/task-shell-tasks/${Uri.encodeComponent(taskId)}/messages', {
    'text': text,
    'clientMsgId': clientMsgId,
    'intent': 'work',
    if (unattended != null && unattended.isNotEmpty) 'unattended': unattended,
  });

  /// 写入任务的角色绑定。`expectedVersion` 是打开编辑器时读到的版本，
  /// `clientMsgId` 让重试不会变成第二次修改 —— 同一个 id 配同样的内容，服务端
  /// 直接返回上一次的结果；内容不同才会报 `idempotency_conflict`。
  Future<AirRoleBindings> updateRoles(
    String taskId, {
    required int expectedVersion,
    required List<AirRoleBinding> bindings,
    required String clientMsgId,
  }) async {
    final result =
        await _post('/api/air/tasks/${Uri.encodeComponent(taskId)}/roles', {
          'bindings': bindings.map((b) => b.toJson()).toList(),
          'expectedVersion': expectedVersion,
          'clientMsgId': clientMsgId,
        });
    return AirRoleBindings.fromJson(
      (result['roleBindings'] as Map?)?.cast<String, dynamic>(),
    );
  }

  Future<void> addDirectory({
    required String name,
    required String path,
    bool create = true,
  }) =>
      _post('/api/directories', {'name': name, 'path': path, 'create': create});

  /// 删除一个本机工作目录（`DELETE /api/directories/:id`）。删的是登记记录，
  /// 磁盘上的项目文件夹不动；[force] 会连同它名下的会话与 worktree 一起移除。
  Future<void> deleteDirectory(String id, {bool force = true}) => _delete(
    '/api/directories/${Uri.encodeComponent(id)}${force ? '?force=1' : ''}',
  );

  // ── 工作区分享 / 外部舰队（`src/routes/fleet-sharing.js`）─────────────────
  //
  // Web 那边是 `public/manage-fleet-sharing.js`：目录菜单里「↗ 分享工作区」开
  // 一个弹窗，为整个工作区签发一份跨实例的操作授权；对面拿着链接和密码导入，
  // 就以一个「外部工作区」的样子出现在自己的工作区列表里。

  /// 为一个工作区签发分享。密码至少 6 位（服务端也是这条），天数与导入次数
  /// 的合法区间在服务端校验，这里只管原样发过去。
  Future<FleetShare> createFleetShare(
    String fleetId, {
    required String password,
    required int expiresInDays,
    required int maxAccesses,
    String description = '',
  }) async {
    final result =
        await _post('/api/fleets/${Uri.encodeComponent(fleetId)}/share', {
          'password': password,
          'expiresInDays': expiresInDays,
          'maxAccesses': maxAccesses,
          'description': description,
        });
    return FleetShare.fromJson(result);
  }

  Future<List<FleetShare>> listFleetShares(String fleetId) async {
    final result = await _get(
      '/api/fleets/${Uri.encodeComponent(fleetId)}/shares',
    );
    final list = (result['shares'] as List?) ?? const [];
    return list
        .whereType<Map>()
        .map((e) => FleetShare.fromJson(e.cast<String, dynamic>()))
        .toList();
  }

  /// 撤销。已发出去的链接立刻失效（`revokeShare`）。
  Future<void> revokeFleetShare(String fleetId, String token) => _delete(
    '/api/fleets/${Uri.encodeComponent(fleetId)}/share/'
    '${Uri.encodeComponent(token)}',
  );

  /// 导入别台机器的工作区。密码只用于这一次导入，服务端不留（留的是它换回来
  /// 的那对范围授权）。返回导入后的那条记录，好把名字念给使用者听。
  Future<ExternalFleet> importExternalFleet({
    required String shareUrl,
    required String password,
    String alias = '',
  }) async {
    final result = await _post('/api/external-fleets/import', {
      'shareUrl': shareUrl,
      'password': password,
      'alias': alias,
    });
    return ExternalFleet.fromJson(
      (result['fleet'] as Map?)?.cast<String, dynamic>() ?? const {},
    );
  }

  Future<List<ExternalFleet>> listExternalFleets() async {
    final result = await _get('/api/external-fleets');
    final list = (result['fleets'] as List?) ?? const [];
    return list
        .whereType<Map>()
        .map((e) => ExternalFleet.fromJson(e.cast<String, dynamic>()))
        .toList();
  }

  /// 「↻ 刷新远端状态」——重新问一次远端，把会话列表和授权状态拉回来。
  Future<void> refreshExternalFleet(String id) =>
      _post('/api/external-fleets/${Uri.encodeComponent(id)}/refresh');

  /// 「移除共享工作区」——只从本机列表里摘掉，远端那份工作区不动。
  Future<void> removeExternalFleet(String id) =>
      _delete('/api/external-fleets/${Uri.encodeComponent(id)}');

  void close() {
    if (_ownsClient) _http.close();
  }
}

/// Air 的两条「手边记录」：收藏的目录、打开过的任务。和 Web Air 一样存在本机
/// （那边是 localStorage，这边是 SharedPreferences），键名保持一致，方便对照。
class AirLocalStore {
  AirLocalStore._(this._prefs, this.scope);
  final String scope;
  String _key(String value) => scope.isEmpty ? value : 'machine:$scope:$value';

  static const _favoritesKey = 'air:favorites';
  static const _recentKey = 'air:recent-tasks';
  static const _visitedKey = 'air:task-visited-at';
  static const _taskSortKey = 'air:task-sort';
  static const _recentLimit = 24;

  final SharedPreferences _prefs;

  static Future<AirLocalStore> load({String scope = ''}) async =>
      AirLocalStore._(await SharedPreferences.getInstance(), scope);

  List<String> get favorites =>
      _prefs.getStringList(_key(_favoritesKey)) ?? const [];

  List<String> get recentTasks =>
      _prefs.getStringList(_key(_recentKey)) ?? const [];

  String get taskSort =>
      _prefs.getString(_key(_taskSortKey)) == 'visit' ? 'visit' : 'message';

  Map<String, int> get taskVisitedAt {
    try {
      final raw =
          jsonDecode(_prefs.getString(_key(_visitedKey)) ?? '{}') as Map;
      return raw.map(
        (key, value) => MapEntry('$key', (value as num?)?.toInt() ?? 0),
      );
    } catch (_) {
      return const {};
    }
  }

  int visitedAt(String taskId) => taskVisitedAt[taskId] ?? 0;

  Future<void> setTaskSort(String value) => _prefs.setString(
    _key(_taskSortKey),
    value == 'visit' ? 'visit' : 'message',
  );

  /// 收藏最多 5 个；再多就不是「手边」而是另一个目录列表了（同 Web Air 的
  /// `favorites.length < 5`）。
  static const favoriteLimit = 5;

  bool isFavorite(String dirId) => favorites.contains(dirId);

  Future<void> toggleFavorite(String dirId) async {
    final next = favorites.toList();
    if (next.remove(dirId)) {
      // 已经收藏 → 取消。
    } else {
      if (next.length >= favoriteLimit) next.removeAt(0);
      next.add(dirId);
    }
    await _prefs.setStringList(_key(_favoritesKey), next);
  }

  Future<void> rememberTask(String taskId) async {
    final next = recentTasks.toList()..remove(taskId);
    next.insert(0, taskId);
    final kept = next.take(_recentLimit).toList();
    final visited = taskVisitedAt
      ..[taskId] = DateTime.now().millisecondsSinceEpoch;
    visited.removeWhere((id, _) => !kept.contains(id));
    await Future.wait([
      _prefs.setStringList(_key(_recentKey), kept),
      _prefs.setString(_key(_visitedKey), jsonEncode(visited)),
    ]);
  }

  /// 收藏/最近里指向已经被删掉的目录或任务时，把它们从两份记录里清出去，免得
  /// 侧栏留着一个点不开的名字。
  Future<void> prune({
    required Set<String> directoryIds,
    required Set<String> taskIds,
  }) async {
    final keptFavorites = favorites.where(directoryIds.contains).toList();
    if (keptFavorites.length != favorites.length) {
      await _prefs.setStringList(_key(_favoritesKey), keptFavorites);
    }
    final keptRecent = recentTasks.where(taskIds.contains).toList();
    if (keptRecent.length != recentTasks.length) {
      await _prefs.setStringList(_key(_recentKey), keptRecent);
    }
    final visited = taskVisitedAt
      ..removeWhere((id, _) => !taskIds.contains(id));
    await _prefs.setString(_key(_visitedKey), jsonEncode(visited));
  }
}

/// 一次创建动作的两个幂等键。想清楚「同一次重试」和「改了内容再点一次」的区别
/// 是服务端去重的依据：内容指纹没变就复用同一个 id，内容变了就换新的。
class AirCreateAttempt {
  AirCreateAttempt(this.fingerprint, this.createId, this.sendId);

  static int _seq = 0;

  static String _nextId() =>
      'app-air-${DateTime.now().microsecondsSinceEpoch}-${_seq++}';

  final String fingerprint;
  final String createId;
  final String sendId;

  static AirCreateAttempt forFingerprint(
    String fingerprint,
    AirCreateAttempt? previous,
  ) {
    if (previous != null && previous.fingerprint == fingerprint) {
      return previous;
    }
    return AirCreateAttempt(fingerprint, _nextId(), _nextId());
  }
}
