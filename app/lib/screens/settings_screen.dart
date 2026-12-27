import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;
import 'package:url_launcher/url_launcher.dart';

import '../i18n.dart';
import '../models/message.dart';
import '../services/background_service.dart';
import '../services/connection_diagnostic_service.dart';
import '../services/connection_probe_service.dart';
import '../services/settings_service.dart';
import '../services/update_service.dart';
import '../theme.dart';
import '../widgets/connection_diagnostic_banner.dart';
import '../widgets/lan_discovery_picker.dart';
import '../widgets/named_back_button.dart';
import '../widgets/model_picker.dart';
import 'agent_resources_screen.dart';
import 'aux_screen.dart';
import 'bridge_settings_screen.dart';
import 'events_screen.dart';
import '../widgets/computer_spaces_shell.dart';
import 'provider_screen.dart';
import 'push_settings_screen.dart';
import 'secrets_screen.dart';
import 'token_usage_screen.dart';
import 'tunnel_settings_screen.dart';
import 'voice_settings_screen.dart';

enum SettingsInitialSection { global, goal }

enum SettingsPanel {
  connection('连接与服务地址', ['serverConnection']),
  models('默认模型', ['newSessionSettings']),
  notifications('通知与后台运行', ['notifications']),
  goal('无人值守 · 目标预检', ['goalPrecheck']),
  appearance('语言与外观', ['appearance']),
  security('访问安全', ['serverSettings']),
  advanced('开发者模式', ['experienceMode']),
  about('关于与更新', ['about']);

  const SettingsPanel(this.title, this.keys);
  final String title;
  final List<String> keys;
}

/// Unified in-app settings page. Covers app-local config (server connection,
/// default model, notifications, appearance) and links out to the web
/// dashboard for server-side settings (voice keys, WeChat, …). Scheduled
/// tasks live on the home workspace bar, not here.
class SettingsScreen extends StatefulWidget {
  final SettingsService settings;
  final SettingsInitialSection initialSection;
  final SettingsPanel? panel;
  final ConnectionProbeService? probeService;
  final ConnectionDiagnosticService? diagnosticService;

  const SettingsScreen({
    super.key,
    required this.settings,
    this.initialSection = SettingsInitialSection.global,
    this.panel,
    this.probeService,
    this.diagnosticService,
  });

  @override
  State<SettingsScreen> createState() => _SettingsScreenState();
}

class _SettingsScreenState extends State<SettingsScreen> {
  final GlobalKey _goalSectionKey = GlobalKey();
  late final TextEditingController _hostCtrl;
  late final TextEditingController _tokenCtrl;

  late List<ServerHistoryEntry> _serverHistory;

  late String _defaultModel;
  late bool _notify;
  late bool _keepAlive;
  late double _fontScale;
  bool _savingServer = false;
  bool _diagnosingServer = false;
  int _diagGen = 0;
  String? _serverStatus;
  ConnectionDiagnosticReport? _diagnosticReport;
  ConnectionDiagnosticService? _ownedDiagnosticService;

  // Goal precheck config (server-side, read/written via /api/settings/goal)
  static const List<String> _goalDimKeys = [
    'objective',
    'criteria',
    'scope',
    'executable',
  ];
  final Map<String, bool> _goalDims = {
    'objective': true,
    'criteria': true,
    'scope': true,
    'executable': true,
  };
  late final TextEditingController _goalMinCtrl;
  bool _goalSaving = false;
  String? _goalStatus;

  // Access-token (remote-login password). Masked preview; editable only from localhost.
  String _accessTokenMasked = '';
  bool _hasAccessToken = false;
  bool _accessTokenReadOnly = false;
  String? _accessTokenStatus;
  late final TextEditingController _accessTokenCtrl;

  bool _checkingUpdate = false;
  String _appVersion = '…';

