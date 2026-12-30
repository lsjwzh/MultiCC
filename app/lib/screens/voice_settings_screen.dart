import 'package:flutter/material.dart';
import '../widgets/named_back_button.dart';
import '../i18n.dart';

import '../services/manage_service.dart';
import '../services/settings_service.dart';
import '../theme.dart';
import '../widgets/voice_setup_panel.dart';

/// 管理服务器听写、离线模型和播报引擎。凭据只在网页上编辑。
class VoiceSettingsScreen extends StatefulWidget {
  final SettingsService settings;
  final ManageService? manage;
  const VoiceSettingsScreen({super.key, required this.settings, this.manage});

  @override
  State<VoiceSettingsScreen> createState() => _VoiceSettingsScreenState();
}

class _VoiceSettingsScreenState extends State<VoiceSettingsScreen> {
  late final ManageService _manage =
      widget.manage ?? ManageService(settings: widget.settings);

  Map<String, dynamic>? _cfg;
  String _auxModel = '—';
  bool _saving = false;
  final _choices = <String, String>{};
  bool _loading = true;
  String? _error;

  @override
  void initState() {
    super.initState();
    _refresh();
  }

  Future<void> _loadAux() async {
    try {
      final aux = await _manage.fetchAuxConfig();
      if (mounted) setState(() => _auxModel = aux['model']?.toString() ?? '—');
    } catch (_) {
      if (mounted) setState(() => _auxModel = t('voiceUnknown'));
    }
  }

  Future<void> _refresh() async {
    _loadAux();
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final c = await _manage.fetchVoiceSettings();
      if (!mounted) return;
      setState(() {
        _cfg = c;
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

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        leading: const NamedBackButton(),
        leadingWidth: 110,
        title: const Text('语音设置'),
        actions: [
          IconButton(
            icon: const Icon(Icons.refresh),
            onPressed: _loading ? null : _refresh,
            tooltip: '刷新',
          ),
        ],
      ),
      body: _loading
          ? const Center(child: CircularProgressIndicator())
          : _error != null
          ? _ErrorView(error: _error!, onRetry: _refresh)
          : _cfg == null
          ? const _EmptyView()
          : RefreshIndicator(
              onRefresh: _refresh,
              child: ListView(
                padding: const EdgeInsets.all(12),
                children: [
                  _asrCard(),
                  const SizedBox(height: 12),
                  VoiceSetupPanel(
                    manage: _manage,
                    localOnly: true,
                    initial: _local['download'] == null
                        ? null
                        : {'download': _local['download']},
                    onModelChanged: _refresh,
                  ),
                  const SizedBox(height: 12),
                  _section(
                    title: t('airVoiceRefineTitle'),
                    icon: Icons.auto_fix_high,
                    children: [
                      _row(t('voiceAuxModel'), _auxModel),
                      _Hint(t('airVoiceRefineDesc')),
                    ],
                  ),
                  const SizedBox(height: 12),
                  _ttsCard(),
                  const SizedBox(height: 12),
                  _callCard(),
                  ExpansionTile(
                    title: Text(t('voiceAdvanced')),
                    children: [_whisperCard(), _openrouterCard()],
                  ),
                  _Hint(t('voiceConfigKeys')),
                ],
              ),
            ),
    );
  }

  Map get _local => _cfg?['asr']?['status']?['local'] as Map? ?? const {};

