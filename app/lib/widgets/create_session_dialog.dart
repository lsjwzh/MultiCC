// 新建会话对话框（角色预设 + provider->model 联动）。自 main_shell.dart 抽出。
//
// 形态：两个 kind 按钮（+ Chat / + Terminal）在 main_shell 里触发本对话框，
// 对话框内部用 CLI 下拉让用户挑选底层 CLI（claude/codex/opencode/zcode/qoder），
// 并按新 CLI 的 appType 重新拉取 provider 池、重建模型/effort/agent 区段。

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;

import '../i18n.dart';
import '../models/message.dart';
import '../models/agent_preset.dart';
import '../models/provider_limit_label.dart';
import '../services/settings_service.dart';
import '../services/manage_service.dart';
import '../services/session_service.dart';
import '../services/claude_models_service.dart';
import '../services/codebuddy_models_service.dart';
import '../services/agy_accounts_service.dart';
import '../services/agy_models_service.dart';
import '../services/commandcode_grok_models_service.dart';
import 'model_menu.dart';
import '../services/codex_models_service.dart';
import '../services/opencode_models_service.dart';
import '../services/qoder_models_service.dart';
import '../theme.dart';
import '../utils/cli_display.dart';
import '../services/agent_preset_service.dart';
import '../widgets/agent_preset_picker_sheet.dart';
import '../widgets/provider_option.dart';
import 'run_config/run_config_models.dart' show runModelChoices;

// ── New-session dialog with role presets + provider->model linkage ───────────

class CreateSessionResult {
  final SessionCli cli;
  final String? label;
  final String? rolePrompt;
  final String? provider;
  final String? model;
  final String? effort;
  final bool claudeWorkflow;
  final bool preferSubtasks;
  final String? agent;
  final Map<String, String?>? cliAccounts;
  CreateSessionResult({
    required this.cli,
    this.label,
    this.rolePrompt,
    this.provider,
    this.model,
    this.effort,
    this.claudeWorkflow = false,
    this.preferSubtasks = false,
    this.agent,
    this.cliAccounts,
  });
}

class CreateSessionDialog extends StatefulWidget {
  final SessionKind kind;
  final SessionCli? defaultCli;
  final List<Map<String, dynamic>> providers;
  final String? defaultProviderId;
  final Map<SessionCli, bool> cliAvailability;
  final SettingsService settings;
  final bool basicMode;

  /// 打开前没备好的那两样（Provider 池、各车道的安装情况）由弹窗自己补：先把弹窗
  /// 摆出来，数据到了再画。调用点因此不必在 `showDialog` 之前 await 一趟往返 ——
  /// Air 的「新建终端」那颗按钮过去就是这么等的，按下去到弹窗出现之间是空白。
  ///
  /// 打开时就把这两样准备好了的调用点保持 false（默认），行为一字不变。
  final bool selfLoad;

  /// 测试与自定义传输用。调用点原来在弹窗外面拉池子时用的是自己那份 client，
  /// 拉的动作搬进来之后得跟着一起进来，否则 mock 断在这里就断不上了。
  final http.Client? httpClient;

  const CreateSessionDialog({
    super.key,
    required this.kind,
    this.defaultCli,
    required this.providers,
    this.defaultProviderId,
    this.cliAvailability = const {},
    required this.settings,
    this.basicMode = false,
    this.selfLoad = false,
    this.httpClient,
  });

  @override
  State<CreateSessionDialog> createState() => CreateSessionDialogState();
}

class CreateSessionDialogState extends State<CreateSessionDialog> {
  late final TextEditingController _nameCtrl;
  late final TextEditingController _roleCtrl;
  late final TextEditingController _agentCtrl;
  late final AgentPresetService _presetSvc;
  AgentPresetIndex? _presetIndex;
  bool _loadingPresets = false;

  /// Picked CLI drives every other section (provider pool, model list, effort
  /// options, agent field). Initialised from [widget.defaultCli] (or Claude as
  /// the safest default) and rebuilt on every CLI change.
  late SessionCli _pickedCli;

  /// Mutable provider pool for the current [_pickedCli]. Re-fetched from the
  /// server when the CLI changes (codex -> 'codex' appType, others -> 'claude');
  /// qoder skips the pool entirely (BYOK).
  List<Map<String, dynamic>> _providers = const [];
  String? _defaultProviderId;

  /// 打开时没拿到安装情况的调用点（`selfLoad`）由 [_loadAvailability] 现问一次。
  late Map<SessionCli, bool> _availability;

  /// 池子正在路上（`selfLoad` 那条路才会真亮起来）：Provider 那一格要说一句
  /// 「正在读取」，别只摆一个「默认登录」让人以为没有线路可选。
  bool _loadingProviders = false;
  bool _terminalDisabled = false;
  bool get _needsAccount => _pickedCli == SessionCli.agy &&
      _agyAccounts?.requiresAccount == true && _pickedAgyAccountId.isEmpty;
  bool get _needsProvider => _terminalDisabled && (_pickedProvider ?? '').isEmpty;

  /// 整机一条能跑的车道都没有。这句提示原来在调用点、等安装情况回来才判；判定
  /// 搬进来之后弹窗先出、随后自己换成这句话和一颗关闭（见 [build]）。
  bool _hostNoCli = false;

  String? _pickedProvider; // null or '' = default; id = that provider
  String _pickedAgyAccountId = '';
  AgyAccountsSnapshot? _agyAccounts;
  String? _pickedModel;
  String _modelFilter = '';
  late String _pickedEffort;
  bool _workflow = false;
  bool _preferSubtasks = false;
  bool get _supportsWorkflow => _isClaude && _modelEfforts.contains('xhigh') &&
      !_providers.any((p) => p['id'] == _effectiveProviderId && p['cliRelay'] == true);
  bool _customModel = false;
  final _customModelCtrl = TextEditingController();

  bool get _isClaude => _pickedCli.isClaudeFamily;
  bool get _isCodex => _pickedCli.isCodexFamily;
  String? get _effectiveAgyAccountId =>
      _pickedAgyAccountId.isEmpty ? null : _pickedAgyAccountId;