  @override
  void initState() {
    super.initState();
    final s = widget.settings;
    _hostCtrl = TextEditingController(text: s.host);
    _tokenCtrl = TextEditingController(text: s.token);
    _serverHistory = s.serverHistory;
    _defaultModel = s.defaultModel;
    _notify = s.notificationsEnabled;
    _keepAlive = s.keepAliveEnabled;
    _fontScale = s.fontScale.value;
    _goalMinCtrl = TextEditingController(text: '60');
    _accessTokenCtrl = TextEditingController();
    if (s.advancedMode.value || widget.panel == SettingsPanel.security || widget.panel == SettingsPanel.goal) {
      _loadAdvancedSettings();
    }
    _loadVersion();
    if (widget.initialSection == SettingsInitialSection.goal) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        final target = _goalSectionKey.currentContext;
        if (!mounted || target == null) return;
        Scrollable.ensureVisible(
          target,
          alignment: 0.05,
          duration: const Duration(milliseconds: 280),
          curve: Curves.easeOutCubic,
        );
      });
    }
  }

  void _loadAdvancedSettings() {
    _loadGoalConfig();
    _loadAccessToken();
  }

  Future<void> _setAdvancedMode(bool value) async {
    await widget.settings.setAdvancedMode(value);
    if (!mounted) return;
    setState(() {});
    if (value) _loadAdvancedSettings();
  }

  @override
  void dispose() {
    _diagGen++;
    _ownedDiagnosticService?.close();
    _hostCtrl.dispose();
    _tokenCtrl.dispose();
    _goalMinCtrl.dispose();
    _accessTokenCtrl.dispose();
    super.dispose();
  }

  Future<void> _loadAccessToken() async {
    try {
      final s = widget.settings;
      final headers = <String, String>{};
      if (s.token.isNotEmpty) headers['X-Access-Token'] = s.token;
      final res = await http
          .get(
            Uri.parse(s.buildHttpUrl('/api/settings/access-token')),
            headers: headers,
          )
          .timeout(const Duration(seconds: 15));
      if (res.statusCode != 200 || !mounted) return;
      final d = jsonDecode(utf8.decode(res.bodyBytes)) as Map<String, dynamic>;
      setState(() {
        _hasAccessToken = d['hasToken'] == true;
        _accessTokenMasked = (d['masked'] ?? '') as String;
        _accessTokenReadOnly = d['canEdit'] != true;
        _accessTokenCtrl.text = _accessTokenMasked;
      });
    } catch (_) {}
  }

  Future<void> _saveAccessToken() async {
    final raw = _accessTokenCtrl.text.trim();
    // The server rejects payloads that still contain the masked placeholder
    // (no real change). Detect that and treat as a no-op.
    if (raw == _accessTokenMasked || raw.contains('****')) {
      if (mounted) setState(() => _accessTokenStatus = t('unchanged'));
      return;
    }
    setState(() => _accessTokenStatus = t('saving'));
    try {
      final s = widget.settings;
      final headers = <String, String>{'Content-Type': 'application/json'};
      if (s.token.isNotEmpty) headers['X-Access-Token'] = s.token;
      final res = await http
          .post(
            Uri.parse(s.buildHttpUrl('/api/settings/access-token')),
            headers: headers,
            body: jsonEncode({'token': raw}),
          )
          .timeout(const Duration(seconds: 15));
      if (!mounted) return;
      if (res.statusCode == 403) {
        setState(() {
          _accessTokenReadOnly = true;
          _accessTokenStatus = t('localOnlyEdit');
        });
      } else if (res.statusCode == 400) {
        final d =
            jsonDecode(utf8.decode(res.bodyBytes)) as Map<String, dynamic>;
        setState(() => _accessTokenStatus = d['error'] ?? t('noValidChange'));
      } else if (res.statusCode == 200) {
        setState(() => _accessTokenStatus = t('saved'));
        await _loadAccessToken(); // refresh the masked preview
      } else {
        setState(
          () => _accessTokenStatus = t('saveFailedHttp', {
            'status': '${res.statusCode}',
          }),
        );
      }
    } catch (e) {
      if (mounted) {
        setState(() => _accessTokenStatus = t('saveFailed', {'error': '$e'}));
      }
    }
  }

  Future<void> _loadGoalConfig() async {
    try {
      final s = widget.settings;
      final headers = <String, String>{};
      if (s.token.isNotEmpty) headers['X-Access-Token'] = s.token;
      final res = await http
          .get(
            Uri.parse(s.buildHttpUrl('/api/settings/goal')),
            headers: headers,
          )
          .timeout(const Duration(seconds: 15));
      if (res.statusCode != 200 || !mounted) return;
      final d = jsonDecode(utf8.decode(res.bodyBytes)) as Map<String, dynamic>;
      final dims = (d['dimensions'] as Map?) ?? {};
      setState(() {
        for (final k in _goalDimKeys) {
          _goalDims[k] = dims[k] != false;
        }
        _goalMinCtrl.text = (d['minScore'] ?? 60).toString();
      });
    } catch (_) {}
  }

  Future<void> _saveGoalConfig() async {
    setState(() {
      _goalSaving = true;
      _goalStatus = null;
    });
    try {
      final s = widget.settings;
      final headers = <String, String>{'Content-Type': 'application/json'};
      if (s.token.isNotEmpty) headers['X-Access-Token'] = s.token;
      final minScore = int.tryParse(_goalMinCtrl.text.trim()) ?? 60;
      final res = await http
          .post(
            Uri.parse(s.buildHttpUrl('/api/settings/goal')),
            headers: headers,
            body: jsonEncode({'dimensions': _goalDims, 'minScore': minScore}),
          )
          .timeout(const Duration(seconds: 15));
      if (!mounted) return;
      setState(
        () => _goalStatus = res.statusCode == 200
            ? t('saved')
            : t('saveFailedHttp', {'status': '${res.statusCode}'}),
      );
    } catch (e) {
      if (mounted) {
        setState(() => _goalStatus = t('saveFailed', {'error': '$e'}));
      }
    } finally {
      if (mounted) setState(() => _goalSaving = false);
    }
  }

  static bool _shouldAutoDiagnose(ConnectionProbeFailure failure) =>
      failure == ConnectionProbeFailure.unreachable ||
      failure == ConnectionProbeFailure.notMulticc ||
      failure == ConnectionProbeFailure.notReady;

  Future<ConnectionDiagnosticReport?> _runServerDiagnostic({
    String? hostOverride,
    String? tokenOverride,
  }) async {
    final host = (hostOverride ?? _hostCtrl.text).trim();
    if (host.isEmpty) {
      if (mounted) {
        setState(() => _serverStatus = t('serverAddressRequired'));
      }
      return null;
    }
    final token = (tokenOverride ?? _tokenCtrl.text).trim();
    final gen = ++_diagGen;
    if (mounted) setState(() => _diagnosingServer = true);
    final svc =
        widget.diagnosticService ??
        (_ownedDiagnosticService ??= ConnectionDiagnosticService());
    try {
      final report = await svc.diagnose(host: host, token: token);
      if (!mounted || gen != _diagGen) return null;
      setState(() {
        _diagnosingServer = false;
        _diagnosticReport = report;
      });
      return report;
    } catch (_) {
      if (mounted && gen == _diagGen) {
        setState(() => _diagnosingServer = false);
      }
      return null;
    }
  }

  Future<void> _saveServer() async {
    final host = _hostCtrl.text.trim();
    if (host.isEmpty) {
      setState(() {
        _serverStatus = t('serverAddressRequired');
        _diagGen++;
        _diagnosingServer = false;
        _diagnosticReport = null;
      });
      return;
    }
    _diagGen++;
    setState(() {
      _savingServer = true;
      _diagnosingServer = false;
      _serverStatus = null;
      _diagnosticReport = null;
    });
    final token = _tokenCtrl.text.trim();
    final probe = widget.probeService ?? ConnectionProbeService();
    final result = await probe.probe(host: host, token: token);
    if (widget.probeService == null) probe.close();
    if (!mounted) return;
    if (!result.ok) {
      final failure = result.failure!;
      setState(() {
        _savingServer = false;
        _serverStatus = _connectionError(failure);
      });
      if (_shouldAutoDiagnose(failure) &&
          (widget.diagnosticService != null || widget.probeService == null)) {
        unawaited(
          _runServerDiagnostic(hostOverride: host, tokenOverride: token),
        );
      }
      return;
    }
    await widget.settings.save(host: result.normalizedHost, token: token);
    await widget.settings.rememberServer(result.normalizedHost, token);
    if (!mounted) return;
    // Reconnect with a fresh SessionManager / MainShell, same as first setup.
    Navigator.of(context, rootNavigator: true).pushAndRemoveUntil(
      MaterialPageRoute(
        builder: (_) => ComputerSpacesShell(settings: widget.settings),
      ),
      (route) => false,
    );
  }

  String _connectionError(ConnectionProbeFailure failure) => switch (failure) {
    ConnectionProbeFailure.invalidAddress => t('connectErrorInvalidAddress'),
    ConnectionProbeFailure.insecureAddress => t('connectErrorInsecureAddress'),
    ConnectionProbeFailure.unreachable => t('connectErrorUnreachable'),
    ConnectionProbeFailure.authentication => t('connectErrorAuthentication'),
    ConnectionProbeFailure.notMulticc => t('connectErrorNotMulticc'),
    ConnectionProbeFailure.notReady => t('connectErrorNotReady'),
    ConnectionProbeFailure.incompatible => t('connectErrorIncompatible'),
  };

  void _applyHistory(ServerHistoryEntry e) {
    setState(() {
      _hostCtrl.text = e.host;
      _tokenCtrl.text = e.token;
      _serverStatus = null;
    });
  }

  Future<void> _clearHistory() async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        backgroundColor: AppColors.panel,
        title: Text(
          t('clearConnectionHistory'),
          style: const TextStyle(color: AppColors.text, fontSize: 16),
        ),
        content: Text(
          t('clearConnectionHistoryBody'),
          style: const TextStyle(color: AppColors.muted, fontSize: 13),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx, false),
            child: Text(
              t('cancel'),
              style: const TextStyle(color: AppColors.muted),
            ),
          ),
          TextButton(
            onPressed: () => Navigator.pop(ctx, true),
            child: Text(
              t('clearAction'),
              style: const TextStyle(color: AppColors.danger),
            ),
          ),
        ],
      ),
    );
    if (ok != true) return;
    await widget.settings.clearServerHistory();
    if (!mounted) return;
    setState(() => _serverHistory = []);
    _snack(t('connectionHistoryCleared'));
  }

  Future<void> _pickModel() async {
    final picked = await showClaudeModelPicker(context, current: _defaultModel);
    if (picked == null || !mounted) return;
    setState(() => _defaultModel = picked);
    await widget.settings.save(defaultModel: picked);
  }

  Future<void> _openWebDashboard() async {
    var h = widget.settings.host.trim().replaceAll(RegExp(r'/$'), '');
    if (h.isEmpty) {
      _snack(t('configureServerFirst'));
      return;
    }
    if (!h.startsWith('http')) h = 'http://$h';
    final tok = widget.settings.token.trim();
    final uri = Uri.parse('$h/manage${tok.isNotEmpty ? '?token=$tok' : ''}');
    if (!await launchUrl(uri, mode: LaunchMode.externalApplication)) {
      if (mounted) _snack(t('openBrowserFailed'));
    }
  }

  void _snack(String msg) {
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(msg)));
  }

  Future<void> _loadVersion() async {
    final v = await UpdateService.currentVersion();
    if (mounted) setState(() => _appVersion = v);
  }

  Future<void> _checkUpdate() async {
    setState(() => _checkingUpdate = true);
    try {
      await UpdateService.checkUpdateManually(context, widget.settings);
    } finally {
      if (mounted) setState(() => _checkingUpdate = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final advancedMode = widget.settings.advancedMode.value;
    final showDetails = advancedMode || widget.panel != null;
    return Scaffold(
      backgroundColor: AppColors.bg,
      appBar: AppBar(leading: const NamedBackButton(), leadingWidth: 100,
        title: Text(widget.panel?.title ?? t('settingsTitle'))),
      body: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(16, 12, 16, 40),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
          _Section(
            title: t('experienceMode'),
            children: [
              SwitchListTile(
                contentPadding: EdgeInsets.zero,
                title: Text(
                  advancedMode ? t('advancedMode') : t('basicMode'),
                  style: const TextStyle(color: AppColors.text, fontSize: 14),
                ),
                subtitle: Text(
                  t('developerOptionsHint'),
                  style: const TextStyle(color: AppColors.muted, fontSize: 12),
                ),
                value: advancedMode,
                activeColor: const Color(0xFFffffff),
                activeTrackColor: AppColors.accent,
                onChanged: _setAdvancedMode,
              ),
            ],
          ),
          // 保险箱不是「服务器设置里的一个开关」：条目会按同名环境变量注入子进程，
          // 它是 App 设置里唯一改变 agent 运行环境的一份配置。所以不埋在
          // 「服务器设置」深处、也不受高级模式开关约束 —— 摆在第一屏，和 Web 控制
          // 中心顶部那张固定卡片是同一条规矩（见 manage.html 的 .nav-pinned）。
          _Section(
            title: t('secretsVaultTitle'),
            children: [
              _NavTile(
                icon: Icons.key_outlined,
                title: t('secretsVaultEntry'),
                subtitle: t('secretsVaultHint'),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute<void>(
                    builder: (_) => SecretsScreen(settings: widget.settings),
                  ),
                ),
              ),
            ],
          ),
          // 「更多连接方式」不再只藏在 高级模式 → 管理 → 线路 → 页底折叠卡 里：
          // 跨设备共享和 ZCode/Kimi 登录是独立向导，设置页点一下就能外开，
          // 也就不用为了这两项先开高级模式。
          _Section(
            title: t('moreConnectionsTitle'),
            children: [
              _NavTile(
                key: const ValueKey('settings-connection-device'),
                icon: Icons.devices_other_rounded,
                title: t('connectionDeviceTitle'),
                subtitle: t('connectionDeviceHint'),
                onTap: () =>
                    unawaited(openProviderConnection(widget.settings, 'device')),
              ),
              const SizedBox(height: 8),
              _NavTile(
                key: const ValueKey('settings-connection-native'),
                icon: Icons.terminal_rounded,
                title: t('connectionNativeTitle'),
                subtitle: t('connectionNativeHint'),
                onTap: () =>
                    unawaited(openProviderConnection(widget.settings, 'native')),
              ),
            ],
          ),
          _Section(
            title: t('serverConnection'),
            children: [
              if (_serverHistory.isNotEmpty) ...[
                Row(
                  children: [
                    Expanded(child: _Label(t('history'))),
                    InkWell(
                      onTap: _clearHistory,
                      borderRadius: BorderRadius.circular(6),
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 4,
                          vertical: 2,
                        ),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            const Icon(
                              Icons.delete_outline,
                              size: 15,
                              color: AppColors.danger,
                            ),
                            const SizedBox(width: 4),
                            Text(
                              t('clearHistoryRecords'),
                              style: const TextStyle(
                                color: AppColors.danger,
                                fontSize: 12,
                              ),
                            ),
                          ],
                        ),
                      ),
                    ),
                  ],
                ),
                _HistoryDropdown(
                  entries: _serverHistory,
                  currentHost: _hostCtrl.text.trim(),
                  onSelected: _applyHistory,
                ),
                const SizedBox(height: 14),
              ],
              _Label(t('serverAddress')),
              _Input(
                controller: _hostCtrl,
                hint: 'http://192.168.1.100:3456',
                keyboardType: TextInputType.url,
              ),
              const SizedBox(height: 8),
              LanDiscoveryPicker(
                onSelected: (server) => setState(() {
                  // Selecting a discovery result only fills the draft URL. It
                  // never changes credentials or reconnects automatically.
                  _hostCtrl.text = server.httpUrl;
                  _serverStatus = null;
                }),
              ),
              const SizedBox(height: 14),
              _Label(t('accessPassword')),
              _Input(
                controller: _tokenCtrl,
                hint: t('optionalIfUnset'),
                obscure: true,
              ),
              if (_serverStatus != null) ...[
                const SizedBox(height: 10),
                Text(
                  _serverStatus!,
                  style: const TextStyle(color: AppColors.danger, fontSize: 13),
                ),
              ],
              if (_diagnosingServer || _diagnosticReport != null) ...[
                const SizedBox(height: 10),
                ConnectionDiagnosticCard(
                  report: _diagnosticReport,
                  running: _diagnosingServer,
                  onRerun: () => _runServerDiagnostic(),
                ),
              ],
              const SizedBox(height: 16),
              SizedBox(
                width: double.infinity,
                child: ElevatedButton(
                  onPressed: _savingServer ? null : _saveServer,
                  child: _savingServer
                      ? const SizedBox(
                          width: 18,
                          height: 18,
                          child: CircularProgressIndicator(
                            strokeWidth: 2,
                            color: Color(0xFFffffff),
                          ),
                        )
                      : Text(
                          t('saveAndReconnect'),
                          style: const TextStyle(fontWeight: FontWeight.w700),
                        ),
                ),
              ),
              const SizedBox(height: 8),
              SizedBox(
                width: double.infinity,
                child: OutlinedButton.icon(
                  key: const ValueKey('settings-diagnose-connection'),
                  onPressed: (_savingServer || _diagnosingServer)
                      ? null
                      : () => unawaited(_runServerDiagnostic()),
                  icon: const Icon(Icons.troubleshoot_rounded, size: 17),
                  label: Text(t('connDiagRunAction')),
                ),
              ),
            ],
          ),
          _advancedOnly(showDetails, _Section(
            title: t('newSessionSettings'),
            children: [
              _Tile(
                label: t('defaultClaudeModel'),
                value: claudeModelShortName(_defaultModel),
                onTap: _pickModel,
              ),
              _Hint(t('defaultClaudeModelHint')),
            ],
          )),
          _Section(
            title: t('notifications'),
            children: [
              SwitchListTile(
                contentPadding: EdgeInsets.zero,
                title: Text(
                  t('taskCompletionNotifications'),
                  style: const TextStyle(color: AppColors.text, fontSize: 14),
                ),
                subtitle: Text(
                  t('taskCompletionNotificationsHint'),
                  style: const TextStyle(color: AppColors.muted, fontSize: 12),
                ),
                value: _notify,
                activeColor: const Color(0xFFffffff),
                activeTrackColor: AppColors.accent,
                onChanged: (v) async {
                  setState(() => _notify = v);
                  await widget.settings.save(notificationsEnabled: v);
                },
              ),
              if (BackgroundKeepAlive.isSupported)
                SwitchListTile(
                  contentPadding: EdgeInsets.zero,
                  title: Text(
                    t('backgroundKeepAlive'),
                    style: const TextStyle(color: AppColors.text, fontSize: 14),
                  ),
                  subtitle: Text(
                    t('backgroundKeepAliveHint'),
                    style: const TextStyle(
                      color: AppColors.muted,
                      fontSize: 12,
                    ),
                  ),
                  value: _keepAlive,
                  activeColor: const Color(0xFFffffff),
                  activeTrackColor: AppColors.accent,
                  onChanged: (v) async {
                    setState(() => _keepAlive = v);
                    await widget.settings.save(keepAliveEnabled: v);
                  },
                ),
            ],
          ),
          _advancedOnly(showDetails, _Section(
            key: _goalSectionKey,
            title: t('goalPrecheck'),
            children: [
              _Hint(t('goalPrecheckHint')),
              ..._goalDimKeys.map(
                (k) => SwitchListTile(
                  contentPadding: EdgeInsets.zero,
                  title: Text(
                    _goalDimLabel(k)[0],
                    style: const TextStyle(color: AppColors.text, fontSize: 14),
                  ),
                  subtitle: Text(
                    _goalDimLabel(k)[1],
                    style: const TextStyle(
                      color: AppColors.muted,
                      fontSize: 12,
                    ),
                  ),
                  value: _goalDims[k] ?? true,
                  activeColor: const Color(0xFFffffff),
                  activeTrackColor: AppColors.accent,
                  onChanged: (v) => setState(() => _goalDims[k] = v),
                ),
              ),
              const SizedBox(height: 10),
              _Label(t('goalScoreThreshold')),
              _Input(
                controller: _goalMinCtrl,
                hint: '60',
                keyboardType: TextInputType.number,
              ),
              if (_goalStatus != null) ...[
                const SizedBox(height: 10),
                Text(
                  _goalStatus!,
                  style: const TextStyle(color: AppColors.accent, fontSize: 13),
                ),
              ],
              const SizedBox(height: 14),
              SizedBox(
                width: double.infinity,
                child: ElevatedButton(
                  onPressed: _goalSaving ? null : _saveGoalConfig,
                  child: _goalSaving
                      ? const SizedBox(
                          width: 18,
                          height: 18,
                          child: CircularProgressIndicator(
                            strokeWidth: 2,
                            color: Color(0xFFffffff),
                          ),
                        )
                      : Text(
                          t('saveGoalPrecheck'),
                          style: const TextStyle(fontWeight: FontWeight.w700),
                        ),
                ),
              ),
            ],
          )),
          _Section(
            title: t('appearance'),
            children: [
              SegmentedButton<String>(
                segments: [
                  ButtonSegment(value: 'zh', label: Text(t('languageChinese'))),
                  ButtonSegment(value: 'en', label: Text(t('languageEnglish'))),
                ],
                selected: {widget.settings.lang},
                onSelectionChanged: (selection) async {
                  await widget.settings.setLanguage(selection.first);
                },
              ),
              const SizedBox(height: 18),
              Row(
                children: [
                  Text(
                    t('fontSize'),
                    style: const TextStyle(color: AppColors.text, fontSize: 14),
                  ),
                  const Spacer(),
                  Text(
                    '${(_fontScale * 100).round()}%',
                    style: const TextStyle(
                      color: AppColors.accent,
                      fontSize: 13,
                      fontFamily: 'monospace',
                    ),
                  ),
                ],
              ),
              Slider(
                value: _fontScale,
                min: 0.85,
                max: 1.4,
                divisions: 11,
                activeColor: AppColors.accent,
                inactiveColor: AppColors.line,
                label: '${(_fontScale * 100).round()}%',
                onChanged: (v) {
                  setState(() => _fontScale = v);
                  widget.settings.fontScale.value = v; // live preview
                },
                onChangeEnd: (v) => widget.settings.save(fontScale: v),
              ),
              _Hint(t('fontSizePreview')),
            ],
          ),
          _advancedOnly(showDetails, _Section(
            title: t('management'),
            children: [
              _NavTile(
                icon: Icons.swap_horiz_rounded,
                title: t('providerConfig'),
                subtitle: t('providerConfigHint'),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute<void>(
                    builder: (_) => ProviderScreen(settings: widget.settings),
                  ),
                ),
              ),
              const SizedBox(height: 8),
              _NavTile(
                icon: Icons.auto_awesome_outlined,
                title: t('auxAssistant'),
                subtitle: t('auxAssistantHint'),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute<void>(
                    builder: (_) => AuxScreen(settings: widget.settings),
                  ),
                ),
              ),
              const SizedBox(height: 8),
              _NavTile(
                icon: Icons.dataset_outlined,
                title: t('agentResources'),
                subtitle: t('agentResourcesHint'),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute<void>(
                    builder: (_) =>
                        AgentResourcesScreen(settings: widget.settings),
                  ),
                ),
              ),
              const SizedBox(height: 8),
              _NavTile(
                icon: Icons.hub_outlined,
                title: t('messageBridges'),
                subtitle: t('messageBridgesHint'),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute<void>(
                    builder: (_) =>
                        BridgeSettingsScreen(settings: widget.settings),
                  ),
                ),
              ),
            ],
          )),
          _advancedOnly(showDetails, _Section(
            title: t('serverSettings'),
            children: [
              _Hint(t('serverSettingsHint')),
              const SizedBox(height: 10),
              // Access token (remote-login password) — masked preview + edit.
              Text(
                t('accessPassword'),
                style: const TextStyle(color: AppColors.text, fontSize: 14),
              ),
              const SizedBox(height: 2),
              Text(
                _hasAccessToken
                    ? t('currentMaskedValue', {'value': _accessTokenMasked})
                    : t('remoteAccessUnprotected'),
                style: const TextStyle(color: AppColors.muted, fontSize: 12),
              ),
              const SizedBox(height: 8),
              Row(
                children: [
                  Expanded(
                    child: TextField(
                      controller: _accessTokenCtrl,
                      obscureText: true,
                      enabled: !_accessTokenReadOnly,
                      style: const TextStyle(
                        color: AppColors.text,
                        fontSize: 13,
                      ),
                      decoration: InputDecoration(
                        isDense: true,
                        hintText: t('clearOnlyLocal'),
                        border: const OutlineInputBorder(),
                      ),
                    ),
                  ),
                  const SizedBox(width: 8),
                  FilledButton(
                    onPressed: _accessTokenReadOnly ? null : _saveAccessToken,
                    child: Text(t('save')),
                  ),
                ],
              ),
              if (_accessTokenStatus != null) ...[
                const SizedBox(height: 6),
                Text(
                  _accessTokenStatus!,
                  style: const TextStyle(color: AppColors.accent, fontSize: 13),
                ),
              ],
              if (_accessTokenReadOnly) ...[
                const SizedBox(height: 4),
                _Hint(t('remoteReadOnlyHint')),
              ],
              if (widget.panel == null) ...[
              const Divider(height: 24),
              const SizedBox(height: 8),
              _NavTile(
                icon: Icons.history,
                title: t('activityLog'),
                subtitle: t('activityLogHint'),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute<void>(
                    builder: (_) => EventsScreen(settings: widget.settings),
                  ),
                ),
              ),
              const SizedBox(height: 8),
              _NavTile(
                icon: Icons.token_outlined,
                title: t('tokenUsage'),
                subtitle: t('tokenUsageHint'),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute<void>(
                    builder: (_) => TokenUsageScreen(settings: widget.settings),
                  ),
                ),
              ),
              const SizedBox(height: 8),
              _NavTile(
                icon: Icons.notifications_active_outlined,
                title: t('pushNotifications'),
                subtitle: t('pushNotificationsHint'),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute<void>(
                    builder: (_) =>
                        PushSettingsScreen(settings: widget.settings),
                  ),
                ),
              ),
              const SizedBox(height: 8),
              _NavTile(
                icon: Icons.vpn_lock_outlined,
                title: t('tunnel'),
                subtitle: t('tunnelHint'),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute<void>(
                    builder: (_) =>
                        TunnelSettingsScreen(settings: widget.settings),
                  ),
                ),
              ),
              const SizedBox(height: 8),
              _NavTile(
                icon: Icons.record_voice_over_outlined,
                title: t('voiceSettings'),
                subtitle: t('voiceSettingsHint'),
                onTap: () => Navigator.push(
                  context,
                  MaterialPageRoute<void>(
                    builder: (_) =>
                        VoiceSettingsScreen(settings: widget.settings),
                  ),
                ),
              ),
              const Divider(height: 24),
              SizedBox(
                width: double.infinity,
                child: OutlinedButton.icon(
                  onPressed: _openWebDashboard,
                  icon: const Icon(
                    Icons.open_in_new,
                    size: 18,
                    color: AppColors.accent,
                  ),
                  label: Text(
                    t('openWebDashboard'),
                    style: const TextStyle(color: AppColors.accent),
                  ),
                  style: OutlinedButton.styleFrom(
                    side: const BorderSide(color: AppColors.lineStrong),
                    padding: const EdgeInsets.symmetric(vertical: 14),
                    shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(10),
                    ),
                  ),
                ),
              ),
              ],
            ],
          )),
          _Section(
            title: t('about'),
            children: [
              Row(
                children: [
                  Text(
                    t('currentVersion'),
                    style: const TextStyle(color: AppColors.text, fontSize: 14),
                  ),
                  const Spacer(),
                  Text(
                    _appVersion,
                    style: const TextStyle(
                      color: AppColors.accent,
                      fontSize: 13,
                      fontFamily: 'monospace',
                    ),
                  ),
                ],
              ),
              _Hint(t(UpdateService.versionFormatHintKey())),
              const SizedBox(height: 14),
              SizedBox(
                width: double.infinity,
                child: OutlinedButton.icon(
                  onPressed: _checkingUpdate ? null : _checkUpdate,
                  icon: _checkingUpdate
                      ? const SizedBox(
                          width: 16,
                          height: 16,
                          child: CircularProgressIndicator(
                            strokeWidth: 2,
                            color: AppColors.accent,
                          ),
                        )
                      : const Icon(
                          Icons.system_update_alt,
                          size: 18,
                          color: AppColors.accent,
                        ),
                  label: Text(
                    _checkingUpdate ? t('checking') : t('checkForUpdates'),
                    style: const TextStyle(color: AppColors.accent),
                  ),
                  style: OutlinedButton.styleFrom(
                    side: const BorderSide(color: AppColors.lineStrong),
                    padding: const EdgeInsets.symmetric(vertical: 14),
                    shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(10),
                    ),
                  ),
                ),
              ),
            ],
          ),
          ].where((child) => widget.panel == null ||
            child is _Section && widget.panel!.keys.any((key) => child.title == t(key))).toList(),
        ),
      ),
    );
  }
}