  Future<void> _save(String section, String value) async {
    setState(() => _saving = true);
    try {
      await _manage.saveVoiceProvider(
        playback: section == 'tts',
        provider: value,
      );
      if (!mounted) return;
      _choices.remove(section);
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(SnackBar(content: Text(t('saved'))));
      await _refresh();
    } catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text(t('saveFailed', {'error': '$e'}))),
        );
      }
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  Widget _picker(
    String section,
    String current,
    Map<String, String> names,
    Map status,
  ) {
    bool available(String id) => id == 'auto' || status[id]?['ready'] == true;
    final selected = _choices[section] ?? current;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Expanded(
              child: DropdownButton<String>(
                key: ValueKey('voice-$section-provider'),
                isExpanded: true,
                value: names.containsKey(selected) ? selected : null,
                items: [
                  for (final entry in names.entries)
                    DropdownMenuItem(
                      value: entry.key,
                      enabled: available(entry.key),
                      child: Text(
                        available(entry.key)
                            ? entry.value
                            : "${entry.value} · ${t('voiceNotReady')}",
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                ],
                onChanged: _saving
                    ? null
                    : (v) {
                        if (v != null) setState(() => _choices[section] = v);
                      },
              ),
            ),
            const SizedBox(width: 8),
            FilledButton(
              key: ValueKey('voice-$section-save'),
              onPressed: _saving || selected == current || !available(selected)
                  ? null
                  : () => _save(section, selected),
              child: Text(t('save')),
            ),
          ],
        ),
        _Hint(t('voiceEngineSaveHint')),
      ],
    );
  }

  Widget _callCard() {
    final qwen = _cfg!['qwenAudio'] as Map? ?? const {};
    return _section(
      title: t('airVoiceQwenTitle'),
      icon: Icons.call_outlined,
      children: [
        _Hint(t('airVoiceQwenDesc')),
        _row(t('airVoiceFieldModel'), qwen['model']?.toString() ?? '—'),
        _row(t('voiceTtsVoice'), qwen['voice']?.toString() ?? '—'),
        _row('API Key', qwen['hasApiKey'] == true ? '已配置' : '未配置'),
      ],
    );
  }

  Widget _asrCard() {
    final asr = (_cfg!['asr'] as Map?) ?? {};
    final configured = (asr['provider'] ?? 'auto').toString();
    final statusMap = (asr['status'] as Map?) ?? const {};
    final provider = configured == 'auto' || configured == ''
        ? statusMap['default']
        : configured;
    final ready = (statusMap[provider] as Map?)?['ready'] == true;
    final names = {
      'auto': t('airVoiceAsrProviderAuto'),
      'local': t('airVoiceLocalTitle'),
      'openai': 'OpenAI Realtime',
      'codex': 'Codex',
      'volcano': '火山引擎',
      'funasr': 'FunASR',
      'whisper': 'Whisper',
    };
    final local = _local;
    String flag(String key, String yes, String no) => t(
      local[key] == true
          ? yes
          : local[key] == false
          ? no
          : 'voiceUnknown',
    );
    final library =
        local['libraryFound'] == true && local['sherpaVersion'] != null
        ? local['sherpaVersion'].toString()
        : flag('libraryFound', 'voiceFound', 'voiceMissing');
    final codexAccount = (asr['codexAccountId'] ?? '') as String;
    final codexStatus = (statusMap['codex'] as Map?) ?? const {};
    final codexAccountLabel = codexAccount.isEmpty
        ? (codexStatus['accountId'] == 'global'
              ? '跟随当前 Codex 官方账号（本机 CLI 登录）'
              : '跟随当前 Codex 官方账号${codexStatus['accountId'] is String && (codexStatus['accountId'] as String).isNotEmpty ? '（${codexStatus['accountId']}）' : ''}')
        : codexAccount == 'global'
        ? '本机 Codex CLI 登录账号'
        : codexAccount.startsWith('provider:')
        ? 'Codex 线路 ${codexAccount.substring('provider:'.length)}'
        : codexAccount;
    return _section(
      title: t('airVoiceAsrTitle'),
      icon: Icons.mic_outlined,
      children: [
        _row('当前引擎', names[provider] ?? '暂无可用引擎'),
        if (configured == 'auto') _row('选择方式', '自动（优先 Codex，其次本地）'),
        _row(
          '状态',
          ready ? '已就绪' : '未就绪',
          valueColor: ready ? AppColors.accent : AppColors.danger,
        ),
        _picker(
          'asr',
          configured.isEmpty ? 'auto' : configured,
          names,
          statusMap,
        ),
        const Divider(),
        _row(t('voiceRuntime'), 'sherpa-onnx · $library'),
        _row(
          t('voiceLocalModel'),
          voiceModelLabel(
            (local['activeModel'] ?? local['model'] ?? '—').toString(),
          ),
        ),
        _row(
          t('voiceWeights'),
          flag('modelsPresent', 'voiceInstalled', 'voiceNotInstalled'),
        ),
        _row(
          t('voiceLoadingState'),
          flag('loaded', 'voiceLoaded', 'voiceNotLoaded'),
        ),
        if (local['reason'] != null) _Hint(local['reason'].toString()),
        _Hint(t('voiceRuntimeHint')),
        if (provider == 'codex') _row('Codex 账号', codexAccountLabel),
        if (provider == 'openai') ...[
          _row('URL', (asr['openaiUrl'] ?? '') as String),
          _row('模型', (asr['openaiModel'] ?? '') as String),
          _row(
            'API Key',
            asr['hasOpenaiKey'] == true ? '已配置' : '未配置',
            valueColor: asr['hasOpenaiKey'] == true
                ? AppColors.accent
                : AppColors.muted,
          ),
        ] else if (provider == 'volcano') ...[
          _row('URL', (asr['volcUrl'] ?? '') as String),
          _row('Resource ID', (asr['volcResourceId'] ?? '') as String),
          _row('App ID', asr['hasVolcAppId'] == true ? '已配置' : '未配置'),
          _row('Token', asr['hasVolcToken'] == true ? '已配置' : '未配置'),
        ] else if (provider == 'funasr') ...[
          _row('URL', (asr['funasrUrl'] ?? '') as String),
          _row('Mode', (asr['funasrMode'] ?? '') as String),
        ],
      ],
    );
  }

  Widget _ttsCard() {
    final tts = (_cfg!['tts'] as Map?) ?? {};
    final provider = (tts['provider'] ?? '') as String;
    final status = tts['status'];
    final ready = status is Map
        ? ((status[provider] as Map?)?['ready'] == true)
        : status == 'ready' || status == 'ok' || status == 'running';
    return _section(
      title: t('voiceTtsTitle'),
      icon: Icons.volume_up_outlined,
      children: [
        _Hint(t('voiceTtsDesc')),
        _row(t('voiceTtsEngine'), provider.isEmpty ? '未设置' : provider),
        if (status is Map)
          _picker('tts', provider, {
            'edge': 'Edge TTS',
            'openai': 'OpenAI',
            'volcano': t('airVoiceAsrNameVolcano'),
          }, status),
        _row(
          '状态',
          ready ? '已就绪' : '未就绪',
          valueColor: ready ? AppColors.accent : AppColors.muted,
        ),
        if (provider == 'edge') ...[
          _row(t('voiceTtsVoice'), (tts['edgeVoice'] ?? '') as String),
        ] else if (provider == 'openai') ...[
          _row(t('voiceTtsVoice'), (tts['openaiVoice'] ?? '') as String),
          _row(
            'API Key',
            tts['hasOpenaiKey'] == true ? '已配置' : '未配置',
            valueColor: tts['hasOpenaiKey'] == true
                ? AppColors.accent
                : AppColors.muted,
          ),
        ] else if (provider == 'volcano') ...[
          _row(t('voiceTtsVoice'), (tts['volcanoVoice'] ?? '') as String),
          _row('App ID', tts['hasVolcanoAppId'] == true ? '已配置' : '未配置'),
          _row('Token', tts['hasVolcanoToken'] == true ? '已配置' : '未配置'),
        ],
      ],
    );
  }

  Widget _whisperCard() {
    return _section(
      title: t('airVoiceWhisperTitle'),
      icon: Icons.graphic_eq_outlined,
      children: [
        _Hint(t('airVoiceWhisperDesc')),
        _row('Base URL', (_cfg!['whisperBaseUrl'] ?? '') as String),
        _row('模型', (_cfg!['whisperModel'] ?? '') as String),
        _row(
          'API Key',
          _cfg!['hasWhisperKey'] == true ? '已配置' : '未配置',
          valueColor: _cfg!['hasWhisperKey'] == true
              ? AppColors.accent
              : AppColors.muted,
        ),
        _row('语言', (_cfg!['whisperLanguage'] ?? '') as String),
        if ((_cfg!['whisperPrompt'] as String?)?.isNotEmpty == true)
          _row('Prompt', _cfg!['whisperPrompt'] as String),
      ],
    );
  }

  Widget _openrouterCard() {
    return _section(
      title: t('airVoiceOpenrouterTitle'),
      icon: Icons.cloud_outlined,
      children: [
        _Hint(t('airVoiceOpenrouterDesc')),
        _row('Base URL', (_cfg!['baseUrl'] ?? '') as String),
        _row('模型', (_cfg!['model'] ?? '') as String),
        _row(
          'API Key',
          _cfg!['hasKey'] == true ? '已配置' : '未配置',
          valueColor: _cfg!['hasKey'] == true
              ? AppColors.accent
              : AppColors.muted,
        ),
      ],
    );
  }

  Widget _section({
    required String title,
    required IconData icon,
    required List<Widget> children,
  }) {
    return Container(
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: AppColors.panel,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: AppColors.line),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(icon, size: 18, color: AppColors.blue),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  title,
                  style: const TextStyle(
                    color: AppColors.textBright,
                    fontSize: 14,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(height: 10),
          ...children,
        ],
      ),
    );
  }

  Widget _row(String label, String value, {Color? valueColor}) => Padding(
    padding: const EdgeInsets.only(bottom: 5),
    child: Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        SizedBox(
          width: 90,
          child: Text(
            label,
            style: const TextStyle(color: AppColors.muted, fontSize: 13),
          ),
        ),
        const SizedBox(width: 8),
        Expanded(
          child: Text(
            value,
            style: TextStyle(color: valueColor ?? AppColors.text, fontSize: 13),
            maxLines: 3,
            overflow: TextOverflow.ellipsis,
          ),
        ),
      ],
    ),
  );
}

