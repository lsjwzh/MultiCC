import 'dart:async';

import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;
import '../widgets/agy_signin_dialog.dart';
import '../widgets/claude_signin_dialog.dart';
import '../widgets/named_back_button.dart';
import 'package:url_launcher/url_launcher.dart';

import '../i18n.dart';
import '../models/vendor_quota.dart';
import '../services/agy_accounts_service.dart';
import '../services/manage_service.dart';
import '../services/settings_service.dart';
import '../theme.dart';
import '../utils/cli_display.dart' show cliDisplayName;
import '../widgets/import_share_code_sheet.dart';
import '../widgets/provider_reassign_dialog.dart';
import '../widgets/provider_share_dialogs.dart';
import '../widgets/provider_subscription.dart';

/// 带着选中的连接方式外开 Web 设置页；token 仍按聊天页外开控制台的约定传递。
/// 设置页和 Provider 页共用这一份 URL 构造，避免两处参数漂移。
Future<void> openProviderConnection(SettingsService settings, String section) {
  final uri = Uri.parse(settings.buildHttpUrl('/air')).replace(
    queryParameters: {
      'view': 'provider',
      'providerConnection': section,
      if (settings.isMachineScoped) 'machine': settings.machineId!,
      if (settings.isMachineScoped) 'machineName': settings.machineName!,
      if (settings.machineOrigin.isNotEmpty) 'machineOrigin': settings.machineOrigin,
      if (settings.token.isNotEmpty) 'token': settings.token,
    },
  );
  return launchUrl(uri, mode: LaunchMode.externalApplication);
}

/// Provider 配置。镜像网页管理台的「Provider」页：从 cc-switch 导入/同步，
/// 在 multicc 自己的存储里增删改，设全局默认（claude / codex 各一个）。
/// 每个会话可在聊天页单独切换 provider，互相独立。
class ProviderScreen extends StatefulWidget {
  final SettingsService settings;
  final http.Client? httpClient;
  const ProviderScreen({super.key, required this.settings, this.httpClient});

  @override
  State<ProviderScreen> createState() => _ProviderScreenState();
}

class _ProviderScreenState extends State<ProviderScreen> {
  late final ManageService _manage = ManageService(
    settings: widget.settings,
    httpClient: widget.httpClient,
  );
  late final AgyAccountsService _agySvc = AgyAccountsService(
    settings: widget.settings,
    httpClient: widget.httpClient,
  );

  List<Map<String, dynamic>> _providers = [];
  List<Map<String, dynamic>> _disabledProviders = [];
  final _changingLogins = <String>{};
  Map<String, dynamic> _ccSwitchStatus = const {};
  bool _ccSwitchAvailable = false;
  AgyAccountsSnapshot? _agySnapshot;
  String? _agyBusyId;
  bool _loading = true;
  bool _importing = false;