  /// 这张弹窗能给哪种会话挑哪条车道，是车道的事实（服务端 cli-capability 的 kinds
  /// 列），不是这里的分支：chat 只给常驻车道（`codex exec` 那个一次性可执行文件归
  /// 终端），终端反过来只给能真跑起来的原生命令。退役别名（`claude-exp` /
  /// `codex-exp`）仍能解析旧会话，但绝不进选择器。
  Iterable<SessionCli> get _selectableClis {
    final kind = widget.kind == SessionKind.chat ? 'chat' : 'terminal';
    return SessionCli.values.where(
      (cli) => canonicalCliLane(cli.name) == cli.name && cliOffersIn(cli.name, kind),
    );
  }

  bool get _isQoder => _pickedCli == SessionCli.qoder;
  List<String> get _modelEfforts => _pickedCli.effortOptionsForModel(
    _customModel ? _customModelCtrl.text : _pickedModel,
    agyAccountId: _effectiveAgyAccountId,
  );

  String get _defaultEffort => _pickedCli.defaultEffort;
  bool get _hasConcreteDefaultProvider =>
      _defaultProviderId != null &&
      _defaultProviderId!.isNotEmpty &&
      _providers.any((p) => p['id'] == _defaultProviderId);
  String get _effectiveProviderId {
    final picked = _pickedProvider;
    if (picked != null && picked.isNotEmpty) return picked;
    return _defaultProviderId ?? '';
  }

  /// A CLI is selectable when the host reports it available. Unknown entries
  /// (empty availability map, e.g. cold start with no sessions to probe) fall
  /// back to available so the user is never blocked from creating a session.
  bool _cliAvailable(SessionCli cli) => _availability[cli] ?? true;

  /// 兜底车道（`codex exec`，计划淘汰）的说明：这条车道对外也叫 Codex（区别在小字
  /// codex exec），所以这里必须点出该换到哪条，光说「计划淘汰」用户分不出该选谁。
  /// 文案与 web 选择器共用 i18n 词条。
  String _deprecationNoteText(SessionCli cli) {
    final replacement = cli.replacedByLane?.displayName;
    return replacement == null
        ? t('cliLaneDeprecatedNote')
        : '${t('cliLaneDeprecatedNote')} · $replacement';
  }

  /// 线路下拉里那一行大字：产品名（未安装时带后缀）。
  String _cliOptionMain(SessionCli cli) => _cliAvailable(cli)
      ? cli.displayName
      : '${cli.displayName}${t('cliNotInstalledSuffix')}';

  /// 大字配色：装了是正文色，没装是灰的（和列表里其它缺失项一致）。
  Color _cliOptionColor(SessionCli cli) =>
      _cliAvailable(cli) ? const Color(0xFF233249) : const Color(0xFF8a9aab);

  /// 新建会话只显示产品名，引擎实现不作为用户选项。
  Widget _cliOptionLabel(SessionCli cli) => Text(
    _cliOptionMain(cli),
    maxLines: 1,
    overflow: TextOverflow.ellipsis,
    style: TextStyle(color: _cliOptionColor(cli), fontSize: 13),
  );

  /// 收起的那一格里的同一项：只有大字（那份两行式是菜单用的，见 [_cliOptionLabel]）。
  Widget _cliOptionClosedLabel(SessionCli cli) => Text(
    _cliOptionMain(cli),
    maxLines: 1,
    overflow: TextOverflow.ellipsis,
    style: TextStyle(color: _cliOptionColor(cli), fontSize: 13),
  );

  static const TextStyle _providerOptionStyle = TextStyle(
    color: Color(0xFF233249),
    fontSize: 13,
  );

  /// provider 那一行大字：默认前缀 + 名字 + 订阅标记 + 模型（限额摘要是第二行，
  /// 不进这行）。菜单项与收起字段共用，免得两处各拼一遍又对不上。
  String _providerMain(Map<String, dynamic> p) =>
      '${p['id'] == _defaultProviderId ? t('defaultProviderPrefix') : ''}${p['name']}'
      '${p['isOfficial'] == true ? t('subscriptionSuffix') : ''}'
      '${(p['model'] as String? ?? '').isNotEmpty ? ' · ${p['model']}' : ''}';

  @override
  void initState() {
    super.initState();
    _nameCtrl = TextEditingController();
    _roleCtrl = TextEditingController();
    _agentCtrl = TextEditingController();
    _presetSvc = AgentPresetService(settings: widget.settings);
    // 先落地：下面挑默认 CLI 的第一句就要问 [_cliAvailable]。
    _availability = widget.cliAvailability;
    _pickedCli = widget.defaultCli ?? SessionCli.claude;
    // If the requested default CLI isn't installed on this host, fall back to
    // the first available one (or keep Claude when nothing is known).
    if (!_selectableClis.contains(_pickedCli) || !_cliAvailable(_pickedCli)) {
      for (final cli in _selectableClis) {
        if (_cliAvailable(cli)) {
          _pickedCli = cli;
          break;
        }
      }
    }
    _providers = widget.providers;
    _defaultProviderId = widget.defaultProviderId;
    if (_hasConcreteDefaultProvider) _pickedProvider = _defaultProviderId;
    _pickedEffort = _defaultEffort;
    _agyAccounts = AgyAccountsService.cachedFor(widget.settings);
    _loadPresets();
    if (_pickedCli == SessionCli.agy) unawaited(_loadAgyAccounts());
    if (_isQoder) _loadQoderModels();
    if (_isLiveModelCli(_pickedCli)) _loadLiveModels();
    if (_isClaude) _loadClaudeModels();
    if (_isCodex) _loadCodexModels();
    final opts = _currentModelOptions;
    _pickedModel = opts.isNotEmpty ? opts.first.key : null;
    // 调用点没把池子和安装情况备好（`selfLoad`）：弹窗已经在屏幕上了，这两样现补。
    if (widget.selfLoad) unawaited(_bootstrap());
  }

  /// 补数据。顺序有讲究：先问各车道的安装情况（可能把默认 CLI 换成真装了的那个），
  /// 再按最终 CLI 拉 Provider 池 —— 池子是跟着 CLI 走的，先拉等于白拉一趟。
  Future<void> _bootstrap() async {
    await _loadAvailability();
    if (!mounted || _hostNoCli) return;
    // 默认那条没装就换到第一条装了的路。initState 里同一条规则用的是调用点给的
    // 安装情况，那时还是空表；数据刚到，这里再判一次。
    var cli = _pickedCli;
    if (!_cliAvailable(cli)) {
      for (final candidate in _selectableClis) {
        if (_cliAvailable(candidate)) {
          cli = candidate;
          break;
        }
      }
    }
    // force：默认 CLI 没变时也要真去拉一趟池子（这就是这次 bootstrap 的目的）。
    await _onCliChanged(cli, force: true);
  }

