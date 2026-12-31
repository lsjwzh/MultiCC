import 'dart:async';

import 'package:flutter/material.dart';

import '../services/skydive_service.dart';

class SkydiveOnboardingSheet extends StatefulWidget {
  const SkydiveOnboardingSheet({
    super.key,
    required this.service,
    this.onStarted,
  });

  final SkydiveService service;
  final VoidCallback? onStarted;

  static Future<void> show(
    BuildContext context, {
    required SkydiveService service,
    VoidCallback? onStarted,
  }) => showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    backgroundColor: Colors.transparent,
    builder: (_) =>
        SkydiveOnboardingSheet(service: service, onStarted: onStarted),
  );

  @override
  State<SkydiveOnboardingSheet> createState() => _SkydiveOnboardingSheetState();
}

class _SkydiveOnboardingSheetState extends State<SkydiveOnboardingSheet> {
  int _step = 0;
  bool _loading = true;
  bool _probing = false;
  bool _saving = false;
  bool _guardConfirm = true;
  bool _guardTakeover = true;
  bool _guardIdle = true;
  String? _error;
  String _provider = 'dashscope';
  String? _reuseId;
  final _appId = TextEditingController();
  final _key = TextEditingController();

  SkydiveReadiness? get _readiness => widget.service.readinessData;

  Map<String, dynamic>? _typedSecrets() {
    final secret = _key.text.trim();
    final appId = _appId.text.trim();
    if (secret.isEmpty && appId.isEmpty) return null;
    return <String, dynamic>{
      if (_provider == 'dashscope' && secret.isNotEmpty)
        'dashscopeApiKey': secret,
      if (_provider == 'volcengine' && appId.isNotEmpty) 'volcAppId': appId,
      if (_provider == 'volcengine' && secret.isNotEmpty)
        'volcAccessKey': secret,
    };
  }

  @override
  void initState() {
    super.initState();
    unawaited(_load());
  }

  Future<void> _load() async {
    try {
      await widget.service.fetchReadiness();
    } catch (e) {
      _error = '无法读取共驾状态，请确认服务已更新（$e）';
    }
    if (mounted) setState(() => _loading = false);
  }

  Future<void> _probe() async {
    setState(() {
      _probing = true;
      _error = null;
    });
    try {
      final res = await widget.service.probe(
        provider: _provider,
        secrets: _typedSecrets(),
        reuseCredentialId: _reuseId,
      );
      if (!res.ok) {
        _error = res.message.isNotEmpty ? res.message : '连接失败';
      }
    } catch (e) {
      _error = '探测失败：$e';
    }
    if (mounted) setState(() => _probing = false);
  }