class _EmptyView extends StatelessWidget {
  const _EmptyView();
  @override
  Widget build(BuildContext context) => const Center(
    child: Padding(
      padding: EdgeInsets.all(24),
      child: Text(
        '暂无语音配置',
        style: TextStyle(color: AppColors.muted, fontSize: 13),
      ),
    ),
  );
}

class _Hint extends StatelessWidget {
  final String text;
  const _Hint(this.text);
  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.symmetric(vertical: 4),
    child: Text(
      text,
      textAlign: TextAlign.center,
      style: const TextStyle(color: AppColors.muted, fontSize: 11),
    ),
  );
}

class _ErrorView extends StatelessWidget {
  final String error;
  final VoidCallback onRetry;
  const _ErrorView({required this.error, required this.onRetry});
  @override
  Widget build(BuildContext context) => Center(
    child: Padding(
      padding: const EdgeInsets.all(24),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          const Icon(Icons.error_outline, color: AppColors.danger, size: 40),
          const SizedBox(height: 12),
          Text(
            '加载失败：$error',
            textAlign: TextAlign.center,
            style: const TextStyle(color: AppColors.muted, fontSize: 13),
          ),
          const SizedBox(height: 16),
          FilledButton.icon(
            onPressed: onRetry,
            icon: const Icon(Icons.refresh, size: 18),
            label: const Text('重试'),
          ),
        ],
      ),
    ),
  );
}