  /// 各车道的安装情况。调用点给了就用它，没给（`selfLoad`）自己问一次 ——
  /// 「整机一个 CLI 都没有」这条兜底要等它回来才判得了。
  Future<void> _loadAvailability() async {
    if (widget.cliAvailability.isNotEmpty) return;
    Map<SessionCli, bool> availability = const {};
    try {
      final installInfo = await SessionService(
        settings: widget.settings,
        httpClient: widget.httpClient,
      ).fetchCliInstallSpecs();
      final raw = installInfo['availability'];
      if (raw is Map) {
        availability = {
          for (final cli in SessionCli.values)
            cli: raw[cli.name] is Map
                ? raw[cli.name]['available'] == true
                : false,
        };
      }
    } catch (_) {}
    if (!mounted || availability.isEmpty) return;
    setState(() {
      _availability = availability;
      _hostNoCli = !SessionCli.values.any((cli) => availability[cli] == true);
    });
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    _roleCtrl.dispose();
    _agentCtrl.dispose();
    _customModelCtrl.dispose();
    super.dispose();
  }

  /// Fetch the signed-in Qoder account's catalog and re-seed the model field
  /// once it lands. No-op when the list is already warm or unavailable — the
  /// dropdown just keeps the built-in routing tiers.
  Future<void> _loadQoderModels() async {
    final before = QoderModelsService.cached.length;
    try {
      await QoderModelsService(settings: widget.settings).load();
    } catch (_) {}
    if (!mounted || !_isQoder || QoderModelsService.cached.length == before) {
      return;
    }
    setState(() {
      final opts = _currentModelOptions;
      final current = _customModel ? null : _pickedModel;
      if (current != null && opts.any((e) => e.key == current)) return;
      _pickedModel = opts.isNotEmpty ? opts.first.key : null;
    });
  }

  static bool _isLiveModelCli(SessionCli cli) =>
      cli == SessionCli.codebuddy ||
      cli == SessionCli.commandcode ||
      cli == SessionCli.grok ||
      cli == SessionCli.agy;

  String _modelGroupOf(String key) =>
      _pickedCli == SessionCli.commandcode
      ? CommandCodeModelsService.groupOf(key)
      : '';

  /// How many live models the picked self-account CLI has cached right now.
  int _liveModelCount(SessionCli cli) => switch (cli) {
    SessionCli.codebuddy => CodebuddyModelsService.cached.length,
    SessionCli.commandcode => CommandCodeModelsService.cached.length,
    SessionCli.grok => GrokModelsService.cached.length,
    SessionCli.agy => AgyModelsService.forAccount(_effectiveAgyAccountId).cached.length,
    _ => 0,
  };

  Future<void> _fetchLiveModels(SessionCli cli) async {
    switch (cli) {
      case SessionCli.codebuddy:
        await CodebuddyModelsService(settings: widget.settings).load();
      case SessionCli.commandcode:
        await CommandCodeModelsService(settings: widget.settings).load();
      case SessionCli.grok:
        await GrokModelsService(settings: widget.settings).load();
      case SessionCli.agy:
        await AgyModelsService(
          settings: widget.settings,
          httpClient: widget.httpClient,
        ).load(accountId: _effectiveAgyAccountId);
      default:
        break;
    }
  }

  Future<void> _loadAgyAccounts() async {
    try {
      final snap = await AgyAccountsService(
        settings: widget.settings,
        httpClient: widget.httpClient,
      ).load(force: true);
      if (!mounted) return;
      setState(() {
        _agyAccounts = snap;
        if (_pickedAgyAccountId.isNotEmpty &&
            snap.findById(_pickedAgyAccountId) == null) {
          _pickedAgyAccountId = '';
        }
      });
    } catch (_) {}
  }

  /// WorkBuddy / Command Code / Grok twin of [_loadQoderModels]: pull the host
  /// CLI's live catalog and re-seed the model field once it lands.
  Future<void> _loadLiveModels() async {
    final cli = _pickedCli;
    final before = _liveModelCount(cli);
    try {
      await _fetchLiveModels(cli);
    } catch (_) {}
    if (!mounted || _pickedCli != cli || _liveModelCount(cli) == before) {
      return;
    }
    setState(() {
      final opts = _currentModelOptions;
      final current = _customModel ? null : _pickedModel;
      if (current != null && opts.any((e) => e.key == current)) return;
      _pickedModel = opts.isNotEmpty ? opts.first.key : null;
    });
  }

  /// Pull the CLI-bundle model list and re-seed the model field once it lands.
  /// No-op when the list is already warm or unavailable — the dropdown just
  /// keeps the built-in table.
  Future<void> _loadClaudeModels() async {
    final before = ClaudeModelsService.cached.length;
    try {
      await ClaudeModelsService(settings: widget.settings).load();
    } catch (_) {}
    if (!mounted || !_isClaude || ClaudeModelsService.cached.length == before) {
      return;
    }
    setState(() {
      final opts = _currentModelOptions;
      final current = _customModel ? null : _pickedModel;
      if (current != null && opts.any((e) => e.key == current)) return;
      _pickedModel = opts.isNotEmpty ? opts.first.key : null;
    });
  }

  Future<void> _loadCodexModels({bool forceRefresh = true}) async {
    try {
      await CodexModelsService(
        settings: widget.settings,
      ).load(forceRefresh: forceRefresh);
    } catch (_) {}
    if (!mounted || !_isCodex) return;
    setState(() {
      final opts = _currentModelOptions;
      final current = _customModel ? null : _pickedModel;
      if (current != null && opts.any((entry) => entry.key == current)) return;
      _pickedModel = opts.isNotEmpty ? opts.first.key : null;
    });
  }

  Future<void> _loadPresets() async {
    setState(() => _loadingPresets = true);
    try {
      _presetIndex = await _presetSvc.fetchIndex();
    } catch (_) {}
    if (!mounted) return;
    setState(() => _loadingPresets = false);
  }