Widget _advancedOnly(bool enabled, Widget child) =>
    enabled ? child : const SizedBox.shrink();

// Goal precheck dimension labels: key → [title, subtitle].
List<String> _goalDimLabel(String key) => switch (key) {
  'criteria' => [t('goalCriteria'), t('goalCriteriaHint')],
  'scope' => [t('goalScope'), t('goalScopeHint')],
  'executable' => [t('goalExecutable'), t('goalExecutableHint')],
  _ => [t('goalObjective'), t('goalObjectiveHint')],
};

// ── Small building blocks ──

class _Section extends StatelessWidget {
  final String title;
  final List<Widget> children;
  const _Section({super.key, required this.title, required this.children});

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.only(bottom: 18),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Padding(
            padding: const EdgeInsets.only(left: 4, bottom: 8),
            child: Text(
              title.toUpperCase(),
              style: const TextStyle(
                color: AppColors.faint,
                fontSize: 11,
                fontWeight: FontWeight.w600,
                letterSpacing: 1.2,
              ),
            ),
          ),
          Container(
            padding: const EdgeInsets.all(16),
            decoration: BoxDecoration(
              color: AppColors.panel,
              border: Border.all(color: AppColors.line),
              borderRadius: BorderRadius.circular(14),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: children,
            ),
          ),
        ],
      ),
    );
  }
}

