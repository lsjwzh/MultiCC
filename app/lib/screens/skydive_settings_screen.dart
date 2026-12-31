import 'dart:async';

import 'package:flutter/material.dart';

import '../services/settings_service.dart';
import '../services/skydive_service.dart';
import '../theme.dart';
import '../widgets/named_back_button.dart';

class SkydiveSettingsScreen extends StatefulWidget {
  const SkydiveSettingsScreen({
    super.key,
    required this.settings,
    this.service,
  });

  final SettingsService settings;
  final SkydiveService? service;

  @override
  State<SkydiveSettingsScreen> createState() => _SkydiveSettingsScreenState();
}

class _SkydiveSettingsScreenState extends State<SkydiveSettingsScreen> {
  late final SkydiveService _service =
      widget.service ?? SkydiveService(settings: widget.settings);
  bool _loading = true;
  bool _saving = false;
  bool _confirm = true;
  int _idle = 45;
  String _provider = 'dashscope';
  String _grounding = 'follow_omni';
  String _framePolicy = 'dirty_1fps';
  int _maxMinutes = 30;
  Map<String, dynamic> _usage = const <String, dynamic>{};

  @override
  void initState() {
    super.initState();
    unawaited(_load());
  }

  Future<void> _load() async {
    try {
      final readiness = await _service.fetchReadiness();
      final config = readiness.config;
      _usage = readiness.usage;
      _provider = config.omniProvider;
      _grounding = config.groundingMode;
      _framePolicy = config.framePolicy;
      _idle = config.idleDisconnectSec;
      _maxMinutes = config.maxContinuousMinutes;
      _confirm = config.confirmHighRisk;
    } catch (_) {}
    if (mounted) setState(() => _loading = false);
  }

  Future<void> _save() async {
    setState(() => _saving = true);
    try {
      await _service.updateConfig({
        'omniProvider': _provider,
        'groundingMode': _grounding,
        'idleDisconnectSec': _idle,
        'framePolicy': _framePolicy,
        'maxContinuousMinutes': _maxMinutes,
        'confirmHighRisk': _confirm,
      });
      if (mounted) {
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(const SnackBar(content: Text('Skydive 设置已保存')));
      }
    } catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(SnackBar(content: Text('保存失败：$e')));
      }
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  @override
  void dispose() {
    if (widget.service == null) _service.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => Scaffold(
    backgroundColor: AppColors.bg,
    appBar: AppBar(
      leading: const NamedBackButton(),
      title: const Text('Skydive 实时共驾'),
    ),
    body: _loading
        ? const Center(child: CircularProgressIndicator())
        : ListView(
            padding: const EdgeInsets.all(16),
            children: [
              _section('1. 实时前脑与音色', [
                DropdownButtonFormField<String>(
                  value: _provider,
                  decoration: const InputDecoration(labelText: 'Omni 路线'),
                  items: const [
                    DropdownMenuItem(
                      value: 'dashscope',
                      child: Text('阿里百炼千问 Omni'),
                    ),
                    DropdownMenuItem(
                      value: 'volcengine',
                      child: Text('火山豆包 Seed-Realtime'),
                    ),
                  ],
                  onChanged: (v) => setState(() => _provider = v!),
                ),
                const SizedBox(height: 8),
                const TextField(
                  decoration: InputDecoration(
                    labelText: '音色',
                    hintText: '沿用服务端默认音色',
                  ),
                ),
              ]),
              _section('2. L3 视觉定位策略', [
                DropdownButtonFormField<String>(
                  value: _grounding,
                  decoration: const InputDecoration(labelText: '定位路线'),
                  items: const [
                    DropdownMenuItem(
                      value: 'follow_omni',
                      child: Text('自动跟随 Omni'),
                    ),
                    DropdownMenuItem(
                      value: 'volc_uitars',
                      child: Text('火山 UI-TARS'),
                    ),
                    DropdownMenuItem(
                      value: 'dashscope_vl',
                      child: Text('DashScope VL'),
                    ),
                    DropdownMenuItem(
                      value: 'local_mlx',
                      child: Text('本地 MLX URL'),
                    ),
                    DropdownMenuItem(
                      value: 'local_only',
                      child: Text('仅本机 AX+OCR'),
                    ),
                  ],
                  onChanged: (v) => setState(() => _grounding = v!),
                ),
                const SizedBox(height: 8),
                const TextField(
                  decoration: InputDecoration(labelText: 'Grounding Base URL'),
                ),
              ]),
              _section('3. 省钱与流量风控', [
                DropdownButtonFormField<int>(
                  value: _idle,
                  decoration: const InputDecoration(labelText: '静默断连'),
                  items: const [
                    DropdownMenuItem(value: 30, child: Text('30 秒')),
                    DropdownMenuItem(value: 45, child: Text('45 秒')),
                    DropdownMenuItem(value: 90, child: Text('90 秒')),
                    DropdownMenuItem(value: 0, child: Text('常驻')),
                  ],
                  onChanged: (v) => setState(() => _idle = v!),
                ),
                DropdownButtonFormField<String>(
                  value: _framePolicy,
                  decoration: const InputDecoration(labelText: '推帧策略'),
                  items: const [
                    DropdownMenuItem(
                      value: 'dirty_1fps',
                      child: Text('脏区 1fps'),
                    ),
                    DropdownMenuItem(
                      value: 'dirty_2fps',
                      child: Text('脏区 2fps'),
                    ),
                    DropdownMenuItem(
                      value: 'on_speech_only',
                      child: Text('仅说话时'),
                    ),
                  ],
                  onChanged: (v) => setState(() => _framePolicy = v!),
                ),
                Slider(
                  value: _maxMinutes.toDouble(),
                  min: 5,
                  max: 120,
                  divisions: 23,
                  label: '$_maxMinutes 分钟',
                  onChanged: (v) => setState(() => _maxMinutes = v.round()),
                ),
                Text(
                  '连续时长上限 $_maxMinutes 分钟 · 超过 30 分钟提醒',
                  style: const TextStyle(color: AppColors.muted),
                ),
                const SizedBox(height: 8),
                Card(
                  child: ListTile(
                    title: const Text('累计用量'),
                    subtitle: Text(
                      '今日 ${_minutes(_usage['todaySeconds'])} 分钟 · '
                      '本月 ${_minutes(_usage['monthSeconds'])} 分钟 · '
                      '估算花费 ¥${_usage['estimatedMonthCny'] ?? '-'}',
                    ),
                  ),
                ),
              ]),
              _section('4. 安全护栏', [
                SwitchListTile(
                  title: const Text('高危动作橙框确认'),
                  value: _confirm,
                  onChanged: (v) => setState(() => _confirm = v),
                ),
                const ListTile(
                  leading: Icon(Icons.verified_user_outlined),
                  title: Text('Mac 权限与合盖自动解锁'),
                  subtitle: Text('状态由 Agent readiness 接口提供'),
                ),
              ]),
              FilledButton.icon(
                onPressed: _saving ? null : _save,
                icon: const Icon(Icons.save_outlined),
                label: const Text('保存设置'),
              ),
            ],
          ),
  );

  String _minutes(dynamic seconds) {
    final value = (seconds as num?)?.toDouble();
    return value == null ? '-' : (value / 60).toStringAsFixed(1);
  }

  Widget _section(String title, List<Widget> children) => Card(
    margin: const EdgeInsets.only(bottom: 14),
    child: Padding(
      padding: const EdgeInsets.all(14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(title, style: const TextStyle(fontWeight: FontWeight.w700)),
          const SizedBox(height: 8),
          ...children,
        ],
      ),
    ),
  );
}