  /// Build the model options for the current provider selection.
  /// Official Codex uses the account catalog; relays keep provider options;
  /// Claude falls back to its CLI-derived catalog.
  List<MapEntry<String, String>> get _currentModelOptions {
    // Live Qoder catalog once _loadQoderModels() lands; routing tiers until then.
    if (_isQoder) return QoderModelsService.options();
    // Vendor-auth CLIs with a static catalog (no provider pool, no fetch API).
    if (_pickedCli == SessionCli.codebuddy) {
      return CodebuddyModelsService.options();
    }
    if (_pickedCli == SessionCli.pi) return const [MapEntry('', '默认（跟随 Pi 配置）')];
    if (_pickedCli == SessionCli.agy) {
      return AgyModelsService.options(_effectiveAgyAccountId);
    }
    if (_pickedCli == SessionCli.dsh) return kDshModelOptions;
    if (_pickedCli == SessionCli.commandcode) {
      return CommandCodeModelsService.options();
    }
    if (_pickedCli == SessionCli.grok) return GrokModelsService.options();
    if (_pickedCli == SessionCli.opencode && _effectiveProviderId.isEmpty) {
      return [
        const MapEntry('', '默认（跟随 OpenCode 设置）'),
        ...openCodeNativeModelOptions(
          _providers,
        ).map((model) => MapEntry(model, model)),
      ];
    }
    Map<String, dynamic>? prov;
    final providerId = _effectiveProviderId;
    for (final p in _providers) {
      if (p['id'] == providerId) {
        prov = p;
        break;
      }
    }
    if (_pickedCli == SessionCli.builtin && prov?['builtinSource'] == true) {
      return [
        for (final model in runModelChoices(_pickedCli, providerId, _providers))
          MapEntry(model, model.isEmpty ? '线路默认' : model),
      ];
    }
    if (_isCodex && (prov == null || prov['isOfficial'] == true)) {
      return CodexModelsService.options();
    }
    // Alias-mapped relays (e.g. iFlytek): expose the tiers directly, each option
    // reading "opus -> claude-opus-4-8 (GLM5.2)". The tier key is the value - the
    // server honors session.model === opus/sonnet/haiku/fable as a wire model.
    final map = prov?['aliasMap'];
    if (map is Map) {
      const order = ['opus', 'sonnet', 'haiku', 'fable'];
      final tiers = <MapEntry<String, String>>[];
      for (final t in order) {
        final v = map[t];
        if (v is Map && v['model'] != null) {
          final m = v['model'].toString();
          final name = v['name']?.toString();
          tiers.add(
            MapEntry(
              t,
              '$t -> $m${(name != null && name.isNotEmpty) ? ' ($name)' : ''}',
            ),
          );
        }
      }
      if (tiers.isNotEmpty) return tiers;
    }
    final opts = prov?['modelOptions'];
    if (opts is List && opts.isNotEmpty) {
      if (_pickedCli == SessionCli.builtin) {
        return [
          const MapEntry('', '默认（跟随 Provider / AI 助手配置）'),
          ...opts
              .map((m) => m.toString())
              .where((s) => s.trim().isNotEmpty)
              .map((s) => MapEntry<String, String>(s, s)),
        ];
      }
      return opts
          .map((m) => m.toString())
          .map((s) => MapEntry<String, String>(s, s))
          .toList();
    }
    if (_pickedCli == SessionCli.builtin) {
      return const [MapEntry('', '默认（跟随 Provider / AI 助手配置）')];
    }
    // Empty provider follows the configured default provider for this CLI:
    // Codex should still show GPT / XF model choices instead of a Claude list.
    // No provider (or provider without modelOptions): Claude falls back to its
    // CLI-derived list. Official Codex already returned above.
    // Live CLI-bundle list once _loadClaudeModels() lands; static table until then.
    return _isClaude ? ClaudeModelsService.options() : const [];
  }

  String _providerIdForPresetDefault(AgentPreset preset) {
    final declared = preset.defaultProviderId ?? '';
    if (declared.isNotEmpty && _providers.any((p) => p['id'] == declared)) {
      return declared;
    }
    final key = preset.defaultProviderKey.toLowerCase();
    final model = preset.defaultModel;
    if (key == 'xf-maas-coding') {
      for (final p in _providers) {
        final opts = (p['modelOptions'] as List? ?? [])
            .map((e) => e.toString())
            .toList();
        if (model.isNotEmpty && opts.contains(model)) return p['id'] as String;
      }
      for (final p in _providers) {
        final name = (p['name'] ?? '').toString().toLowerCase();
        if (name.contains('讯飞') ||
            name.contains('xf') ||
            name.contains('maas')) {
          return p['id'] as String;
        }
      }
    }
    if (key == 'openai-codex') {
      for (final p in _providers) {
        final name = (p['name'] ?? '').toString().toLowerCase();
        if (name.contains('openai') ||
            name.contains('codex 官方') ||
            name.contains('官方')) {
          return p['id'] as String;
        }
      }
      for (final p in _providers) {
        final opts = (p['modelOptions'] as List? ?? [])
            .map((e) => e.toString())
            .toList();
        if (opts.any((m) => m.startsWith('gpt-'))) return p['id'] as String;
      }
    }
    return '';
  }

  void _applyPresetDefaults(AgentPreset preset) {
    // Preset only applies when it targets the CLI the user has currently
    // picked (not the original widget.cli the dialog opened with).
    final presetCli = parseCli(preset.defaultCli.trim().toLowerCase());
    if (presetCli != _pickedCli) return;

    final providerId = _providerIdForPresetDefault(preset);
    if (providerId.isNotEmpty) _pickedProvider = providerId;

    final opts = _currentModelOptions;
    final model = preset.defaultModel;
    if (model.isNotEmpty) {
      if (opts.any((e) => e.key == model)) {
        _pickedModel = model;
        _customModel = false;
        _customModelCtrl.clear();
      } else {
        _pickedModel = null;
        _customModel = true;
        _customModelCtrl.text = model;
      }
    }

    final effort = preset.defaultEffort;
    final validEfforts = _modelEfforts;
    if (validEfforts.contains(effort)) _pickedEffort = effort;
  }

