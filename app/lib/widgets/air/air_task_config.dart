import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;

import '../../models/message.dart';
import '../../services/agy_models_service.dart';
import '../../services/settings_service.dart';
import '../../theme.dart';
import '../ai_config_sheet.dart' show prepareAIConfigInputs;
import '../run_config/run_config_presets.dart';
import '../run_config/run_config_sheet.dart';
import '../run_config/run_config_wire.dart';

/// 一个新任务还没创建时选好的执行线路 —— Web 侧是
/// `MultiCCAirSettings.configuration` 的草稿模式（`quickRuntime`）。
///
/// 它只是一份还没落地的选择：任务创建时随 `POST /api/air/tasks` 一起写下去，
/// 第一条消息就按它执行。所以这里没有版本号、没有幂等键，也没有写请求。
class AirTaskRuntime {
  const AirTaskRuntime({
    this.cli = '',
    this.provider = '',
    this.providerName = '',
    this.agyAccountId = '',
    this.agyAccountName = '',
    this.model = '',
    this.effort = '',
    this.claudeWorkflow = false,
    this.preferSubtasks = false,
    this.providerSelection,
    this.smartTierNudge,
    this.subagent,
    this.syncSubagentDefaults = false,
    this.subagentExplicitNone = false,
  });

  final String cli;
  final String provider;

  /// Provider 的显示名。任务记录里存的是 id，药丸上要给人看名字。
  final String providerName;
  final String agyAccountId;
  final String agyAccountName;
  final String model;
  final String effort;
  final bool claudeWorkflow;
  final bool preferSubtasks;

  /// Auto 线路（同协议多个 Provider 按优先级轮换）。选了它就由它决定真正的
  /// provider 和 model，和 Web 一样。
  final SessionProviderSelection? providerSelection;
  final SmartTierNudge? smartTierNudge;

  /// 子任务（子 agent）线路 —— Provider 配置后面那条尾巴。模型为空就是没设，
  /// 和主线路一起写进任务 runtime，第一条消息执行时就带上。
  final SessionSubagent? subagent;

  /// 面板上勾了「同步到全部同 CLI 任务」：建出任务、runtime 落盘之后再发真正的
  /// 同步（不是建任务的一部分，失败不回滚任务）。
  final bool syncSubagentDefaults;

  /// 用户在草稿里**明确选了「随主」**：创建请求要发 `subagent: null`，把家族
  /// 默认顶掉。没点过就是「没决定」，请求里不带这个字段，服务端默认生效。
  final bool subagentExplicitNone;

  bool get isAuto => providerSelection != null;

  /// 服务端快照 `lastRuntime`（最近用过的会话运行时）→ 新任务的起点。
  /// 空 / 没有 cli 就返回 null，由调用方退回「第一条可用 chat 车道」。
  static AirTaskRuntime? fromLast(Map<String, dynamic>? json) {
    if (json == null) return null;
    String s(String key) => (json[key] ?? '').toString();
    final cli = s('cli');
    if (cli.isEmpty) return null;
    final sub = json['subagent'] == null
        ? null
        : SessionSubagent.fromJson(json['subagent']);
    final agyAcct = ((json['cliAccounts'] as Map?)?['agy'] ?? '').toString().trim();
    return AirTaskRuntime(
      cli: cli,
      provider: s('provider'),
      providerName: s('providerName'),
      agyAccountId: agyAcct,
      agyAccountName: s('agyAccountName'),
      model: s('model'),
      effort: s('effort') == 'ultracode' ? 'xhigh' : s('effort'),
      claudeWorkflow: json['claudeWorkflow'] == true || s('effort') == 'ultracode',
      preferSubtasks: json['preferSubtasks'] == true,
      providerSelection: parseProviderSelection(json['providerSelection']),
      subagent: (sub?.providerId ?? '').isEmpty ? null : sub,
    );
  }

  /// 换 CLI 等于换了一整池 Provider 和模型，旧的选择不能带过去。
  AirTaskRuntime withCli(String next) =>
      next == cli ? this : AirTaskRuntime(cli: next);

  AirTaskRuntime copyWith({
    String? provider,
    String? providerName,
    String? agyAccountId,
    String? agyAccountName,
    String? model,
    String? effort,
    SessionProviderSelection? providerSelection,
    bool clearProviderSelection = false,
    SmartTierNudge? smartTierNudge,
    bool clearSmartTierNudge = false,
    bool syncSubagentDefaults = false,
  }) => AirTaskRuntime(
    cli: cli,
    provider: provider ?? this.provider,
    providerName: providerName ?? this.providerName,
    agyAccountId: agyAccountId ?? this.agyAccountId,
    agyAccountName: agyAccountName ?? this.agyAccountName,
    model: model ?? this.model,
    effort: effort ?? this.effort,
    claudeWorkflow: claudeWorkflow,
    preferSubtasks: preferSubtasks,
    providerSelection: clearProviderSelection
        ? null
        : (providerSelection ?? this.providerSelection),
    smartTierNudge: clearSmartTierNudge
        ? null
        : (smartTierNudge ?? this.smartTierNudge),
    subagent: subagent,
    // 保留「同步」需要调用方明确传入，避免主线路微调时续用一次性动作。
    syncSubagentDefaults: syncSubagentDefaults,
    subagentExplicitNone: subagentExplicitNone,
  );