class _Label extends StatelessWidget {
  final String text;
  const _Label(this.text);
  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.only(bottom: 6),
    child: Text(
      text,
      style: const TextStyle(
        color: AppColors.muted,
        fontSize: 12,
        fontWeight: FontWeight.w500,
      ),
    ),
  );
}

class _Hint extends StatelessWidget {
  final String text;
  const _Hint(this.text);
  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.only(top: 8),
    child: Text(
      text,
      style: const TextStyle(color: AppColors.faint, fontSize: 12, height: 1.5),
    ),
  );
}

class _NavTile extends StatelessWidget {
  final IconData icon;
  final String title;
  final String subtitle;
  final VoidCallback onTap;
  const _NavTile({
    super.key,
    required this.icon,
    required this.title,
    required this.subtitle,
    required this.onTap,
  });
  @override
  Widget build(BuildContext context) {
    return InkWell(
      onTap: onTap,
      borderRadius: BorderRadius.circular(10),
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 6),
        child: Row(
          children: [
            Icon(icon, size: 20, color: AppColors.accent),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    title,
                    style: const TextStyle(
                      color: AppColors.text,
                      fontSize: 14,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const SizedBox(height: 2),
                  Text(
                    subtitle,
                    style: const TextStyle(
                      color: AppColors.faint,
                      fontSize: 12,
                    ),
                  ),
                ],
              ),
            ),
            const Icon(
              Icons.chevron_right_rounded,
              color: AppColors.faint,
              size: 20,
            ),
          ],
        ),
      ),
    );
  }
}