  Future<void> _pickPreset() async {
    final id = await showModalBottomSheet<String>(
      context: context,
      isScrollControlled: true,
      backgroundColor: Colors.transparent,
      builder: (_) =>
          AgentPresetPickerSheet(service: _presetSvc, index: _presetIndex),
    );
    if (id == null || !mounted) return;
    // 先弹窗、后拉数据：替换提示是固定文案，没必要等预设正文从服务端回来才问。
    // 正文在用户点头之后才真的需要，拉取跟着挪到那里。
    if (_roleCtrl.text.trim().isNotEmpty) {
      final ok = await showDialog<bool>(
        context: context,
        builder: (c) => AlertDialog(
          backgroundColor: const Color(0xFFf8fbff),
          title: Text(
            t('roleReplaceTitle'),
            style: const TextStyle(color: Color(0xFF233249), fontSize: 15),
          ),
          content: Text(
            t('roleReplaceBody'),
            style: const TextStyle(color: Color(0xFF6f8096), fontSize: 13),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(c, false),
              child: Text(
                t('cancel'),
                style: const TextStyle(color: Color(0xFF6f8096)),
              ),
            ),
            TextButton(
              onPressed: () => Navigator.pop(c, true),
              child: Text(
                t('roleReplaceBtn'),
                style: const TextStyle(color: Color(0xFFb64e43)),
              ),
            ),
          ],
        ),
      );
      if (ok != true || !mounted) return;
    }
    try {
      final preset = await _presetSvc.fetchPreset(id);
      if (!mounted) return;
      setState(() {
        _roleCtrl.text = preset.prompt ?? '';
        _applyPresetDefaults(preset);
      });
    } catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(t('roleLoadFailed', {'error': '$e'}))),
      );
    }
  }

  void _onProviderChanged(String? v) {
    setState(() {
      _pickedProvider = v;
      // Try to preserve the current model selection across provider switches
      // (matching web rebuildModelOptions behavior). If the current model
      // isn't in the new list, fall back to the first option or custom.
      final opts = _currentModelOptions;
      final prevModel = _customModel ? null : _pickedModel;
      if (prevModel != null && opts.any((e) => e.key == prevModel)) {
        // Current model exists in new provider's list - keep it
        _customModel = false;
      } else if (opts.isNotEmpty && opts.first.key.isNotEmpty) {
        _pickedModel = opts.first.key;
        _customModel = false;
      } else {
        _pickedModel = null;
        _customModel = false;
      }
    });
  }

  /// Re-fetch the provider pool for the newly picked CLI and reset the
  /// dependent fields (provider / model / effort) to sensible defaults for
  /// that CLI. Qoder skips the pool entirely (BYOK) but still seeds the model
  /// from its static option list.
  Future<void> _onCliChanged(SessionCli cli, {bool force = false}) async {
    if (cli == _pickedCli && !force) return;
    // Optimistic reset: clear all dependent state so the UI reflects the new
    // CLI immediately. The old provider pool is dropped (it belongs to the
    // previous CLI's appType) and refilled below.
    setState(() {
      _pickedCli = cli;
      _pickedEffort = _defaultEffort;
      _pickedProvider = null;
      _pickedModel = null;
      _customModel = false;
      _customModelCtrl.clear();
      _providers = const [];
      _defaultProviderId = null;
      _loadingProviders = cli.supportsProvider;
      _terminalDisabled = false;
    });
    if (!cli.supportsProvider) {
      // Qoder owns its account/BYOK; no provider pool to fetch. Seed the model
      // from whatever the option list currently offers, then pull the account's
      // real catalog in the background (_loadQoderModels re-seeds on arrival).
      if (!mounted) return;
      setState(() {
        final opts = _currentModelOptions;
        _pickedModel = opts.isNotEmpty ? opts.first.key : null;
      });
      if (cli == SessionCli.qoder) _loadQoderModels();
      if (cli == SessionCli.agy) unawaited(_loadAgyAccounts());
      if (_isLiveModelCli(cli)) _loadLiveModels();
      return;
    }
    // Claude has a provider pool, but Claude Official exposes no modelOptions —
    // warm the CLI-bundle list so the dropdown upgrades once it lands.
    if (cli.isClaudeFamily) _loadClaudeModels();
    if (cli.isCodexFamily) {
      try {
        // 缓存优先。每次换 CLI 都强制联网刷一遍，等于让 Provider 池在 Codex 的
        // 模型接口后面排队（最长 20s）；账号目录的新鲜度由服务端 throttled 的
        // 后台 sync 负责，不该由「打开这张表」来担。
        await CodexModelsService(settings: widget.settings).load();
      } catch (_) {}
    }
    if (cli == SessionCli.opencode) {
      try {
        await OpenCodeModelsService(settings: widget.settings).load();
      } catch (_) {}
    }
    try {
      final d = await ManageService(
        settings: widget.settings,
        httpClient: widget.httpClient,
      ).fetchProvidersForCli(cli.name);
      if (!mounted || cli != _pickedCli) return;
      var providers = (d['providers'] as List? ?? [])
          .map((e) => (e as Map).cast<String, dynamic>())
          .toList();
      if (cli == SessionCli.opencode) {
        providers = mergeOpenCodeNativeProviders(
          providers,
          OpenCodeModelsService.cached,
        );
      }
      String? defaultProviderId;
      final defaults = d['defaults'];
      if (defaults is Map && defaults[cli.poolKey] != null) {
        defaultProviderId = defaults[cli.poolKey].toString();
      }
      setState(() {
        _providers = providers;
        _defaultProviderId = defaultProviderId;
        _terminalDisabled = (cli.isClaudeFamily || cli.isCodexFamily) &&
            ManageService.disabledLoginIds(d).contains('${cli.poolKey}-official');
        _loadingProviders = false;
        if (defaultProviderId != null &&
            defaultProviderId.isNotEmpty &&
            providers.any((p) => p['id'] == defaultProviderId)) {
          _pickedProvider = defaultProviderId;
        }
        final opts = _currentModelOptions;
        _pickedModel = opts.isNotEmpty ? opts.first.key : null;
      });
    } catch (_) {
      // Leave the optimistic empty state in place on failure.
      if (mounted) setState(() => _loadingProviders = false);
    }
  }

  void _submit() {
    String? model;
    if (_customModel) {
      model = _customModelCtrl.text.trim().isNotEmpty
          ? _customModelCtrl.text.trim()
          : null;
    } else {
      model = (_pickedModel != null && _pickedModel!.isNotEmpty)
          ? _pickedModel
          : null;
    }
    final result = CreateSessionResult(
      cli: _pickedCli,
      label: _nameCtrl.text.trim().isNotEmpty ? _nameCtrl.text.trim() : null,
      rolePrompt: _roleCtrl.text.trim().isNotEmpty
          ? _roleCtrl.text.trim()
          : null,
      provider:
          (_pickedProvider != null &&
              _pickedProvider!.isNotEmpty &&
              !isOpenCodeNativeProvider(_pickedProvider!))
          ? _pickedProvider
          : null,
      model: model,
      claudeWorkflow: _supportsWorkflow && _workflow,
      preferSubtasks: widget.kind == SessionKind.chat && _preferSubtasks,
      effort: _modelEfforts.contains(_pickedEffort) ? _pickedEffort : null,
      agent: _pickedCli.supportsAgent && _agentCtrl.text.trim().isNotEmpty
          ? _agentCtrl.text.trim()
          : null,
      cliAccounts: _pickedCli == SessionCli.agy && _pickedAgyAccountId.isNotEmpty
          ? <String, String?>{'agy': _pickedAgyAccountId}
          : null,
    );
    Navigator.of(context).pop(result);
  }

  @override
  Widget build(BuildContext context) {
    // 整机一条能跑的车道都没有（安装情况回来才知道）：这张表开出来也只能空转，
    // 把话说清楚就好。这句提示原在调用点、等请求回来才决定开不开弹窗 —— 判定搬
    // 进来之后弹窗先出，随后自己换成这一屏。
    if (_hostNoCli) {
      return AlertDialog(
        backgroundColor: const Color(0xFFffffff),
        content: Text(
          t('noCompatibleAi'),
          style: const TextStyle(color: Color(0xFF233249), fontSize: 13),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(null),
            child: Text(
              t('cancel'),
              style: const TextStyle(color: Color(0xFF6f8096)),
            ),
          ),
        ],
      );
    }
    final modelOptions = _currentModelOptions;
    final showModelSearch = modelOptions.length > kModelSearchMin;
    return AlertDialog(
      backgroundColor: const Color(0xFFffffff),
      title: Text(
        widget.basicMode
            ? t('startConversation')
            : t('createSessionTitle', {
                'cli': _pickedCli.displayName,
                'kind': widget.kind == SessionKind.chat ? 'Chat' : 'Terminal',
              }),
        style: const TextStyle(color: Color(0xFF20364d), fontSize: 16),
      ),
      content: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            // ── Name ──
            Text(
              t('sessionName'),
              style: const TextStyle(color: Color(0xFF6f8096), fontSize: 11),
            ),
            const SizedBox(height: 4),
            TextField(
              controller: _nameCtrl,
              style: const TextStyle(color: Color(0xFF233249), fontSize: 13),
              decoration: sheetInputDecoration(hint: t('optionalAutoName')),
            ),
            if (widget.basicMode) ...[
              const SizedBox(height: 14),
              Container(
                key: const ValueKey('recommended-ai-summary'),
                padding: const EdgeInsets.all(12),
                decoration: BoxDecoration(
                  color: AppColors.accent.withValues(alpha: 0.08),
                  border: Border.all(
                    color: AppColors.accent.withValues(alpha: 0.28),
                  ),
                  borderRadius: BorderRadius.circular(9),
                ),
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    const Icon(
                      Icons.auto_awesome_rounded,
                      color: AppColors.accent,
                      size: 18,
                    ),
                    const SizedBox(width: 9),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Text(
                            '${t('recommended')} · ${_pickedCli.displayName}',
                            style: const TextStyle(
                              color: Color(0xFF233249),
                              fontSize: 12.5,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                          const SizedBox(height: 3),
                          Text(
                            t('startConversationHint'),
                            style: const TextStyle(
                              color: Color(0xFF6f8096),
                              fontSize: 11,
                              height: 1.35,
                            ),
                          ),
                        ],
                      ),
                    ),
                  ],
                ),
              ),
            ],
            if (!widget.basicMode) ...[
              const SizedBox(height: 12),
              // ── CLI picker (drives provider pool + model/effort/agent) ──
              Text(
                t('cliLabel'),
                style: const TextStyle(color: Color(0xFF6f8096), fontSize: 11),
              ),
              const SizedBox(height: 4),
              DropdownButtonFormField<SessionCli>(
                value: _pickedCli,
                isExpanded: true,
                dropdownColor: const Color(0xFFffffff),
                style: const TextStyle(color: Color(0xFF233249), fontSize: 13),
                decoration: sheetInputDecoration(),
                items: _selectableClis
                    .map(
                      (cli) => DropdownMenuItem<SessionCli>(
                        value: cli,
                        enabled: _cliAvailable(cli),
                        child: _cliOptionLabel(cli),
                      ),
                    )
                    .toList(),
                // 收起字段单独给一份单行文本：DropdownButton 把每个 item 的 child 都摆
                // 进一个 IndexedStack，而 AlertDialog 用 IntrinsicWidth 量内容 —— 内在
                // 尺寸这一问会一路问到 ProviderOption 里那个 LayoutBuilder，它答不了
                // （LayoutBuilder does not support returning intrinsic dimensions），
                // 于是整个弹窗 Layout 报错。菜单里那些两行项不在这条测量路径上。
                selectedItemBuilder: (context) =>
                    _selectableClis.map(_cliOptionClosedLabel).toList(),
                onChanged: (v) {
                  if (v != null) _onCliChanged(v);
                },
              ),
              // 建会话时选到兜底车道（codex exec，计划淘汰）要说一句：这条车道对外
              // 也叫 Codex，只靠名字看不出它是要退役的那条。这句只在 chat 里成立
              // —— 终端要跑的就是那个原生命令，那条车道在终端不是过渡品。
              if (widget.kind == SessionKind.chat &&
                  _pickedCli.isDeprecatedLane) ...[
                const SizedBox(height: 6),
                Text(
                  _deprecationNoteText(_pickedCli),
                  style: const TextStyle(
                    color: Color(0xFFa85a25),
                    fontSize: 11,
                    height: 1.35,
                  ),
                ),
              ],
              const SizedBox(height: 12),
              // ── Role prompt with preset picker ──
              Row(
                children: [
                  Text(
                    t('rolePrompt'),
                    style: const TextStyle(
                      color: Color(0xFF6f8096),
                      fontSize: 11,
                    ),
                  ),
                  const Spacer(),
                  TextButton.icon(
                    icon: const Icon(Icons.auto_awesome, size: 14),
                    label: Text(
                      _loadingPresets ? t('loading') : t('selectRolePreset'),
                      style: const TextStyle(fontSize: 12),
                    ),
                    style: TextButton.styleFrom(
                      foregroundColor: const Color(0xFF1267b5),
                      padding: const EdgeInsets.symmetric(horizontal: 8),
                      minimumSize: const Size(0, 28),
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    onPressed: _loadingPresets ? null : _pickPreset,
                  ),
                ],
              ),
              const SizedBox(height: 4),
              TextField(
                controller: _roleCtrl,
                maxLines: 3,
                style: const TextStyle(color: Color(0xFF233249), fontSize: 13),
                decoration: sheetInputDecoration(
                  hint: t('optionalInheritFleetRole'),
                ),
              ),
              const SizedBox(height: 12),
              if (_pickedCli.supportsProvider) ...[
                // ── Provider ──
                const Text(
                  'Provider',
                  style: TextStyle(color: Color(0xFF6f8096), fontSize: 11),
                ),
                const SizedBox(height: 4),
                if (_loadingProviders) ...[
                  // 池子还在路上：这一句不能省 —— 否则这一格只剩「默认登录」一个
                  // 选项，看着像这台机器上一条线路都没有。Web 的 Air 设置面板在
                  // 同一个位置说的也是这句（air-task-settings.js 用的同一个键）。
                  Text(
                    t('airProviderLoadingList'),
                    style: const TextStyle(
                      color: Color(0xFF0965cf),
                      fontSize: 11,
                    ),
                  ),
                  const SizedBox(height: 4),
                ],
                DropdownButtonFormField<String>(
                  value: _needsProvider ? null : (_pickedProvider ?? ''),
                  hint: Text(_providers.isEmpty ? '没有可用线路' : '请选择线路'),
                  isExpanded: true,
                  dropdownColor: const Color(0xFFffffff),
                  style: const TextStyle(
                    color: Color(0xFF233249),
                    fontSize: 13,
                  ),
                  decoration: sheetInputDecoration(),
                  items: [
                    if (!_hasConcreteDefaultProvider && !_terminalDisabled)
                      DropdownMenuItem(
                        value: '',
                        child: Text(
                          _pickedCli == SessionCli.opencode
                              ? 'OpenCode 原生配置（全部模型）'
                              : _pickedCli == SessionCli.builtin
                              ? '默认（跟随 AI 助手配置）'
                              : t('defaultLogin'),
                          style: const TextStyle(color: Color(0xFF233249)),
                        ),
                      ),
                    ..._providers.map(
                      (p) => DropdownMenuItem(
                        value: p['id'] as String,
                        child: ProviderOption(
                          main: _providerMain(p),
                          detail: providerLimitDetail(p),
                          mainStyle: _providerOptionStyle,
                        ),
                      ),
                    ),
                  ],
                  // 和上面 CLI 那一格同一个理由：收起字段只画一行，别把两行的
                  // ProviderOption（内含 LayoutBuilder）留在 AlertDialog 的内在尺寸
                  // 测量路径上。
                  selectedItemBuilder: (context) => [
                    if (!_hasConcreteDefaultProvider && !_terminalDisabled)
                      Text(
                        _pickedCli == SessionCli.opencode
                            ? 'OpenCode 原生配置（全部模型）'
                            : _pickedCli == SessionCli.builtin
                            ? '默认（跟随 AI 助手配置）'
                            : t('defaultLogin'),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(color: Color(0xFF233249)),
                      ),
                    ..._providers.map(
                      (p) => Text(
                        _providerMain(p),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: _providerOptionStyle,
                      ),
                    ),
                  ],
                  onChanged: _onProviderChanged,
                ),
              ] else if (_pickedCli == SessionCli.agy) ...[
                const Text(
                  '账号',
                  style: TextStyle(color: Color(0xFF6f8096), fontSize: 11),
                ),
                const SizedBox(height: 4),
                DropdownButtonFormField<String>(
                  key: const ValueKey('create-session-agy-account-picker'),
                  value: _needsAccount ? null : _pickedAgyAccountId,
                  hint: const Text('本机登录已禁用，请选择账号'),
                  isExpanded: true,
                  dropdownColor: const Color(0xFFffffff),
                  style: const TextStyle(
                    color: Color(0xFF233249),
                    fontSize: 13,
                  ),
                  decoration: sheetInputDecoration(),
                  items: [
                    if (_agyAccounts?.requiresAccount != true)
                      DropdownMenuItem<String>(
                        value: '',
                        child: Text(
                          (_agyAccounts ?? const AgyAccountsSnapshot())
                              .defaultOptionLabel,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(color: Color(0xFF233249)),
                        ),
                      ),
                    for (final account
                        in _agyAccounts?.accounts ?? const <AgyAccount>[])
                      DropdownMenuItem<String>(
                        value: account.id,
                        child: Text(
                          account.optionLabel,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(color: Color(0xFF233249)),
                        ),
                      ),
                  ],
                  onChanged: (next) {
                    setState(() {
                      _pickedAgyAccountId = (next ?? '').trim();
                    });
                    unawaited(_loadLiveModels());
                  },
                ),
              ] else ...[
                Text(
                  _isQoder
                      ? 'Qoder CN 使用自身账号 / BYOK 配置'
                      : '使用 ${_pickedCli.displayName} 自己的账号',
                  style: const TextStyle(color: Color(0xFF6f8096), fontSize: 11),
                ),
              ],
              // ── Model (linked to provider) ──
              const SizedBox(height: 12),
              Text(
                t('model'),
                style: const TextStyle(color: Color(0xFF6f8096), fontSize: 11),
              ),
              const SizedBox(height: 4),
              if (showModelSearch) ...[
                modelSearchField(
                  onChanged: (v) => setState(() => _modelFilter = v),
                  decoration: sheetInputDecoration(),
                  style: const TextStyle(
                    color: Color(0xFF233249),
                    fontSize: 13,
                  ),
                ),
                const SizedBox(height: 6),
              ],
              DropdownButtonFormField<String>(
                value: _customModel ? '__custom__' : _pickedModel,
                isExpanded: true,
                dropdownColor: const Color(0xFFffffff),
                style: const TextStyle(color: Color(0xFF233249), fontSize: 13),
                decoration: sheetInputDecoration(),
                items: modelMenuItems(
                  keys: [for (final e in modelOptions) e.key, '__custom__'],
                  labelOf: (key) => key == '__custom__'
                      ? t('customOption')
                      : modelOptions.firstWhere((e) => e.key == key).value,
                  groupOf: _modelGroupOf,
                  style: const TextStyle(color: Color(0xFF233249)),
                  headerStyle: const TextStyle(
                    color: Color(0xFF6f8096),
                    fontSize: 11,
                    fontWeight: FontWeight.w600,
                  ),
                  filter: showModelSearch ? _modelFilter : '',
                  keep: _customModel ? '__custom__' : _pickedModel,
                ),
                onChanged: (v) {
                  setState(() {
                    if (v == '__custom__') {
                      _customModel = true;
                      _pickedModel = null;
                    } else {
                      _customModel = false;
                      _pickedModel = v;
                    }
                    if (!_modelEfforts.contains(_pickedEffort)) _pickedEffort = _defaultEffort;
                  });
                },
              ),
              if (_pickedCli == SessionCli.agy &&
                  AgyModelsService.forAccount(_effectiveAgyAccountId).cached.isEmpty) ...[
                const SizedBox(height: 6),
                Text(
                  AgyModelsService.emptyHint,
                  key: const ValueKey('agy-model-diagnostic'),
                  style: const TextStyle(
                    color: Color(0xFF6f8096),
                    fontSize: 11,
                    height: 1.35,
                  ),
                ),
              ],
              if (_isCodex &&
                  CodexModelsService.cached.diagnosticMessage.isNotEmpty) ...[
                const SizedBox(height: 6),
                Text(
                  '${CodexModelsService.cached.diagnosticMessage}'
                  '${CodexModelsService.cached.cliVersion.isNotEmpty ? ' · CLI ${CodexModelsService.cached.cliVersion}' : ''}',
                  key: const ValueKey('codex-model-diagnostic'),
                  style: const TextStyle(
                    color: Color(0xFF6f8096),
                    fontSize: 11,
                    height: 1.35,
                  ),
                ),
              ],
              if (_customModel) ...[
                const SizedBox(height: 6),
                TextField(
                  controller: _customModelCtrl,
                  onChanged: (_) => setState(() {
                    if (!_modelEfforts.contains(_pickedEffort)) _pickedEffort = _defaultEffort;
                  }),
                  style: const TextStyle(
                    color: Color(0xFF233249),
                    fontSize: 13,
                  ),
                  decoration: sheetInputDecoration(
                    hint: _isClaude
                        ? t('claudeModelIdHint')
                        : _isQoder
                        ? 'Qoder 模型或分级 ID'
                        : _pickedCli == SessionCli.codebuddy
                        ? 'WorkBuddy 模型或档位 ID'
                        : _pickedCli == SessionCli.dsh
                        ? 'DeepSeek 模型 ID'
                        : _pickedCli == SessionCli.agy
                        ? 'Antigravity 模型 ID'
                        : _pickedCli == SessionCli.grok
                        ? 'Grok 模型 ID'
                        : _pickedCli == SessionCli.pi
                        ? 'Pi 模型 ID（provider/model 或 model）'
                        : _pickedCli == SessionCli.builtin
                        ? '模型 ID（如 claude-sonnet-4-6 / gpt-5.4）'
                        : t('codexModelIdHint'),
                  ),
                  autofocus: true,
                ),
              ],
              if (_modelEfforts.isNotEmpty) ...[
                const SizedBox(height: 12),
                Text(
                  _pickedCli.effortFieldLabel,
                  style: const TextStyle(
                    color: Color(0xFF6f8096),
                    fontSize: 11,
                  ),
                ),
                const SizedBox(height: 4),
                DropdownButtonFormField<String>(
                  value: _modelEfforts.contains(_pickedEffort) ? _pickedEffort : null,
                  isExpanded: true,
                  dropdownColor: const Color(0xFFffffff),
                  style: const TextStyle(
                    color: Color(0xFF233249),
                    fontSize: 13,
                  ),
                  decoration: sheetInputDecoration(),
                  items: _modelEfforts
                      .map(
                        (e) => DropdownMenuItem(
                          value: e,
                          child: Text(
                            _isClaude
                                ? e
                                : effortShortNameForCli(_pickedCli, e),
                            style: const TextStyle(color: Color(0xFF233249)),
                          ),
                        ),
                      )
                      .toList(),
                  onChanged: (v) =>
                      setState(() => _pickedEffort = v ?? _defaultEffort),
                ),
              ],
              if (_supportsWorkflow)
                SwitchListTile(title: const Text('Claude 动态工作流'), value: _workflow,
                  onChanged: (value) => setState(() => _workflow = value)),
              if (widget.kind == SessionKind.chat)
                SwitchListTile(title: const Text('多用子任务'), value: _preferSubtasks,
                  onChanged: (value) => setState(() => _preferSubtasks = value)),
              if (_pickedCli.supportsAgent) ...[
                const SizedBox(height: 12),
                Text(
                  '${_pickedCli.displayName} Agent',
                  style: const TextStyle(
                    color: Color(0xFF6f8096),
                    fontSize: 11,
                  ),
                ),
                const SizedBox(height: 4),
                TextField(
                  controller: _agentCtrl,
                  maxLength: 80,
                  style: const TextStyle(
                    color: Color(0xFF233249),
                    fontSize: 13,
                  ),
                  decoration: sheetInputDecoration(
                    hint: _pickedCli == SessionCli.opencode
                        ? t('agentBuildHint')
                        : t('agentNameHint'),
                  ).copyWith(counterText: ''),
                ),
              ],
            ],
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(null),
          child: Text(
            t('cancel'),
            style: const TextStyle(color: Color(0xFF6f8096)),
          ),
        ),
        ElevatedButton(
          style: ElevatedButton.styleFrom(
            backgroundColor: const Color(0xFF0965cf),
            foregroundColor: Colors.white,
          ),
          onPressed: _needsAccount || _needsProvider ? null : _submit,
          child: Text(t('create')),
        ),
      ],
    );
  }
}