  /// 走哪条线路：Auto 池子认得出是哪份预设就报预设名（同 Web 线路药丸的
  /// matchPresetName），否则报协议名；手选报 Provider 名字，都没选就是目录默认。
  String get routeName {
    if (isAuto) {
      final preset = runConfigPresetNameFor(providerSelection);
      return preset == null
          ? 'Auto ${_protocolLabel(providerSelection!.protocol)}'
          : 'Auto · $preset';
    }
    if (cli == 'agy') {
      if (agyAccountName.isNotEmpty) return agyAccountName;
      if (agyAccountId.isNotEmpty) {
        return '账号 ${agyAccountId.length >= 6 ? agyAccountId.substring(0, 6) : agyAccountId}';
      }
      return '默认账号';
    }
    return providerName.isNotEmpty
        ? providerName
        : (provider.isNotEmpty ? provider : '默认线路');
  }

  /// 没选模型时 agy 由它自己决定（账号里当前那一档），目录回报了就直接写出来，
  /// 不然「默认模型」四个字什么也没说。
  String get modelLabel {
    final acct = agyAccountId.isEmpty ? null : agyAccountId;
    if (model.isNotEmpty) {
      return cli == 'agy'
          ? SessionCli.agy.agyModelLabel(model, effort, agyAccountId: acct)
          : model;
    }
    final now = cli == 'agy' ? AgyModelsService.forAccount(acct).current : null;
    return now == null ? '默认模型' : '默认模型 · ${now.label}';
  }

  /// 「CLI · 线路 · 模型」那一行 —— 和 Web 的 AI 药丸同一句话，同一个顺序。
  String get summary =>
      [cli.isEmpty ? '默认 CLI' : cli, routeName, modelLabel].join(' · ');

  /// 线路和模型部分；输入区把 CLI 显示名接在它前面，合成唯一一颗配置药丸。
  String get routeLabel => [routeName, modelLabel].join(' · ');

  /// 创建任务时要带上的字段。空值不发 —— 服务端把「没传」当成「用目录默认」，
  /// 传一个空字符串反而会把默认值顶掉。
  Map<String, dynamic> toCreateBody() {
    final child = subagent;
    final hasChild =
        child != null &&
        (child.providerId ?? '').isNotEmpty &&
        (child.model ?? '').isNotEmpty;
    return {
      if (cli.isNotEmpty) 'cli': cli,
      if (provider.isNotEmpty) 'provider': provider,
      if (providerSelection != null)
        'providerSelection': providerSelection!.toJson(),
      if (providerSelection?.isSmart == true && smartTierNudge != null)
        'smartTierNudge': smartTierNudge!.name,
      if (model.isNotEmpty) 'model': model,
      if (effort.isNotEmpty) 'effort': effort,
      if (claudeWorkflow) 'claudeWorkflow': true,
      if (preferSubtasks) 'preferSubtasks': true,
      // 子任务尾巴跟着主线路一起走：模型为空就是没设（只挑线路不挑模型 = 随主），
      // 不发 —— 半截配置服务端会当非法拒掉。
      // 未动过的家族默认（inherited）：整个不出现，由服务端按它**当时**的默认
      // 套用并标记 inherited —— 从 lastRuntime 带过来的旧默认不能固化成本任务
      // 自己的设置。
      if (hasChild && child.inherited != true)
        'subagent': {'providerId': child.providerId, 'model': child.model},
      // 用户明确选了「随主」：显式 null 才能把家族默认顶掉。没决定（没点过）时
      // 上面两行都不命中，字段整个不出现 —— 服务端才会套用它自己的默认。
      if (!hasChild && subagentExplicitNone) 'subagent': null,
    };
  }
}