class _Tile extends StatelessWidget {
  final String label;
  final String value;
  final VoidCallback onTap;
  const _Tile({required this.label, required this.value, required this.onTap});
  @override
  Widget build(BuildContext context) {
    return InkWell(
      onTap: onTap,
      borderRadius: BorderRadius.circular(10),
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 8),
        child: Row(
          children: [
            Text(
              label,
              style: const TextStyle(color: AppColors.text, fontSize: 14),
            ),
            const Spacer(),
            Flexible(
              child: Text(
                value,
                textAlign: TextAlign.right,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(color: AppColors.accent, fontSize: 13),
              ),
            ),
            const Icon(Icons.chevron_right, color: AppColors.faint, size: 20),
          ],
        ),
      ),
    );
  }
}

class _HistoryDropdown extends StatelessWidget {
  final List<ServerHistoryEntry> entries;
  final String currentHost;
  final ValueChanged<ServerHistoryEntry> onSelected;
  const _HistoryDropdown({
    required this.entries,
    required this.currentHost,
    required this.onSelected,
  });

  @override
  Widget build(BuildContext context) {
    String norm(String v) =>
        v.trim().replaceAll(RegExp(r'/+$'), '').toLowerCase();
    ServerHistoryEntry? selected;
    for (final e in entries) {
      if (norm(e.host) == norm(currentHost)) {
        selected = e;
        break;
      }
    }
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 12),
      decoration: BoxDecoration(
        color: AppColors.bgSoft,
        border: Border.all(color: AppColors.line),
        borderRadius: BorderRadius.circular(10),
      ),
      child: DropdownButtonHideUnderline(
        child: DropdownButton<ServerHistoryEntry>(
          value: selected,
          isExpanded: true,
          dropdownColor: AppColors.panel,
          icon: const Icon(Icons.history, color: AppColors.faint, size: 18),
          hint: Text(
            t('selectFromHistory'),
            style: const TextStyle(color: AppColors.faint, fontSize: 14),
          ),
          style: const TextStyle(color: AppColors.text, fontSize: 14),
          items: entries
              .map(
                (e) => DropdownMenuItem<ServerHistoryEntry>(
                  value: e,
                  child: Text(
                    e.token.isEmpty
                        ? e.host
                        : '${e.host}  ·  ${t('tokenSaved')}',
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(color: AppColors.text, fontSize: 14),
                  ),
                ),
              )
              .toList(),
          onChanged: (e) {
            if (e != null) onSelected(e);
          },
        ),
      ),
    );
  }
}

class _Input extends StatelessWidget {
  final TextEditingController controller;
  final String hint;
  final bool obscure;
  final TextInputType? keyboardType;
  const _Input({
    required this.controller,
    required this.hint,
    this.obscure = false,
    this.keyboardType,
  });

  @override
  Widget build(BuildContext context) {
    return TextField(
      controller: controller,
      obscureText: obscure,
      keyboardType: keyboardType,
      autocorrect: false,
      style: const TextStyle(color: AppColors.text, fontSize: 14),
      decoration: InputDecoration(
        hintText: hint,
        hintStyle: const TextStyle(color: AppColors.faint),
        filled: true,
        fillColor: AppColors.bgSoft,
        border: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: const BorderSide(color: AppColors.line),
        ),
        enabledBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: const BorderSide(color: AppColors.line),
        ),
        focusedBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(10),
          borderSide: const BorderSide(color: AppColors.accent),
        ),
        contentPadding: const EdgeInsets.symmetric(
          horizontal: 12,
          vertical: 12,
        ),
      ),
    );
  }
}