  Future<void> _saveAndNext() async {
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      await widget.service.updateConfig(
        {'omniProvider': _provider},
        secrets: _typedSecrets(),
        reuseCredentialId: _reuseId,
      );
      if (mounted) setState(() => _step = 2);
    } catch (e) {
      _error = '保存失败：$e';
    }
    if (mounted) setState(() => _saving = false);
  }

  Future<void> _start() async {
    setState(() => _saving = true);
    try {
      await widget.service.updateConfig({
        'idleDisconnectSec': _guardIdle ? 45 : 0,
        'confirmHighRisk': _guardConfirm,
      });
      await widget.service.connect();
      if (mounted) {
        Navigator.of(context).pop();
        widget.onStarted?.call();
      }
    } catch (e) {
      if (mounted) setState(() => _error = '启动失败：$e');
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  @override
  void dispose() {
    _appId.dispose();
    _key.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return SafeArea(
      child: Material(
        color: const Color(0xff101722),
        borderRadius: const BorderRadius.vertical(top: Radius.circular(24)),
        child: Padding(
          padding: EdgeInsets.fromLTRB(
            20,
            14,
            20,
            20 + MediaQuery.viewInsetsOf(context).bottom,
          ),
          child: _loading
              ? const SizedBox(
                  height: 260,
                  child: Center(child: CircularProgressIndicator()),
                )
              : ConstrainedBox(
                  constraints: const BoxConstraints(maxHeight: 620),
                  child: SingleChildScrollView(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Row(
                          children: [
                            const Text('🎙️', style: TextStyle(fontSize: 25)),
                            const SizedBox(width: 8),
                            Text(
                              'Skydive 实时共驾',
                              style: theme.textTheme.titleLarge?.copyWith(
                                color: Colors.white,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                            const Spacer(),
                            Text(
                              '${_step + 1}/3',
                              style: const TextStyle(color: Colors.white54),
                            ),
                          ],
                        ),
                        const SizedBox(height: 18),
                        if (_step == 0) _buildAgentStep(),
                        if (_step == 1) _buildModelStep(),
                        if (_step == 2) _buildGuardStep(),
                        if (_error != null) ...[
                          const SizedBox(height: 12),
                          Text(
                            _error!,
                            style: const TextStyle(color: Colors.orangeAccent),
                          ),
                        ],
                      ],
                    ),
                  ),
                ),
        ),
      ),
    );
  }

  Widget _buildAgentStep() {
    final agent = _readiness?.agent ?? const <String, dynamic>{};
    const checks = <(String, String)>[
      ('installed', 'Agent 已安装'),
      ('running', 'Agent 正在运行'),
      ('accessibility', '辅助功能权限'),
      ('screenRecording', '屏幕录制权限'),
      ('ocr', '原生中文 OCR'),
      ('frameTap', '画面取帧通道'),
      ('lidGuard', '合盖保护'),
      ('unlockPassword', '自动解锁凭据'),
    ];
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const Text(
          '先确认本机桌面引擎可远程控制当前电脑。',
          style: TextStyle(color: Colors.white70),
        ),
        const SizedBox(height: 12),
        ...checks.map((item) => _checkRow(item.$2, agent[item.$1] == true)),
        const SizedBox(height: 16),
        if ((_readiness?.missing ?? const <String>[]).isNotEmpty)
          const Text(
            '缺少权限时，请在 macOS 系统设置的「隐私与安全性」中打开 MultiCC Agent 的辅助功能和屏幕录制权限。',
            style: TextStyle(color: Colors.orangeAccent, fontSize: 12),
          ),
        const SizedBox(height: 16),
        FilledButton(
          onPressed: () => setState(() => _step = 1),
          child: const Text('下一步，选择实时模型'),
        ),
      ],
    );
  }

  Widget _buildModelStep() {
    final credentials = _readiness?.reusableCredentials ?? const [];
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const Text(
          '选择实时语音路线，并把密钥安全保存到服务端。',
          style: TextStyle(color: Colors.white70),
        ),
        if (credentials.isNotEmpty) ...[
          const SizedBox(height: 12),
          OutlinedButton.icon(
            onPressed: () =>
                setState(() => _reuseId = credentials.first['id']?.toString()),
            icon: const Icon(Icons.auto_awesome),
            label: Text(_reuseId == null ? '✨ 检测到已有密钥，一键复用' : '已选择已有密钥'),
          ),
        ],
        const SizedBox(height: 12),
        _providerCard(
          'dashscope',
          '阿里百炼千问 Omni',
          '推荐 · 1 个 Key 全通',
          Icons.cloud_outlined,
        ),
        _providerCard(
          'volcengine',
          '火山引擎豆包 Seed-Realtime',
          '极致打断 · 可选 UI-TARS',
          Icons.bolt_outlined,
        ),
        const SizedBox(height: 8),
        if (_provider == 'volcengine') ...[
          TextField(
            controller: _appId,
            decoration: const InputDecoration(
              labelText: 'Volcengine App ID',
              hintText: '输入火山实时语音 App ID',
            ),
          ),
          const SizedBox(height: 8),
        ],
        TextField(
          controller: _key,
          obscureText: true,
          decoration: InputDecoration(
            labelText: _provider == 'dashscope'
                ? 'DashScope API Key'
                : 'Volcengine Access Key',
            hintText: _reuseId == null ? '输入后保存到 FileVault' : '复用密钥时可留空',
          ),
        ),
        const SizedBox(height: 10),
        OutlinedButton.icon(
          onPressed: _probing ? null : _probe,
          icon: _probing
              ? const SizedBox(
                  width: 16,
                  height: 16,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              : const Icon(Icons.network_check),
          label: Text(
            widget.service.lastProbe?.ok == true
                ? '连通成功 · ${widget.service.lastProbe!.latencyMs ?? '-'}ms'
                : '连通性探测',
          ),
        ),
        const SizedBox(height: 12),
        FilledButton(
          onPressed: _saving ? null : _saveAndNext,
          child: const Text('保存并继续'),
        ),
      ],
    );
  }

  Widget _providerCard(
    String id,
    String title,
    String subtitle,
    IconData icon,
  ) {
    final selected = _provider == id;
    return Card(
      color: selected ? const Color(0xff173d5c) : const Color(0xff182231),
      child: ListTile(
        leading: Icon(
          icon,
          color: selected ? Colors.lightBlueAccent : Colors.white60,
        ),
        title: Text(title, style: const TextStyle(color: Colors.white)),
        subtitle: Text(subtitle, style: const TextStyle(color: Colors.white60)),
        trailing: Radio<String>(
          value: id,
          groupValue: _provider,
          onChanged: (v) => setState(() => _provider = v!),
        ),
        onTap: () => setState(() => _provider = id),
      ),
    );
  }

  Widget _buildGuardStep() => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      const Text('最后确认省钱和安全护栏。', style: TextStyle(color: Colors.white70)),
      const SizedBox(height: 12),
      ListenableBuilder(
        listenable: widget.service,
        builder: (_, __) => Column(
          children: [
            LinearProgressIndicator(
              value: widget.service.level.clamp(0.0, 1.0),
            ),
            const SizedBox(height: 4),
            Text(
              '麦克风电平 ${(widget.service.level * 100).round()}%',
              style: const TextStyle(color: Colors.white54),
            ),
          ],
        ),
      ),
      SwitchListTile(
        title: const Text('45 秒静默自动断连，避免持续计费'),
        value: _guardIdle,
        onChanged: (v) => setState(() => _guardIdle = v),
      ),
      SwitchListTile(
        title: const Text('高危动作使用橙框和口头确认'),
        value: _guardConfirm,
        onChanged: (v) => setState(() => _guardConfirm = v),
      ),
      SwitchListTile(
        title: const Text('手机触屏一键抢占麦克风'),
        value: _guardTakeover,
        onChanged: (v) => setState(() => _guardTakeover = v),
      ),
      const SizedBox(height: 8),
      FilledButton.icon(
        onPressed: _saving ? null : _start,
        icon: const Icon(Icons.mic),
        label: const Text('开始语音共驾'),
      ),
    ],
  );

  Widget _checkRow(String label, bool ok) => ListTile(
    dense: true,
    contentPadding: EdgeInsets.zero,
    leading: Icon(
      ok ? Icons.check_circle : Icons.error_outline,
      color: ok ? Colors.greenAccent : Colors.orangeAccent,
    ),
    title: Text(label, style: const TextStyle(color: Colors.white)),
  );
}