/// 给新任务挑 CLI、线路、模型和推理强度；换 CLI 时面板会清掉旧线路与模型。
///
/// 取消返回 null；确定返回新的一份，由调用方留在输入区，等创建任务时写下去。
Future<AirTaskRuntime?> showAirTaskRuntimeEditor(
  BuildContext context, {
  required SettingsService settings,
  required AirTaskRuntime initial,
  http.Client? httpClient,
  List<String>? availableClis,
}) async {
  final cli = parseCli(initial.cli);
  // 先弹窗、里面填数据：Provider 池是一趟网络请求（codex 那一支连账号模型目录一起
  // 现拉），按下去到面板出现之间不该隔着它 —— 会话那条路（openAIConfigSheet）早就
  // 是这么做的，这里跟上。面板画出来之后这个 future 必然已经落地。
  final initialAgyAccountId =
      initial.agyAccountId.isEmpty ? null : initial.agyAccountId;
  final providersFuture = prepareAIConfigInputs(
    settings,
    cli,
    httpClient: httpClient,
    agyAccountId: initialAgyAccountId,
  );
  if (!context.mounted) return null;
  final picked = await showModalBottomSheet<RunConfigOutcome>(
    context: context,
    isScrollControlled: true,
    backgroundColor: AppColors.panel,
    shape: const RoundedRectangleBorder(
      borderRadius: BorderRadius.vertical(top: Radius.circular(18)),
    ),
    builder: (_) => RunConfigSheetDeferred(
      providers: providersFuture,
      builder: (context, catalog) => RunConfigSheet(
        cli: cli,
        providers: catalog.providers,
        disabledLoginIds: catalog.disabledLoginIds,
        provider: initial.provider,
        agyAccountId: initialAgyAccountId,
        providerSelection: initial.providerSelection,
        model: initial.model,
        claudeWorkflow: initial.claudeWorkflow,
        preferSubtasks: initial.preferSubtasks,
        effort: initial.effort.isEmpty ? cli.defaultEffort : initial.effort,
        subProviderId: initial.subagent?.providerId,
        subModel: initial.subagent?.model,
        // lastRuntime 里带来的那套就是全局默认：没动过时保持「跟随全局默认」，
        // 创建请求不发 subagent（服务端按当前默认套用）。
        subInherited: initial.subagent?.inherited ?? false,
        settings: settings,
        httpClient: httpClient,
        // 新任务 / 草稿：家族默认要先选上；用户明确「随主」时创建请求发显式 null。
        draft: true,
        cliAvailability: {
          for (final candidate in SessionCli.values)
            candidate:
                candidate.name == cli.name ||
                (availableClis?.contains(candidate.name) ?? false),
        },
      ),
    ),
  );
  if (picked == null) return null;

  // 面板已经把这个 future 画出来过，这里只是取回来查名字；prepareAIConfigInputs
  // 自己吞掉了所有网络错误，兜一下只是为了不至于在这条收尾路径上抛出去。
  List<Map<String, dynamic>> providers;
  try {
    providers = (await providersFuture).providers;
  } catch (_) {
    providers = const [];
  }

  // Auto 选中时真正执行的是池子里的第一条线路，面板已经把它当成 provider 交
  // 出来了（见 RunConfigSheetBase._submit），任务记录里也存这一条 —— 否则药丸
  // 会显示「Auto」，而任务实际上跑在别的 Provider 上。
  final nextCli = picked.switchToCli ?? initial.cli;
  final nextAgyAccountId = picked.cliAccounts?['agy'] ?? '';
  return AirTaskRuntime(
    // 面板上换了 CLI（固定一条换了车道，或池子第一条在别的车道上）就按它建任务。
    cli: nextCli,
    providerSelection: picked.providerSelection,
    smartTierNudge: picked.providerSelection?.isSmart == true
        ? initial.smartTierNudge
        : null,
    provider: picked.provider,
    providerName: picked.provider.isEmpty
        ? ''
        : (_providerNameOf(providers, picked.provider) ?? picked.providerLabel),
    agyAccountId: nextAgyAccountId,
    agyAccountName: nextCli == 'agy' ? picked.providerLabel : '',
    model: picked.model,
    effort: picked.effort,
    claudeWorkflow: picked.claudeWorkflow == true,
    preferSubtasks: picked.preferSubtasks == true,
    // 子任务尾巴和主线路一起交回来。面板已经在模型为空时折成 null（只挑线路
    // 不挑模型 = 没设），这里不再二次判断。
    subagent: picked.subagent,
    // 勾了「同步」：建任务成功之后由建任务那条路补发真正的同步。
    syncSubagentDefaults: picked.syncSubagent,
    // 草稿里明确点了「随主」：创建请求要发显式 null 顶掉家族默认。
    subagentExplicitNone: picked.subagentCleared && picked.subagent == null,
  );
}

/// 协议 id 说成人话。Web 那颗药丸原样吐 `Auto anthropic`（协议 id 抄进界面），
/// 而面板里的 Auto 选项写的是「Auto · Anthropic」—— 同一个界面上两处叫法不一致
/// 更像 bug，所以这里跟面板对齐。
String _protocolLabel(String protocol) => switch (protocol) {
  'anthropic' => 'Anthropic',
  'openai_responses' => 'OpenAI Responses',
  'openai_chat' => 'OpenAI Chat',
  _ => protocol,
};

/// Provider 的显示名。任务记录里存的是 id，药丸上要给人看名字 —— Web 在同一个
/// 位置也是拿 id 回查 `providers` 里的 name。
String? _providerNameOf(List<Map<String, dynamic>> providers, String id) {
  if (id.isEmpty) return null;
  for (final provider in providers) {
    if ('${provider['id']}' == id) return '${provider['name'] ?? id}';
  }
  return null;
}