  /// 「更多连接方式」只保留跨设备和 ZCode/Kimi 这两类低频入口。
  bool _advancedOpen = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _refresh();
  }

  Future<void> _refresh() async {
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final results = await Future.wait<Object?>([
        _manage.fetchProviders(),
        _agySvc.load(force: true).then<Object?>((s) => s, onError: (_) => null),
      ]);
      final d = results[0] as Map<String, dynamic>;
      final agySnap = results[1] as AgyAccountsSnapshot?;
      if (!mounted) return;
      final reportedStatus = (d['ccSwitchStatus'] as Map?)?.cast<String, dynamic>();
      final ccSwitchStatus = reportedStatus ?? <String, dynamic>{
        'available': d['ccSwitchAvailable'] == true,
        'dbFound': d['ccSwitchAvailable'] == true,
        'reason': d['ccSwitchAvailable'] == true ? null : 'database-not-found',
      };
      setState(() {
        _disabledProviders = (d['disabledProviders'] as List? ?? [])
            .map((e) => (e as Map).cast<String, dynamic>())
            .where(_isTerminalProvider)
            .toList();
        _providers = (d['providers'] as List? ?? [])
            .map((e) => (e as Map).cast<String, dynamic>())
            .toList();
        _ccSwitchStatus = ccSwitchStatus;
        _ccSwitchAvailable = ccSwitchStatus['available'] == true;
        _agySnapshot = agySnap;
        _loading = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _error = '$e';
        _loading = false;
      });
    }
  }

  void _snack(String msg) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(msg)));
  }

  List<Map<String, dynamic>> _byType(String t) =>
      _providers.where((p) => p['appType'] == t).toList();

  /// 粘贴另一台 MultiCC 的分享码建线路或导入反重力共享账号（导入后在下方卡片展示）。
  Future<void> _importShareCode() async {
    final done = await showImportShareCodeSheet(context, manage: _manage);
    if (done == null || !mounted) return;
    _snack(done);
    await _refresh();
  }

  Widget _loginToggle(String cli, bool disabled) {
    return TextButton(
      key: ValueKey('provider-local-login-$cli'),
      onPressed: _changingLogins.contains(cli) ? null : () async {
        setState(() => _changingLogins.add(cli));
        try {
          await _manage.setLocalLoginDisabled(cli, !disabled);
          if (!mounted) return;
          await _refresh();
          if (mounted) _snack(t(disabled ? 'airProviderLoginEnabled' : 'airProviderLoginDisabled'));
        } catch (error) {
          if (mounted) _snack(error.toString());
        } finally {
          if (mounted) setState(() => _changingLogins.remove(cli));
        }
      },
      child: Text(t(disabled ? 'airProviderEnableLogin' : 'airProviderDisableLogin')),
    );
  }

  Future<void> _activateAgyAccount(String id) async {
    setState(() => _agyBusyId = id);
    try {
      final snap = await _agySvc.activate(id);
      if (!mounted) return;
      setState(() => _agySnapshot = snap);
      _snack('已设为反重力（agy）全局默认账号');
    } catch (e) {
      _snack('切换失败：$e');
    } finally {
      if (mounted) setState(() => _agyBusyId = null);
    }
  }

  Future<void> _deactivateAgyAccount() async {
    setState(() => _agyBusyId = '__deactivate__');
    try {
      final snap = await _agySvc.deactivate();
      if (!mounted) return;
      setState(() => _agySnapshot = snap);
      _snack('已恢复使用本机默认 agy 登录');
    } catch (e) {
      _snack('操作失败：$e');
    } finally {
      if (mounted) setState(() => _agyBusyId = null);
    }
  }

  /// 本机登录对应的可复用账号：按邮箱（有则）或 `source=share-local` 去重，避免每次分享都复制一份。
  AgyAccount? _findLocalShareAccount(AgyAccountsSnapshot snap) {
    final email = snap.localEmail;
    AgyAccount? fallback;
    for (final account in snap.accounts) {
      if (account.isRemote) continue;
      final isLocalImport = account.source == 'import' ||
          account.source == 'import-local' ||
          account.source == 'share-local';
      if (!isLocalImport) continue;
      if (email != null && email.isNotEmpty && account.email == email) return account;
      if (account.source == 'share-local' && fallback == null) fallback = account;
    }
    return fallback;
  }

  /// 选取可直接分享的本地已登录账号：优先当前激活且已登录的独立账号 → 任意已登录本地账号 → 本机可复用副本。
  AgyAccount? _findShareableLocalAccount(AgyAccountsSnapshot snap) {
    AgyAccount? anyLoggedIn;
    for (final account in snap.accounts) {
      if (account.isRemote || !account.loggedIn) continue;
      if (account.active) return account;
      anyLoggedIn ??= account;
    }
    return anyLoggedIn ?? _findLocalShareAccount(snap);
  }

  Future<AgyAccount?> _ensureLocalShareAccount({bool announce = false}) async {
    final snap = _agySnapshot;
    if (snap == null || !snap.localLoggedIn) {
      _snack('还没有已登录的本地 agy 账号，请先点「登录 / 添加账号」');
      return null;
    }
    final existing = _findLocalShareAccount(snap);
    if (existing != null) {
      if (announce) _snack('已复用本机登录对应的账号：${existing.displayName}');
      return existing;
    }
    setState(() => _agyBusyId = '__import__');
    try {
      final updated = await _agySvc.importLocal(source: 'share-local');
      if (!mounted) return null;
      setState(() => _agySnapshot = updated);
      if (snap.localCredential == 'keychain') {
        _snack('已复用本机 agy 登录，可直接用于本机运行与跨设备分享；如需登录第二个独立账号，请点「登录 / 添加账号」新建');
      }
      final id = updated.createdId;
      if (id != null) {
        final hit = updated.findById(id);
        if (hit != null) return hit;
      }
      return _findLocalShareAccount(updated);
    } catch (e) {
      _snack('导入失败：$e');
      return null;
    } finally {
      if (mounted) setState(() => _agyBusyId = null);
    }
  }

  Future<void> _useLocalAgyLogin() async {
    final account = await _ensureLocalShareAccount(announce: true);
    if (account != null) _snack('已使用本机 agy 登录：${account.displayName}');
  }

  Future<void> _loginOwnAgyAccount() async {
    final snap = _agySnapshot;
    if (snap != null && snap.localLoggedIn) {
      final choice = await showDialog<String>(
        context: context,
        builder: (dialogContext) => AlertDialog(
          title: const Text('本机已登录 agy'),
          content: const Text('可以直接复用本机登录，或新建一个独立账号并网页授权登录。'),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(dialogContext, 'cancel'),
              child: const Text('取消', style: TextStyle(color: AppColors.muted)),
            ),
            TextButton(
              onPressed: () => Navigator.pop(dialogContext, 'local'),
              child: const Text('使用本机已登录的 agy'),
            ),
            FilledButton(
              onPressed: () => Navigator.pop(dialogContext, 'new'),
              child: const Text('登录新账号'),
            ),
          ],
        ),
      );
      if (choice == 'local') {
        await _useLocalAgyLogin();
        return;
      }
      if (choice != 'new') return;
    }
    await _createAndLoginAgyAccount();
  }

  Future<void> _createAndLoginAgyAccount() async {
    setState(() => _agyBusyId = '__login__');
    try {
      final created = await _agySvc.createAccount(label: '反重力账号');
      final accountId = created.createdId;
      if (accountId == null) throw '账号创建失败';
      if (!mounted) return;
      setState(() => _agySnapshot = created);
      final login = await _agySvc.startRemoteLogin(accountId);
      final url = login['oauthUrl']?.toString() ?? '';
      if (url.isEmpty) throw '没有拿到 Google 授权链接，请重试';
      if (!mounted) return;
      setState(() => _agyBusyId = null);
      final done = await showDialog<bool>(
        context: context,
        barrierDismissible: false,
        builder: (_) => AgySigninDialog(
          accounts: _agySvc,
          accountId: accountId,
          oauthUrl: url,
          name: created.findById(accountId)?.displayName ?? '反重力账号',
        ),
      );
      if (done == true && mounted) {
        _snack('反重力账号已登录');
        await _refresh();
      }
    } catch (e) {
      _snack('登录失败：$e');
    } finally {
      if (mounted) setState(() => _agyBusyId = null);
    }
  }

  Future<void> _importAgyCode([String? kind]) async {
    final done = await showImportShareCodeSheet(context, manage: _manage, expected: kind);
    if (done == null || !mounted) return;
    _snack(done);
    await _refresh();
  }

  Future<void> _shareOwnAgyAccount(String kind) async {
    final snap = _agySnapshot;
    AgyAccount? account = snap == null ? null : _findShareableLocalAccount(snap);
    account ??= await _ensureLocalShareAccount(announce: false);
    if (account == null || !mounted) return;
    if (kind == 'choose') {
      await _chooseAgyShare(account);
    } else {
      await _openAgyShareDialog(account, kind);
    }
  }

  /// 账号行只有一个「分享」按钮：先选分享方式，Remote MCP 为默认项。
  Future<void> _chooseAgyShare(AgyAccount account) async {
    final kind = await showAgyShareMethodDialog(context, account: account);
    if (kind == null || !mounted) return;
    await _openAgyShareDialog(account, kind);
  }

  Future<void> _openAgyShareDialog(AgyAccount account, String kind) async {
    if (kind == 'ssh') {
      await showAgySshShareDialog(
        context,
        manage: _manage,
        agySvc: _agySvc,
        account: account,
      );
      return;
    }
    final result = await showAgyRelayShareDialog(
      context,
      manage: _manage,
      agySvc: _agySvc,
      account: account,
    );
    if (result == 'switch_ssh' && mounted) {
      await showAgySshShareDialog(
        context,
        manage: _manage,
        agySvc: _agySvc,
        account: account,
      );
    }
  }

  Future<void> _copyAgyRelayImportCode(AgyAccount account) async {
    setState(() => _agyBusyId = account.id);
    try {
      final res = await _agySvc.getRelayImportCode(account.id);
      final code = res['code']?.toString() ?? '';
      if (code.isEmpty) throw Exception('服务端未返回分享码');
      if (!mounted) return;
      await showShareCodeResultDialog(
        context,
        title: '复制反重力分享码',
        hint: '这是导入该反重力借道账号时使用的分享码。发给其他设备导入后会共用同一份借道凭据；出借方撤销后全部失效。',
        code: code,
      );
    } catch (e) {
      _snack('无法复制分享码：$e');
    } finally {
      if (mounted) setState(() => _agyBusyId = null);
    }
  }

  Future<void> _shareProvider(Map<String, dynamic> p) async {
    await showProviderRelayShareDialog(context, manage: _manage, provider: p);
  }

  Future<void> _copyProviderRelayImportCode(Map<String, dynamic> p) async {
    final appType = p['appType']?.toString() ?? '';
    final id = p['id']?.toString() ?? '';
    if (appType.isEmpty || id.isEmpty) return;
    try {
      final res = await _manage.fetchProviderRelayImportCode(appType, id);
      final code = res['code']?.toString() ?? '';
      if (code.isEmpty) throw Exception('服务端未返回分享码');
      if (!mounted) return;
      await showShareCodeResultDialog(
        context,
        title: '复制原始导入信息',
        hint: '这是导入这条线路时用的分享码。把它发给别人，对方导入后会和你共用同一份凭据与额度。',
        code: code,
      );
    } catch (e) {
      _snack('无法复制原始导入信息：$e');
    }
  }

  Future<void> _openRelayShares() async {
    await showRelaySharesDialog(context, manage: _manage);
  }

  Future<void> _testAgyAccount(AgyAccount account) async {
    setState(() => _agyBusyId = account.id);
    try {
      final res = await _agySvc.testAccount(account.id);
      final ok = res['ok'] == true;
      final detail = (res['message'] ?? res['email'] ?? res['error'] ?? '').toString();
      _snack(ok
          ? '✓ 账号可用${detail.isNotEmpty ? '：$detail' : ''}'
          : '账号检测未通过${detail.isNotEmpty ? '：$detail' : ''}');
    } catch (e) {
      _snack('检测失败：$e');
    } finally {
      if (mounted) setState(() => _agyBusyId = null);
    }
  }

  Future<void> _deleteAgyAccount(AgyAccount account) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: const Text('移除反重力账号'),
        content: Text('确定移除「${account.displayName}」？'),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialogContext, false),
            child: const Text('取消', style: TextStyle(color: AppColors.muted)),
          ),
          TextButton(
            onPressed: () => Navigator.pop(dialogContext, true),
            child: const Text('移除', style: TextStyle(color: AppColors.danger)),
          ),
        ],
      ),
    );
    if (ok != true || !mounted) return;
    setState(() => _agyBusyId = account.id);
    try {
      final snap = await _agySvc.deleteAccount(account.id);
      if (!mounted) return;
      setState(() => _agySnapshot = snap);
      _snack('已移除「${account.displayName}」');
    } catch (e) {
      _snack('移除失败：$e');
    } finally {
      if (mounted) setState(() => _agyBusyId = null);
    }
  }

  Future<void> _import() async {
    setState(() => _importing = true);
    try {
      final r = await _manage.importProviders();
      _snack('从 cc-switch 同步：新增 ${r['imported']}、刷新 ${r['updated']}（共 ${r['total']}）');
      await _refresh();
    } catch (e) {
      _snack('导入失败：$e');
    } finally {
      if (mounted) setState(() => _importing = false);
    }
  }

  Future<void> _delete(Map<String, dynamic> p) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: const Text('删除 Provider'),
        content: Text('确定删除「${p['name']}」？（只从 multicc 移除，不影响 cc-switch）'),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(dialogContext, false),
              child: const Text('取消', style: TextStyle(color: AppColors.muted))),
          TextButton(
              onPressed: () => Navigator.pop(dialogContext, true),
              child: const Text('删除', style: TextStyle(color: AppColors.danger))),
        ],
      ),
    );
    if (ok != true) return;
    await _deleteProvider(p, force: false);
  }

  Future<void> _deleteProvider(Map<String, dynamic> p, {required bool force}) async {
    try {
      final r = await _manage.deleteProvider(p['appType'] as String, p['id'] as String, force: force);
      final detached = r['detached'] is List ? r['detached'] as List : const [];
      final deferred = detached.where((e) => e is Map && e['deferred'] == true).length;
      if (r['forced'] == true) {
        _snack('已强制删除「${p['name']}」，解除了 ${detached.length} 处引用'
            '${deferred > 0 ? '；$deferred 个运行中的会话下一轮才换线路' : ''}');
      }
      await _refresh();
    } on ProviderInUseException catch (e) {
      if (e.detachFailed) await _refresh();
      if (!mounted) return;
      final forceIt = await _showReferences(p, e);
      if (forceIt == true) await _deleteProvider(p, force: true);
    } catch (e) {
      _snack('删除失败：$e');
    }
  }

  /// 批量迁移会话（Web `air-provider.js` 的 openReassign）。
  ///
  /// 弹层自己拿 dry-run 结果画「有多少会话在用这条线路 / 哪些线路可迁移 / 每个会话
  /// 切换后的模型」，确认后才真发一次非 dry-run 的调用。服务端每个会话走的都是
  /// AI 配置弹窗那条 PATCH，所以模型替换、Auto 会话不改动、忙会话下一轮生效这些
  /// 口径和单会话切换完全一致。
  Future<void> _openReassign(Map<String, dynamic> p) async {
    final result = await showDialog<String>(
      context: context,
      builder: (_) => ProviderReassignDialog(
        manage: _manage,
        provider: p,
        providers: _providers,
      ),
    );
    if (result != null && result.isNotEmpty) _snack(result);
    await _refresh();
  }

  static const _refKinds = <String, String>{
    'main': 'Main',
    'auto_candidate': 'AutoCandidate',
    'subagent': 'Subagent',
    'default': 'Default',
    'subagent_default': 'SubagentDefault',
    'aux': 'Aux',
    'cli_state': 'CliState',
    'virtual_member': 'VirtualMember',
    'session': 'Session',
  };

  String _refTitle(Map<String, dynamic> r) {
    final kind = r['kind']?.toString() ?? '';
    if (kind == 'default' || kind == 'subagent_default') return (r['cli'] ?? kind).toString();
    if (kind == 'aux') return (r['protocol'] ?? 'aux').toString();
    if (kind == 'virtual_member') return (r['providerName'] ?? r['providerId'] ?? kind).toString();
    final name = (r['sessionName'] ?? '').toString();
    final title = name.isNotEmpty ? name : (r['sessionId'] ?? kind).toString();
    return kind == 'cli_state' && r['cli'] is String
        ? '$title · ${cliDisplayName(r['cli'] as String)}'
        : title;
  }

  Future<bool?> _showReferences(Map<String, dynamic> p, ProviderInUseException e) {
    final groups = <Widget>[];
    for (final kind in e.references.map((r) => r['kind']).toSet()) {
      final items = e.references.where((r) => r['kind'] == kind).toList();
      final suffix = _refKinds[kind] ?? 'Other';
      final label = t('airProviderRefKind$suffix');
      groups.add(Container(
        margin: const EdgeInsets.only(top: 10),
        padding: const EdgeInsets.all(10),
        decoration: BoxDecoration(
          border: Border.all(color: AppColors.line),
          borderRadius: BorderRadius.circular(10),
        ),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Text('$label · ${items.length}',
              style: const TextStyle(fontWeight: FontWeight.w600, fontSize: 13)),
          if (suffix != 'Other' && suffix != 'Session')
            Padding(
              padding: const EdgeInsets.only(top: 2),
              child: Text(t('airProviderRefEffect$suffix'), style: const TextStyle(color: AppColors.muted, fontSize: 11)),
            ),
          const SizedBox(height: 6),
          for (final r in items)
            Padding(
              padding: const EdgeInsets.only(top: 3),
              child: Text(
                r['error'] != null ? '${_refTitle(r)} — ${r['error']}' : _refTitle(r),
                style: const TextStyle(fontSize: 12),
                overflow: TextOverflow.ellipsis,
              ),
            ),
        ]),
      ));
    }
    final canForce = e.forceable && !e.detachFailed;
    return showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: Text('「${p['name']}」仍在使用中（${e.references.length} 处引用）'),
        content: SingleChildScrollView(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
            Text(t(e.detachFailed ? 'airProviderInUseDetachFailed'
                : canForce ? 'airProviderInUseBody' : 'airProviderInUseManual')),
            ...groups,
            if (canForce && e.references.any((r) => r['sessionId'] != null))
              Padding(
                padding: const EdgeInsets.only(top: 10),
                child: Text(t('airProviderInUseRunningWarn'),
                    style: const TextStyle(color: AppColors.danger, fontSize: 12)),
              ),
          ]),
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(dialogContext, false),
              child: const Text('取消', style: TextStyle(color: AppColors.muted))),
          if (canForce)
            TextButton(
                onPressed: () => Navigator.pop(dialogContext, true),
                child: const Text('强制删除', style: TextStyle(color: AppColors.danger))),
        ],
      ),
    );
  }

  Future<void> _openEditor({Map<String, dynamic>? provider, String? initialAppType}) async {
    final saved = await showModalBottomSheet<bool>(
      context: context,
      isScrollControlled: true,
      backgroundColor: AppColors.panel,
      shape: const RoundedRectangleBorder(
          borderRadius: BorderRadius.vertical(top: Radius.circular(18))),
      builder: (_) => _ProviderEditor(manage: _manage, provider: provider, initialAppType: initialAppType),
    );
    if (saved == true) await _refresh();
  }

  Future<void> _openAddProvider() async {
    final choice = await showModalBottomSheet<String>(
      context: context,
      backgroundColor: AppColors.panel,
      shape: const RoundedRectangleBorder(
          borderRadius: BorderRadius.vertical(top: Radius.circular(18))),
      builder: (sheetContext) => SafeArea(
        child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 14, 16, 20),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              const Text('新增 Provider',
                  style: TextStyle(color: AppColors.textBright, fontSize: 17, fontWeight: FontWeight.w700)),
              const SizedBox(height: 6),
              const Text('先选择连接方式', style: TextStyle(color: AppColors.faint, fontSize: 12)),
              const SizedBox(height: 16),
              _addChoiceGroup(
                title: '使用 API Key',
                description: '适合第三方平台、兼容接口或厂商 API。',
                icon: Icons.key_rounded,
                actions: const [('api-claude', 'Claude'), ('api-codex', 'Codex')],
                onChoose: (value) => Navigator.pop(sheetContext, value),
              ),
              const SizedBox(height: 10),
              _addChoiceGroup(
                title: '添加登录账号',
                description: '添加一个独立的 Claude 或 Codex 登录账号。',
                icon: Icons.person_add_alt_1_rounded,
                actions: const [('account-claude', 'Claude'), ('account-codex', 'Codex')],
                onChoose: (value) => Navigator.pop(sheetContext, value),
              ),
            ],
          ),
        ),
      ),
    );
    if (!mounted || choice == null) return;
    if (choice.startsWith('api-')) {
      await _openEditor(initialAppType: choice.substring(4));
    } else if (choice.startsWith('account-')) {
      await _addProviderAccount(choice.substring(8));
    }
  }

  Widget _addChoiceGroup({
    required String title,
    required String description,
    required IconData icon,
    required List<(String, String)> actions,
    required ValueChanged<String> onChoose,
  }) {
    return Container(
      padding: const EdgeInsets.all(13),
      decoration: BoxDecoration(
        color: AppColors.panel2,
        border: Border.all(color: AppColors.line),
        borderRadius: BorderRadius.circular(13),
      ),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Icon(icon, size: 19, color: AppColors.accent),
          const SizedBox(width: 8),
          Text(title,
              style: const TextStyle(color: AppColors.textBright, fontSize: 14, fontWeight: FontWeight.w700)),
        ]),
        const SizedBox(height: 5),
        Text(description, style: const TextStyle(color: AppColors.faint, fontSize: 11.5)),
        const SizedBox(height: 10),
        Row(children: [
          for (var i = 0; i < actions.length; i++) ...[
            if (i > 0) const SizedBox(width: 8),
            Expanded(child: OutlinedButton(
              onPressed: () => onChoose(actions[i].$1),
              child: Text(actions[i].$2),
            )),
          ],
        ]),
      ]),
    );
  }

  Future<void> _addProviderAccount(String vendor) async {
    final controller = TextEditingController();
    final label = await showDialog<String>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: Text('添加 ${vendor == 'claude' ? 'Claude' : 'Codex'} 账号'),
        content: TextField(
          controller: controller,
          autofocus: true,
          maxLength: 64,
          decoration: const InputDecoration(labelText: '备注名称（可选）', hintText: '例如 工作 / 个人'),
        ),
        actions: [
          TextButton(onPressed: () => Navigator.pop(dialogContext), child: const Text('取消')),
          FilledButton(
              onPressed: () => Navigator.pop(dialogContext, controller.text.trim()),
              child: const Text('创建并登录')),
        ],
      ),
    );
    controller.dispose();
    if (label == null || !mounted) return;
    try {
      final result = await _manage.createProviderAccount(vendor, label: label);
      // Both vendors answer with a sign-in link now (multicc's own PKCE flow);
      // a terminal session id only survives for the built-in "same CLI" route.
      final url = result['oauthUrl']?.toString() ?? '';
      final id = result['accountId']?.toString() ?? '';
      if (url.isNotEmpty && id.isNotEmpty && mounted) {
        await showDialog<bool>(
          context: context,
          barrierDismissible: false,
          builder: (_) => ClaudeSigninDialog(
              manage: _manage,
              accountId: id,
              oauthUrl: url,
              vendor: vendor,
              name: label.isEmpty ? (vendor == 'codex' ? 'Codex' : 'Claude') : label),
        );
      } else {
        final sessionId = result['loginSessionId']?.toString() ?? '';
        if (sessionId.isNotEmpty) {
          final uri = Uri.parse(widget.settings.buildHttpUrl('/index.html')).replace(queryParameters: {
            'id': sessionId,
            if (widget.settings.isMachineScoped) 'machine': widget.settings.machineId!,
            if (widget.settings.isMachineScoped) 'machineName': widget.settings.machineName!,
            if (widget.settings.machineOrigin.isNotEmpty) 'machineOrigin': widget.settings.machineOrigin,
        if (widget.settings.token.isNotEmpty) 'token': widget.settings.token,
          });
          await launchUrl(uri, mode: LaunchMode.externalApplication);
          _snack('账号已创建，请在打开的页面完成登录');
        } else {
          _snack('登录流程启动失败：${result['loginError'] ?? result['error'] ?? ''}');
        }
      }
      await _refresh();
    } catch (e) {
      _snack('添加账号失败：$e');
    }
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      backgroundColor: AppColors.bg,
      appBar: AppBar(
        leading: const NamedBackButton(),
        leadingWidth: 110,
        title: const Text('Provider'),
        actions: [
          IconButton(
            icon: const Icon(Icons.refresh_rounded, color: AppColors.muted),
            onPressed: _loading ? null : _refresh,
          ),
        ],
      ),
      floatingActionButton: FloatingActionButton.extended(
        onPressed: _openAddProvider,
        backgroundColor: AppColors.accentDark,
        foregroundColor: const Color(0xFFffffff),
        icon: const Icon(Icons.add_rounded),
        label: const Text('新建'),
      ),
      body: _loading
          ? const Center(child: CircularProgressIndicator(color: AppColors.accent))
          : _error != null
              ? _ErrorView(message: _error!, onRetry: _refresh)
              : RefreshIndicator(
                  color: AppColors.accent,
                  backgroundColor: AppColors.panel,
                  onRefresh: _refresh,
                  child: ListView(
                    padding: const EdgeInsets.fromLTRB(12, 12, 12, 96),
                    children: [
                      // 「更多连接方式」是共享/登录类入口，放在页面最前面，
                      // 不再让用户滚过整张线路列表才找到它。
                      _advancedCard(),
                      const SizedBox(height: 16),
                      _importCard(),
                      const SizedBox(height: 16),
                      _defaultsCard(),
                      if (_agySnapshot != null) ...[
                        const SizedBox(height: 16),
                        _agyAccountsCard(_agySnapshot!),
                      ],
                      const SizedBox(height: 16),
                      for (final p in _disabledProviders)
                        ListTile(
                          title: Text("${p['name']} · ${t('airProviderDisabled')}"),
                          trailing: _loginToggle(p['appType'] as String, true),
                        ),
                      if (_providers.isEmpty && _disabledProviders.isEmpty)
                        const Padding(
                          padding: EdgeInsets.symmetric(vertical: 24),
                          child: Text('还没有 AI 线路。可以导入以前的线路，或点右下角「新建」。',
                              textAlign: TextAlign.center,
                              style: TextStyle(color: AppColors.faint, fontSize: 13)),
                        )
                      else ...[
                        _providerGroup('🤖 Claude', _byType('claude')),
                        const SizedBox(height: 16),
                        _providerGroup('⚡ Codex', _byType('codex')),
                      ],
                    ],
                  ),
                ),
    );
  }

  Widget _providerGroup(String label, List<Map<String, dynamic>> providers) {
    if (providers.isEmpty) {
      return Padding(
        padding: const EdgeInsets.only(left: 4, bottom: 4),
        child: Text('$label（无）',
            style: const TextStyle(color: AppColors.faint, fontSize: 12, fontWeight: FontWeight.w600)),
      );
    }
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Padding(
          padding: const EdgeInsets.only(left: 4, bottom: 8),
          child: Text('$label（${providers.length}）',
              style: const TextStyle(color: AppColors.faint, fontSize: 12, fontWeight: FontWeight.w600)),
        ),
        ...providers.map((p) => Padding(
              padding: const EdgeInsets.only(bottom: 10),
              child: _ProviderCard(
                p: p,
                loginToggle: _isTerminalProvider(p)
                    ? _loginToggle(p['appType'] as String, false)
                    : null,
                manage: _manage,
                onEdit: () => _openEditor(provider: p),
                onDelete: () => _delete(p),
                onReassign: () => _openReassign(p),
                onShare: () => _shareProvider(p),
                onCopyImportCode: () => _copyProviderRelayImportCode(p),
                onRefresh: _refresh,
              ),
            )),
      ],
    );
  }

  /// 账号已并入「新建 Provider」；这里只有跨设备和原生 CLI 两个低频入口。
  Widget _advancedCard() {
    return Container(
      decoration: BoxDecoration(
        color: AppColors.panel,
        border: Border.all(color: AppColors.line),
        borderRadius: BorderRadius.circular(14),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          InkWell(
            key: const ValueKey('provider-advanced-header'),
            borderRadius: BorderRadius.circular(14),
            onTap: () => setState(() => _advancedOpen = !_advancedOpen),
            child: Padding(
              padding: const EdgeInsets.fromLTRB(14, 13, 14, 13),
              child: Row(
                children: [
                  const Icon(
                    Icons.more_horiz_rounded,
                    size: 18,
                    color: AppColors.muted,
                  ),
                  const SizedBox(width: 9),
                  const Expanded(
                    child: Text(
                      '更多连接方式',
                      style: TextStyle(
                        color: AppColors.textBright,
                        fontSize: 14,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                  Icon(
                    _advancedOpen
                        ? Icons.expand_less_rounded
                        : Icons.expand_more_rounded,
                    size: 20,
                    color: AppColors.faint,
                  ),
                ],
              ),
            ),
          ),
          if (_advancedOpen)
            Padding(
              padding: const EdgeInsets.fromLTRB(14, 0, 14, 14),
              child: Column(
                key: const ValueKey('provider-advanced-open'),
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  const Text('你想做什么？',
                      style: TextStyle(color: AppColors.text, fontSize: 13, fontWeight: FontWeight.w600)),
                  const SizedBox(height: 9),
                  _connectionChoice(
                    section: 'device',
                    icon: Icons.devices_other_rounded,
                    title: '连接或共享另一台设备',
                    description: '使用其他设备的 AI 线路，或把本机线路分享出去。',
                  ),
                  const SizedBox(height: 8),
                  _connectionChoice(
                    section: 'native',
                    icon: Icons.terminal_rounded,
                    title: '单独登录 ZCode / Kimi',
                    description: '仅在会话直接使用 ZCode 或 Kimi Code 时需要。',
                  ),
                ],
              ),
            ),
        ],
      ),
    );
  }

  Widget _connectionChoice({
    required String section,
    required IconData icon,
    required String title,
    required String description,
  }) {
    return Material(
      color: AppColors.bgSoft,
      borderRadius: BorderRadius.circular(12),
      child: InkWell(
        key: ValueKey('provider-connection-$section'),
        borderRadius: BorderRadius.circular(12),
        onTap: () => _openConnection(section),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 11),
          child: Row(
            children: [
              Icon(icon, size: 20, color: AppColors.accent),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(title,
                        style: const TextStyle(color: AppColors.textBright, fontSize: 13, fontWeight: FontWeight.w600)),
                    const SizedBox(height: 3),
                    Text(description, style: const TextStyle(color: AppColors.faint, fontSize: 11.5, height: 1.35)),
                  ],
                ),
              ),
              const Icon(Icons.open_in_new_rounded, size: 16, color: AppColors.faint),
            ],
          ),
        ),
      ),
    );
  }

  void _openConnection(String section) {
    unawaited(openProviderConnection(widget.settings, section));
  }

  Widget _importCard() {
    return Container(
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: AppColors.panel,
        border: Border.all(color: AppColors.line),
        borderRadius: BorderRadius.circular(14),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          const Text('导入已有线路',
              style: TextStyle(color: AppColors.textBright, fontSize: 14, fontWeight: FontWeight.w700)),
          const SizedBox(height: 6),
          Text(
            _ccSwitchDescription,
            style: const TextStyle(color: AppColors.faint, fontSize: 12, height: 1.5),
          ),
          const SizedBox(height: 12),
          SizedBox(
            height: 42,
            child: OutlinedButton.icon(
              onPressed: (_importing || !_ccSwitchAvailable) ? null : _import,
              icon: _importing
                  ? const SizedBox(width: 16, height: 16, child: CircularProgressIndicator(strokeWidth: 2, color: AppColors.accent))
                  : const Icon(Icons.download_rounded, size: 18, color: AppColors.accent),
              label: Text(_importing ? '导入中…' : '从 CC-Switch 导入', style: const TextStyle(color: AppColors.accent)),
              style: OutlinedButton.styleFrom(side: const BorderSide(color: AppColors.lineStrong)),
            ),
          ),
          const SizedBox(height: 8),
          Row(
            children: [
              Expanded(
                child: SizedBox(
                  height: 42,
                  child: OutlinedButton.icon(
                    key: const ValueKey('provider-import-share-code'),
                    onPressed: _importing ? null : _importShareCode,
                    icon: const Icon(Icons.qr_code_2_rounded, size: 18, color: AppColors.accent),
                    label: const Text('从分享码导入', style: TextStyle(color: AppColors.accent)),
                    style: OutlinedButton.styleFrom(side: const BorderSide(color: AppColors.lineStrong)),
                  ),
                ),
              ),
              const SizedBox(width: 8),
              SizedBox(
                height: 42,
                child: OutlinedButton.icon(
                  key: const ValueKey('provider-relay-shares-btn'),
                  onPressed: _importing ? null : _openRelayShares,
                  icon: const Icon(Icons.share_outlined, size: 17, color: AppColors.muted),
                  label: const Text('共享记录', style: TextStyle(color: AppColors.text)),
                  style: OutlinedButton.styleFrom(side: const BorderSide(color: AppColors.line)),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }

  String get _ccSwitchDescription {
    if (_ccSwitchAvailable) {
      return '如果你以前用 CC-Switch 配过 AI 线路，可以一键复制到 MultiCC；没有用过可忽略。';
    }
    final reason = _ccSwitchStatus['reason']?.toString();
    final dbFound = _ccSwitchStatus['dbFound'] == true;
    if (!dbFound || reason == 'database-not-found') {
      return '未检测到 cc-switch 数据库（~/.cc-switch/cc-switch.db），无法导入。仍可手动新建。';
    }
    if (reason == 'native-runtime-unavailable') {
      return '已找到 cc-switch 数据库，但 SQLite native runtime 不可用。请在 MultiCC 目录执行 npm rebuild better-sqlite3 --foreground-scripts，然后重试。仍可手动新建。';
    }
    return _ccSwitchStatus['message']?.toString() ?? 'cc-switch 当前不可导入，请检查服务端状态。仍可手动新建。';
  }

  Widget _defaultsCard() {
    return Container(
      key: const ValueKey('provider-defaults-card'),
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: AppColors.panel,
        border: Border.all(color: AppColors.line),
        borderRadius: BorderRadius.circular(14),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Expanded(
                child: Text(
                  t('airProviderDefaultsTitle'),
                  style: const TextStyle(
                    color: AppColors.textBright,
                    fontSize: 14,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              Container(
                key: const ValueKey('provider-defaults-smart-badge'),
                padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
                decoration: BoxDecoration(
                  color: AppColors.accent.withValues(alpha: 0.14),
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: AppColors.accent.withValues(alpha: 0.35)),
                ),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    const Icon(Icons.bolt_rounded, size: 14, color: AppColors.accent),
                    const SizedBox(width: 4),
                    Text(
                      t('airProviderDefaultsSmartBadge'),
                      style: const TextStyle(
                        color: AppColors.accent,
                        fontSize: 12,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ),
          const SizedBox(height: 8),
          Text(
            t('airProviderDefaultsSmartHint'),
            style: const TextStyle(color: AppColors.faint, fontSize: 12, height: 1.45),
          ),
        ],
      ),
    );
  }

  Widget _agyAction(String label, String key, VoidCallback? onPressed, {bool primary = false}) {
    final style = primary
        ? FilledButton.styleFrom(visualDensity: VisualDensity.compact)
        : OutlinedButton.styleFrom(
            visualDensity: VisualDensity.compact,
            side: const BorderSide(color: AppColors.line),
          );
    final child = Text(label, style: TextStyle(fontSize: 12, color: primary ? null : AppColors.text));
    return primary
        ? FilledButton(key: ValueKey(key), onPressed: onPressed, style: style, child: child)
        : OutlinedButton(key: ValueKey(key), onPressed: onPressed, style: style, child: child);
  }

  Widget _agyAccountsCard(AgyAccountsSnapshot snap) {
    final activeId = snap.activeId;
    final busy = _agyBusyId != null;
    return Container(
      key: const ValueKey('provider-agy-accounts-card'),
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: AppColors.panel,
        border: Border.all(color: AppColors.line),
        borderRadius: BorderRadius.circular(14),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              const Expanded(
                child: Text(
                  '🪐 Antigravity (agy) 账号',
                  style: TextStyle(
                    color: AppColors.textBright,
                    fontSize: 14,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              if (!snap.localDisabled && activeId != null && activeId.isNotEmpty)
                TextButton(
                  key: const ValueKey('provider-agy-deactivate'),
                  onPressed: busy ? null : _deactivateAgyAccount,
                  style: TextButton.styleFrom(
                    foregroundColor: AppColors.muted,
                    visualDensity: VisualDensity.compact,
                  ),
                  child: const Text('恢复本机默认', style: TextStyle(fontSize: 12)),
                ),
            ],
          ),
          const SizedBox(height: 4),
          Text(
            snap.requiresAccount
                ? '本机登录已禁用，请选择独立或远程共享账号。'
                : '当前默认：${snap.defaultOptionLabel}。每个任务也可在「运行配置」中单独指定账号。',
            style: const TextStyle(color: AppColors.faint, fontSize: 12, height: 1.45),
          ),
          const SizedBox(height: 10),
          Row(
            children: [
              Expanded(child: Text(snap.localDisabled ? '${t('airOfficialAcctAgyLocal')} · ${t('airProviderDisabled')}' : t('airOfficialAcctAgyLocal'))),
              _loginToggle('agy', snap.localDisabled),
            ],
          ),
          Wrap(
            spacing: 8,
            runSpacing: 6,
            children: [
              _agyAction('登录 / 添加账号', 'provider-agy-login-host', busy ? null : _loginOwnAgyAccount, primary: true),
              _agyAction('分享给其他设备', 'provider-agy-share-out', busy ? null : () => _shareOwnAgyAccount('choose')),
              _agyAction('导入分享码', 'provider-agy-import-code', busy ? null : () => _importAgyCode()),
            ],
          ),
          const SizedBox(height: 10),
          if (snap.accounts.isEmpty)
            const Padding(
              padding: EdgeInsets.symmetric(vertical: 8),
              child: Text(
                '暂无独立或远程共享账号。可将本机登录导入，或点击上方「导入分享码」添加其他电脑分享的 agy 账号。',
                style: TextStyle(color: AppColors.muted, fontSize: 12, height: 1.45),
              ),
            )
          else
            for (final account in snap.accounts) ...[
              Container(
                key: ValueKey('provider-agy-account-${account.id}'),
                margin: const EdgeInsets.only(bottom: 8),
                padding: const EdgeInsets.all(11),
                decoration: BoxDecoration(
                  color: AppColors.panel2,
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(
                    color: account.id == activeId ? AppColors.accent : AppColors.line,
                  ),
                ),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Row(
                      children: [
                        Expanded(
                          child: Text(
                            account.displayName,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(
                              color: AppColors.textBright,
                              fontSize: 13.5,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ),
                        if (account.id == activeId)
                          Container(
                            padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                            decoration: BoxDecoration(
                              color: AppColors.accent.withValues(alpha: 0.14),
                              borderRadius: BorderRadius.circular(6),
                            ),
                            child: const Text(
                              '全局默认',
                              style: TextStyle(
                                color: AppColors.accent,
                                fontSize: 11,
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                          ),
                      ],
                    ),
                    const SizedBox(height: 4),
                    Text(
                      _agyAccountSubtitle(account),
                      style: const TextStyle(color: AppColors.muted, fontSize: 11.5),
                    ),
                    const SizedBox(height: 8),
                    Wrap(
                      spacing: 8,
                      runSpacing: 6,
                      children: [
                        if (account.id != activeId)
                          OutlinedButton(
                            key: ValueKey('provider-agy-activate-${account.id}'),
                            onPressed: busy ? null : () => _activateAgyAccount(account.id),
                            style: OutlinedButton.styleFrom(
                              visualDensity: VisualDensity.compact,
                              side: const BorderSide(color: AppColors.lineStrong),
                            ),
                            child: const Text(
                              '设为全局默认',
                              style: TextStyle(color: AppColors.accent, fontSize: 12),
                            ),
                          ),
                        if (account.isRemote)
                          OutlinedButton(
                            key: ValueKey('provider-agy-test-${account.id}'),
                            onPressed: busy ? null : () => _testAgyAccount(account),
                            style: OutlinedButton.styleFrom(
                              visualDensity: VisualDensity.compact,
                              side: const BorderSide(color: AppColors.line),
                            ),
                            child: const Text(
                              '检测',
                              style: TextStyle(color: AppColors.text, fontSize: 12),
                            ),
                          ),
                        if (account.isRelay)
                          OutlinedButton(
                            key: ValueKey('provider-agy-copy-code-${account.id}'),
                            onPressed: busy ? null : () => _copyAgyRelayImportCode(account),
                            style: OutlinedButton.styleFrom(
                              visualDensity: VisualDensity.compact,
                              side: const BorderSide(color: AppColors.line),
                            ),
                            child: const Text(
                              '复制分享码',
                              style: TextStyle(color: AppColors.text, fontSize: 12),
                            ),
                          ),
                        if (!account.isRemote && account.loggedIn)
                          OutlinedButton(
                            key: ValueKey('provider-agy-share-${account.id}'),
                            onPressed: busy ? null : () => _chooseAgyShare(account),
                            style: OutlinedButton.styleFrom(
                              visualDensity: VisualDensity.compact,
                              side: const BorderSide(color: AppColors.line),
                            ),
                            child: const Text('分享', style: TextStyle(color: AppColors.text, fontSize: 12)),
                          ),
                        TextButton(
                          key: ValueKey('provider-agy-delete-${account.id}'),
                          onPressed: busy ? null : () => _deleteAgyAccount(account),
                          style: TextButton.styleFrom(
                            visualDensity: VisualDensity.compact,
                            foregroundColor: AppColors.danger,
                          ),
                          child: const Text('移除', style: TextStyle(fontSize: 12)),
                        ),
                      ],
                    ),
                  ],
                ),
              ),
            ],
        ],
      ),
    );
  }
}

String _agyAccountSubtitle(AgyAccount account) {
  final kindText = account.isRemote
      ? (account.transport == 'ssh' ? '远程 SSH 借用' : '远程借道共享')
      : '本机隔离账号';
  final statusText = account.loggedIn
      ? (account.email ??
          (account.isRelay
              ? (Uri.tryParse(account.relayBaseUrl ?? '')?.host.isNotEmpty == true
                  ? Uri.parse(account.relayBaseUrl!).host
                  : '已登录')
              : '已登录'))
      : '未登录';
  return '$kindText · $statusText';
}

bool _isTerminalProvider(Map<String, dynamic> p) =>
    p['id'] == '${p['appType']}-official' && p['officialAccountId'] == null;

bool _isRelayImportProvider(Map<String, dynamic> p) =>
    p['isOfficial'] != true &&
    p['hasToken'] == true &&
    isRelayBaseUrl(p['baseUrl'] as String?);

// ── Provider card ────────────────────────────────────────────────────────────

class _ProviderCard extends StatefulWidget {
  final Map<String, dynamic> p;
  final VoidCallback onEdit;
  final VoidCallback onDelete;
  final VoidCallback onReassign;
  final Widget? loginToggle;
  final VoidCallback onShare;
  final VoidCallback onCopyImportCode;
  final VoidCallback onRefresh;
  final ManageService manage;
  const _ProviderCard({
    required this.p,
    required this.onEdit,
    required this.onDelete,
    required this.onReassign,
    this.loginToggle,
    required this.onShare,
    required this.onCopyImportCode,
    required this.onRefresh,
    required this.manage,
  });

  @override
  State<_ProviderCard> createState() => _ProviderCardState();
}

class _ProviderCardState extends State<_ProviderCard> {
  // Speed-test result. null = not tested; {ok, ms, status?, error?} otherwise.
  Map<String, dynamic>? _latency;
  bool _testing = false;
  bool _togglingCliRelay = false;

  Future<void> _toggleCliRelay(bool next) async {
    if (_togglingCliRelay) return;
    setState(() => _togglingCliRelay = true);
    try {
      await widget.manage.updateProvider(
        widget.p['appType'] as String,
        widget.p['id'] as String,
        cliRelay: next,
      );
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            next
                ? t('airProviderCliRelayEnabled')
                : t('airProviderCliRelayDisabled'),
          ),
        ),
      );
      widget.onRefresh();
    } catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('$e')),
      );
    } finally {
      if (mounted) setState(() => _togglingCliRelay = false);
    }
  }

  Future<void> _speedTest() async {
    setState(() => _testing = true);
    try {
      final r = await widget.manage
          .speedtestProvider(widget.p['appType'] as String, widget.p['id'] as String);
      if (!mounted) return;
      setState(() {
        _latency = r;
        _testing = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _latency = {'ok': false, 'ms': 0, 'error': '$e'};
        _testing = false;
      });
    }
  }

  // Latency badge mirroring the web latencyBadge: green <1s, amber <3s, red
  // otherwise; on failure show the HTTP status code (429/404/401…) so a rate
  // limit is distinguishable from a misconfig at a glance; timeout/network
  // errors with no status fall back to ERR. Full message in the tooltip.
  Widget? get _latencyBadge {
    final r = _latency;
    if (r == null || _testing) return null;
    final ok = r['ok'] == true;
    final ms = (r['ms'] as num?)?.toInt() ?? 0;
    final status = r['status'];
    final error = r['error']?.toString() ?? '';
    final Color color;
    String label;
    if (ok) {
      color = ms < 1000 ? const Color(0xFF2ba67a) : ms < 3000 ? const Color(0xFFa85a25) : const Color(0xFFb64e43);
      label = '${ms}ms';
    } else {
      color = const Color(0xFFb64e43);
      label = (status != null && status.toString().isNotEmpty) ? status.toString() : 'ERR';
    }
    final title = [
      if (status != null && status.toString().isNotEmpty) 'HTTP $status',
      if (error.isNotEmpty) error,
    ].join(' · ');
    return Tooltip(
      message: title.isEmpty ? label : title,
      child: Padding(
        padding: const EdgeInsets.only(left: 6),
        child: Text(label,
            style: TextStyle(color: color, fontSize: 11, fontWeight: FontWeight.w600, fontFamily: 'monospace')),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final p = widget.p;
    final official = p['isOfficial'] == true;
    final terminal = _isTerminalProvider(p);
    final account = p['officialAccountId'] != null;
    final baseUrl = p['baseUrl'] as String? ?? '';
    final model = p['model'] as String? ?? '';
    final models = (p['modelOptions'] as List? ?? [])
        .map((e) => e.toString())
        .where((e) => e.trim().isNotEmpty)
        .toList();
    final tokenMask = p['tokenMask'] as String? ?? '';
    final source = p['source'] as String? ?? 'local';
    final relayImport = _isRelayImportProvider(p);
    final cliRelay = p['cliRelay'] == true;
    final quotaGuard = (p['quotaGuard'] as Map?)?.cast<String, dynamic>();
    final quotaGuardBadge = quotaGuard == null
        ? null
        : (quotaGuard['enabled'] != false
            ? t('airProviderQuotaGuardTag', {
                'fiveHour': '${quotaGuard['fiveHourPercent'] ?? 98}',
                'weekly': '${quotaGuard['weeklyPercent'] ?? 98}',
                'monthly': '${quotaGuard['monthlyPercent'] ?? 98}',
              })
            : (official ? t('airProviderQuotaGuardOffTag') : null));
    return Container(
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: AppColors.panel,
        border: Border.all(color: AppColors.line),
        borderRadius: BorderRadius.circular(14),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Expanded(
                child: Text(p['name'] as String? ?? '',
                    style: const TextStyle(color: AppColors.textBright, fontWeight: FontWeight.w700, fontSize: 15),
                    overflow: TextOverflow.ellipsis),
              ),
              if (cliRelay)
                Container(
                  margin: const EdgeInsets.only(right: 6),
                  padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                  decoration: BoxDecoration(
                    color: AppColors.accent.withValues(alpha: 0.14),
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(color: AppColors.accent.withValues(alpha: 0.45)),
                  ),
                  child: Text(
                    t('airProviderCliRelayTag'),
                    style: const TextStyle(
                      color: AppColors.accent,
                      fontSize: 10.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
              if (quotaGuardBadge != null)
                Container(
                  margin: const EdgeInsets.only(right: 6),
                  padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                  decoration: BoxDecoration(
                    color: AppColors.panel2,
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(color: AppColors.line),
                  ),
                  child: Text(
                    quotaGuardBadge,
                    style: const TextStyle(
                      color: AppColors.muted,
                      fontSize: 10.5,
                      fontWeight: FontWeight.w500,
                    ),
                  ),
                ),
              if (_latencyBadge != null) _latencyBadge!,
              Text(source == 'ccswitch' ? '来自 cc-switch' : '本地',
                  style: const TextStyle(color: AppColors.faint, fontSize: 11)),
            ],
          ),
          const SizedBox(height: 8),
          Text(
            terminal
                ? '跟随本机 ${p['appType'] == 'codex' ? 'Codex' : 'Claude'} 终端登录'
                : account
                    ? '独立登录账号'
                    : baseUrl,
            style: const TextStyle(color: AppColors.muted, fontSize: 12.5),
            overflow: TextOverflow.ellipsis,
          ),

          // 这一段只在真有东西可写时才出现。「Codex 兼容代理」退役（0d633f16）时
          // 连同条件一起被删掉，留下了一个孤儿 `],`，整个文件因此解析不过 ——
          // 剩下这三个条件就是它存在的全部理由。
          if (model.isNotEmpty || models.length > 1 || tokenMask.isNotEmpty) ...[
            const SizedBox(height: 4),
            Text(
              [
                if (models.length > 1) '${models.length} models' else if (model.isNotEmpty) model,
                if (tokenMask.isNotEmpty) tokenMask,
              ].join(' · '),
              style: const TextStyle(color: AppColors.faint, fontSize: 11.5, fontFamily: 'monospace'),
              overflow: TextOverflow.ellipsis,
            ),
          ],
          if (account || terminal) ProviderSubscription(
            key: ValueKey('subscription-${p['appType']}-${p['id']}'), provider: p, manage: widget.manage),
          if (relayImport) ...[
            const SizedBox(height: 10),
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
              decoration: BoxDecoration(
                color: AppColors.panel2,
                border: Border.all(color: AppColors.line),
                borderRadius: BorderRadius.circular(10),
              ),
              child: Row(
                children: [
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          t('airProviderCliRelayTitle'),
                          style: const TextStyle(
                            color: AppColors.textBright,
                            fontSize: 12.5,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                        const SizedBox(height: 2),
                        Text(
                          t('airProviderCliRelayHint'),
                          style: const TextStyle(
                            color: AppColors.faint,
                            fontSize: 11,
                            height: 1.35,
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(width: 8),
                  Switch.adaptive(
                    key: ValueKey('provider-cli-relay-${p['id']}'),
                    value: cliRelay,
                    onChanged: _togglingCliRelay ? null : _toggleCliRelay,
                  ),
                ],
              ),
            ),
          ],
          const Divider(height: 18, color: AppColors.line),
          SizedBox(
            width: double.infinity,
            child: Wrap(
              alignment: WrapAlignment.end,
              crossAxisAlignment: WrapCrossAlignment.center,
              spacing: 2,
              runSpacing: 0,
              children: [
              TextButton.icon(
                onPressed: _testing ? null : _speedTest,
                icon: _testing
                    ? const SizedBox(width: 14, height: 14, child: CircularProgressIndicator(strokeWidth: 2, color: AppColors.accent))
                    : const Icon(Icons.speed_rounded, size: 17, color: AppColors.accent),
                label: Text(_testing ? '测速中' : '测速',
                    style: const TextStyle(color: AppColors.accent, fontSize: 13)),
              ),
              // 批量迁移会话：把主线路绑在这条线路上的会话整体换到另一条兼容线路上
              // （Web `air-provider.js` 的「批量迁移会话…」同款动作，同一个服务端接口）。
              TextButton.icon(
                key: ValueKey('provider-reassign-${p['id']}'),
                onPressed: widget.onReassign,
                icon: const Icon(Icons.swap_horiz_rounded, size: 17, color: AppColors.muted),
                label: Text(t('airProviderReassignAction'),
                    style: const TextStyle(color: AppColors.muted, fontSize: 13)),
              ),
              TextButton.icon(
                key: ValueKey('provider-share-${p['id']}'),
                onPressed: widget.onShare,
                icon: const Icon(Icons.share_outlined, size: 17, color: AppColors.accent),
                label: const Text('分享', style: TextStyle(color: AppColors.accent, fontSize: 13)),
              ),
              if (relayImport)
                TextButton.icon(
                  key: ValueKey('provider-copy-import-${p['id']}'),
                  onPressed: widget.onCopyImportCode,
                  icon: const Icon(Icons.copy_rounded, size: 16, color: AppColors.muted),
                  label: const Text('复制分享码', style: TextStyle(color: AppColors.muted, fontSize: 13)),
                ),
              TextButton.icon(
                key: ValueKey('provider-edit-${p['id']}'),
                onPressed: widget.onEdit,
                icon: Icon(
                  official ? Icons.tune_rounded : Icons.edit_outlined,
                  size: 17,
                  color: AppColors.blue,
                ),
                label: Text(
                  official ? '设置' : '编辑',
                  style: const TextStyle(color: AppColors.blue, fontSize: 13),
                ),
              ),
              if (widget.loginToggle != null) widget.loginToggle!,
              if (!terminal)
                IconButton(
                  onPressed: widget.onDelete,
                  icon: const Icon(Icons.delete_outline_rounded, size: 19, color: AppColors.danger),
                  tooltip: '删除',
                ),
            ],
            ),
          ),
        ],
      ),
    );
  }
}

// ── Editor bottom sheet ──────────────────────────────────────────────────────

class _ProviderEditor extends StatefulWidget {
  final ManageService manage;
  final Map<String, dynamic>? provider;
  final String? initialAppType;
  const _ProviderEditor({required this.manage, this.provider, this.initialAppType});

  @override
  State<_ProviderEditor> createState() => _ProviderEditorState();
}

const _aliasTiers = ['opus', 'sonnet', 'haiku', 'fable'];
const _aliasTierLabels = {'opus': 'Opus', 'sonnet': 'Sonnet', 'haiku': 'Haiku', 'fable': 'Fable'};

class _ProviderEditorState extends State<_ProviderEditor> {
  late final TextEditingController _name;
  late final TextEditingController _baseUrl;
  late final TextEditingController _token;
  late final TextEditingController _model;
  late final TextEditingController _models;
  late String _appType;
  // 模型映射（分级覆盖，仅 claude）：tier → 模型 id / 显示名 输入框。
  late final Map<String, TextEditingController> _aliasModel;
  late final Map<String, TextEditingController> _aliasName;
  late final TextEditingController _qgFiveHour;
  late final TextEditingController _qgWeekly;
  late final TextEditingController _qgMonthly;
  bool _quotaGuardEnabled = false;
  bool _obscureKey = true;
  bool _saving = false;
  bool _cliRelay = false;
  String? _err;

  bool get _isOfficial => widget.provider?['isOfficial'] == true;

  // 「远程 CLI」开关只对能落成借道线路的输入开放：类型是 claude/codex 且当前
  // Base URL 已是借道端点。直接看输入而不是已保存的 provider，新建时填完地址
  // 就能勾，编辑时换成借道地址也会即时出现/消失。
  bool get _showCliRelay =>
      !_isOfficial &&
      (_appType == 'claude' || _appType == 'codex') &&
      isRelayBaseUrl(_baseUrl.text.trim());

  bool get _isEdit => widget.provider != null;

  @override
  void initState() {
    super.initState();
    final p = widget.provider;
    _appType = (p?['appType'] as String?) ?? widget.initialAppType ?? 'claude';
    _cliRelay = p?['cliRelay'] == true;
    _name = TextEditingController(text: p?['name'] as String? ?? '');
    _baseUrl = TextEditingController(text: p?['baseUrl'] as String? ?? '');
    // 地址一改，远程 CLI 开关的可见性要跟着变。
    _baseUrl.addListener(_onBaseUrlChanged);
    _token = TextEditingController();
    _model = TextEditingController(text: p?['model'] as String? ?? '');
    final modelOptions = (p?['modelOptions'] as List? ?? [])
        .map((e) => e.toString())
        .where((e) => e.trim().isNotEmpty)
        .toList();
    _models = TextEditingController(text: modelOptions.join('\n'));
    final aliasMap = (p?['aliasMap'] as Map?)?.cast<String, dynamic>() ?? {};
    _aliasModel = {
      for (final t in _aliasTiers)
        t: TextEditingController(
            text: (aliasMap[t] as Map?)?['model'] as String? ?? ''),
    };
    _aliasName = {
      for (final t in _aliasTiers)
        t: TextEditingController(
            text: (aliasMap[t] as Map?)?['name'] as String? ?? ''),
    };
    final qg = (p?['quotaGuard'] as Map?)?.cast<String, dynamic>();
    _quotaGuardEnabled = qg != null ? qg['enabled'] != false : _isOfficial;
    _qgFiveHour = TextEditingController(text: '${qg?['fiveHourPercent'] ?? 98}');
    _qgWeekly = TextEditingController(text: '${qg?['weeklyPercent'] ?? 98}');
    _qgMonthly = TextEditingController(text: '${qg?['monthlyPercent'] ?? 98}');
  }

  void _onBaseUrlChanged() {
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    _name.dispose();
    _baseUrl.dispose();
    _token.dispose();
    _model.dispose();
    _models.dispose();
    for (final c in _aliasModel.values) {
      c.dispose();
    }
    for (final c in _aliasName.values) {
      c.dispose();
    }
    _qgFiveHour.dispose();
    _qgWeekly.dispose();
    _qgMonthly.dispose();
    super.dispose();
  }

  Map<String, dynamic> _aliasMapPayload() {
    final map = <String, dynamic>{};
    for (final t in _aliasTiers) {
      final model = _aliasModel[t]!.text.trim();
      if (model.isEmpty) continue;
      map[t] = {'model': model, 'name': _aliasName[t]!.text.trim()};
    }
    return map;
  }

  List<String> _modelList() {
    final values = <String>[_model.text.trim()];
    values.addAll(_models.text.split(RegExp(r'[\n,]')).map((e) => e.trim()));
    final seen = <String>{};
    return values.where((e) => e.isNotEmpty && seen.add(e)).toList();
  }

  Map<String, dynamic>? _quotaGuardPayload() {
    num? parsePercent(TextEditingController ctrl, String label) {
      final raw = ctrl.text.trim();
      if (raw.isEmpty) return 98;
      final n = num.tryParse(raw);
      if (n == null || n < 1 || n > 100) {
        setState(() => _err = '$label 必须是 1–100 的数字');
        return null;
      }
      return n;
    }

    final fiveHour = parsePercent(_qgFiveHour, t('airQuotaGuardFiveHour'));
    if (fiveHour == null) return null;
    final weekly = parsePercent(_qgWeekly, t('airQuotaGuardWeekly'));
    if (weekly == null) return null;
    final monthly = parsePercent(_qgMonthly, t('airQuotaGuardMonthly'));
    if (monthly == null) return null;
    return {
      'enabled': _quotaGuardEnabled,
      'fiveHourPercent': fiveHour,
      'weeklyPercent': weekly,
      'monthlyPercent': monthly,
    };
  }

  Future<void> _save() async {
    final quotaGuard = _quotaGuardPayload();
    if (quotaGuard == null) return;
    if (_isOfficial) {
      setState(() {
        _saving = true;
        _err = null;
      });
      try {
        await widget.manage.updateProvider(
          widget.provider!['appType'] as String,
          widget.provider!['id'] as String,
          quotaGuard: quotaGuard,
        );
        if (mounted) Navigator.pop(context, true);
      } catch (e) {
        if (mounted) {
          setState(() {
            _err = '$e';
            _saving = false;
          });
        }
      }
      return;
    }
    final name = _name.text.trim();
    if (name.isEmpty) return setState(() => _err = '名称不能为空');
    setState(() {
      _saving = true;
      _err = null;
    });
    try {
      if (_isEdit) {
        await widget.manage.updateProvider(
          widget.provider!['appType'] as String,
          widget.provider!['id'] as String,
          name: name,
          baseUrl: _baseUrl.text.trim(),
          authToken: _token.text.trim(),
          model: _model.text.trim(),
          models: _modelList(),
          aliasMap: _appType == 'claude' ? _aliasMapPayload() : null,
          cliRelay: _showCliRelay ? _cliRelay : null,
          quotaGuard: quotaGuard,
        );
      } else {
        await widget.manage.createProvider(
          appType: _appType,
          name: name,
          baseUrl: _baseUrl.text.trim(),
          authToken: _token.text.trim(),
          model: _model.text.trim(),
          models: _modelList(),
          aliasMap: _appType == 'claude' ? _aliasMapPayload() : null,
          cliRelay: _showCliRelay ? _cliRelay : null,
          quotaGuard: quotaGuard,
        );
      }
      if (mounted) Navigator.pop(context, true);
    } catch (e) {
      if (mounted) {
        setState(() {
          _err = '$e';
          _saving = false;
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final bottom = MediaQuery.of(context).viewInsets.bottom;
    final hasToken = widget.provider?['hasToken'] == true;
    final mask = widget.provider?['tokenMask'] as String? ?? '';
    return Padding(
      padding: EdgeInsets.fromLTRB(16, 14, 16, 16 + bottom),
      child: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Center(
              child: Container(
                width: 38,
                height: 4,
                margin: const EdgeInsets.only(bottom: 14),
                decoration: BoxDecoration(color: AppColors.line, borderRadius: BorderRadius.circular(2)),
              ),
            ),
            Text(
                _isOfficial
                    ? t('airProviderEditTitle', {'name': widget.provider?['name']?.toString() ?? ''})
                    : (_isEdit ? '编辑 Provider' : '新建 Provider'),
                style: const TextStyle(color: AppColors.textBright, fontSize: 16, fontWeight: FontWeight.w700)),
            const SizedBox(height: 16),
            if (_isOfficial) ...[
              Text(
                t('airProviderOfficialLockedHint'),
                style: const TextStyle(color: AppColors.faint, fontSize: 12, height: 1.45),
              ),
              const SizedBox(height: 14),
            ] else ...[
            if (!_isEdit) ...[
              const _FieldLabel('类型'),
              Row(children: [
                _typeChoice('claude', 'Claude · Anthropic'),
                const SizedBox(width: 8),
                _typeChoice('codex', 'Codex · OpenAI'),
              ]),
              const SizedBox(height: 6),
            ],
            // 协议由类型决定（服务端按线路池定死，矛盾组合会被拒）。
            Text(
                _appType == 'claude'
                    ? '协议：Anthropic Messages。Base URL 填 Anthropic 兼容地址（如 …/anthropic）；上游只有 OpenAI 接口请选 Codex。'
                    : '协议：OpenAI Responses。Base URL 填到 /v1（CLI 请求 /v1/responses）；上游只有 Anthropic 接口请选 Claude。',
                style: const TextStyle(color: AppColors.faint, fontSize: 11.5, height: 1.4)),
            const SizedBox(height: 14),
            const _FieldLabel('名称'),
            _input(_name, hint: '如 DeepSeek / OpenRouter'),
            const SizedBox(height: 14),
            const _FieldLabel('Base URL'),
            _input(_baseUrl,
                hint: _appType == 'claude' ? 'https://api.deepseek.com/anthropic' : 'https://api.deepseek.com',
                mono: true),
            const SizedBox(height: 14),
            const _FieldLabel('API Key'),
            _input(_token,
                hint: hasToken ? '留空 = 保留原 key（$mask）' : 'sk-...',
                obscure: _obscureKey,
                suffix: IconButton(
                  icon: Icon(_obscureKey ? Icons.visibility_off_outlined : Icons.visibility_outlined,
                      size: 18, color: AppColors.muted),
                  onPressed: () => setState(() => _obscureKey = !_obscureKey),
                  tooltip: _obscureKey ? '显示 Key' : '隐藏 Key',
                  splashRadius: 16,
                )),
            const SizedBox(height: 14),
            const _FieldLabel('Model（可选）'),
            _input(_model, hint: '如 deepseek-v4-pro', mono: true),
            const SizedBox(height: 14),
            const _FieldLabel('可用模型列表（每行一个，可选）'),
            _input(_models, hint: 'deepseek-v4-pro\ndeepseek-flash', mono: true, maxLines: 3),
            if (_showCliRelay) ...[
              const SizedBox(height: 14),
              Container(
                decoration: BoxDecoration(
                  color: AppColors.panel2,
                  border: Border.all(color: AppColors.line),
                  borderRadius: BorderRadius.circular(10),
                ),
                child: SwitchListTile.adaptive(
                  contentPadding: const EdgeInsets.symmetric(horizontal: 12, vertical: 2),
                  title: Text(
                    t('airProviderCliRelayTitle'),
                    style: const TextStyle(color: AppColors.textBright, fontSize: 13.5, fontWeight: FontWeight.w600),
                  ),
                  subtitle: Text(
                    t('airProviderCliRelayHint'),
                    style: const TextStyle(color: AppColors.faint, fontSize: 11.5, height: 1.35),
                  ),
                  value: _cliRelay,
                  onChanged: (v) => setState(() => _cliRelay = v),
                ),
              ),
            ],
            if (_appType == 'claude') ...[
              const SizedBox(height: 14),
              const _FieldLabel('模型映射（分级覆盖，可选）'),
              const Text('让 Claude Code 内部 opus/sonnet/haiku/fable 分级请求路由到该 provider 的指定模型；留空则不覆盖该级别。',
                  style: TextStyle(color: AppColors.faint, fontSize: 11.5, height: 1.4)),
              const SizedBox(height: 8),
              for (final t in _aliasTiers) ...[
                _aliasTierRow(t),
                const SizedBox(height: 8),
              ],
            ],
            const SizedBox(height: 14),
            ],
            Container(
              key: const ValueKey('provider-editor-quota-guard'),
              padding: const EdgeInsets.all(12),
              decoration: BoxDecoration(
                color: AppColors.panel2,
                border: Border.all(color: AppColors.line),
                borderRadius: BorderRadius.circular(10),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  SwitchListTile.adaptive(
                    contentPadding: EdgeInsets.zero,
                    title: Text(
                      t('airProviderQuotaGuardSummary'),
                      style: const TextStyle(color: AppColors.textBright, fontSize: 13.5, fontWeight: FontWeight.w600),
                    ),
                    subtitle: Text(
                      t('airQuotaGuardDesc'),
                      style: const TextStyle(color: AppColors.faint, fontSize: 11.5, height: 1.35),
                    ),
                    value: _quotaGuardEnabled,
                    onChanged: (v) => setState(() => _quotaGuardEnabled = v),
                  ),
                  if (_quotaGuardEnabled) ...[
                    const SizedBox(height: 8),
                    Row(
                      children: [
                        Expanded(
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              _FieldLabel(t('airQuotaGuardFiveHour')),
                              _input(_qgFiveHour, hint: '98', mono: true),
                            ],
                          ),
                        ),
                        const SizedBox(width: 8),
                        Expanded(
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              _FieldLabel(t('airQuotaGuardWeekly')),
                              _input(_qgWeekly, hint: '98', mono: true),
                            ],
                          ),
                        ),
                        const SizedBox(width: 8),
                        Expanded(
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              _FieldLabel(t('airQuotaGuardMonthly')),
                              _input(_qgMonthly, hint: '98', mono: true),
                            ],
                          ),
                        ),
                      ],
                    ),
                  ],
                ],
              ),
            ),
            if (_err != null) ...[
              const SizedBox(height: 10),
              Text(_err!, style: const TextStyle(color: AppColors.danger, fontSize: 12.5)),
            ],
            const SizedBox(height: 18),
            SizedBox(
              height: 48,
              child: ElevatedButton(
                onPressed: _saving ? null : _save,
                child: _saving
                    ? const SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2, color: Color(0xFFffffff)))
                    : Text(widget.manage.settings.targetSaveLabel(_isEdit ? '保存' : '创建')),
              ),
            ),
          ],
        ),
      ),
    );
  }

  Widget _aliasTierRow(String tier) {
    return Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        SizedBox(
          width: 52,
          child: Padding(
            padding: const EdgeInsets.only(top: 12),
            child: Text(_aliasTierLabels[tier]!,
                style: const TextStyle(color: AppColors.muted, fontSize: 12.5)),
          ),
        ),
        const SizedBox(width: 8),
        Expanded(child: _input(_aliasModel[tier]!, hint: '模型 id（可选）', mono: true)),
        const SizedBox(width: 8),
        Expanded(child: _input(_aliasName[tier]!, hint: '显示名（可选）')),
      ],
    );
  }

  Widget _typeChoice(String value, String label) {
    final sel = _appType == value;
    return Expanded(
      child: GestureDetector(
        onTap: () => setState(() {
          _appType = value;
        }),
        child: Container(
          padding: const EdgeInsets.symmetric(vertical: 11),
          alignment: Alignment.center,
          decoration: BoxDecoration(
            color: sel ? AppColors.accentDark.withValues(alpha: 0.18) : AppColors.panel2,
            borderRadius: BorderRadius.circular(10),
            border: Border.all(color: sel ? AppColors.accent : AppColors.line),
          ),
          child: Text(label,
              style: TextStyle(
                  color: sel ? AppColors.accent : AppColors.muted,
                  fontWeight: FontWeight.w600,
                  fontSize: 13.5)),
        ),
      ),
    );
  }

  Widget _input(TextEditingController c,
      {String? hint, bool mono = false, bool obscure = false, int maxLines = 1, Widget? suffix}) {
    return TextField(
      controller: c,
      obscureText: obscure,
      maxLines: obscure ? 1 : maxLines,
      autocorrect: false,
      enableSuggestions: false,
      style: TextStyle(color: AppColors.text, fontSize: 14, fontFamily: mono ? 'monospace' : null),
      decoration: InputDecoration(
        hintText: hint,
        hintStyle: const TextStyle(color: AppColors.faint, fontSize: 12.5),
        filled: true,
        fillColor: AppColors.panel2,
        contentPadding: const EdgeInsets.symmetric(horizontal: 12, vertical: 12),
        suffixIcon: suffix,
        enabledBorder: OutlineInputBorder(
            borderRadius: BorderRadius.circular(10), borderSide: const BorderSide(color: AppColors.line)),
        focusedBorder: OutlineInputBorder(
            borderRadius: BorderRadius.circular(10), borderSide: const BorderSide(color: AppColors.accent)),
      ),
    );
  }
}

class _FieldLabel extends StatelessWidget {
  final String text;
  const _FieldLabel(this.text);
  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.only(bottom: 6, left: 2),
        child: Text(text,
            style: const TextStyle(color: AppColors.muted, fontSize: 12.5, fontWeight: FontWeight.w500)),
      );
}

class _ErrorView extends StatelessWidget {
  final String message;
  final VoidCallback onRetry;
  const _ErrorView({required this.message, required this.onRetry});
  @override
  Widget build(BuildContext context) => Center(
        child: Padding(
          padding: const EdgeInsets.all(32),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              const Icon(Icons.cloud_off_rounded, size: 42, color: AppColors.faint),
              const SizedBox(height: 14),
              Text('加载失败\n$message',
                  textAlign: TextAlign.center,
                  style: const TextStyle(color: AppColors.muted, fontSize: 13, height: 1.5)),
              const SizedBox(height: 16),
              OutlinedButton(
                onPressed: onRetry,
                style: OutlinedButton.styleFrom(side: const BorderSide(color: AppColors.lineStrong)),
                child: const Text('重试', style: TextStyle(color: AppColors.accent)),
              ),
            ],
          ),
        ),
      );
}
