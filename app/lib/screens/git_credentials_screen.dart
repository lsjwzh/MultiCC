import 'package:flutter/material.dart';
import 'package:http/http.dart' as http;
import 'package:url_launcher/url_launcher.dart';

import '../i18n.dart';
import '../services/manage_service.dart';
import '../services/settings_service.dart';
import '../theme.dart';
import '../widgets/named_back_button.dart';

/// Multi-host Git Remote Credentials settings screen (GitHub, GitLab, Gitee,
/// Bitbucket, Codeup, CNB, GitCode, and custom self-hosted Git servers).
class GitCredentialsScreen extends StatefulWidget {
  const GitCredentialsScreen({
    super.key,
    required this.settings,
    this.httpClient,
  });

  final SettingsService settings;
  final http.Client? httpClient;

  @override
  State<GitCredentialsScreen> createState() => _GitCredentialsScreenState();
}

class _GitCredentialsScreenState extends State<GitCredentialsScreen> {
  late final ManageService _manage = ManageService(
    settings: widget.settings,
    httpClient: widget.httpClient,
  );

  List<Map<String, dynamic>> _credentials = [];
  List<Map<String, dynamic>> _presets = [];
  String _selectedPreset = 'github';
  bool _loading = true;
  bool _saving = false;
  String? _error;
  String? _saveStatus;

  late final TextEditingController _originCtrl = TextEditingController();
  late final TextEditingController _userCtrl = TextEditingController();
  late final TextEditingController _tokenCtrl = TextEditingController();
  late final TextEditingController _noteCtrl = TextEditingController();

  @override
  void initState() {
    super.initState();
    _refresh();
  }

  @override
  void dispose() {
    _originCtrl.dispose();
    _userCtrl.dispose();
    _tokenCtrl.dispose();
    _noteCtrl.dispose();
    super.dispose();
  }

  Map<String, dynamic>? _currentPreset() {
    for (final p in _presets) {
      if (p['id'] == _selectedPreset) return p;
    }
    return _presets.isNotEmpty ? _presets.first : null;
  }

  void _applyPreset(String id) {
    _selectedPreset = id;
    final p = _currentPreset();
    if (p != null) {
      _originCtrl.text = (p['originKey'] ?? '').toString();
      _userCtrl.text = (p['defaultUsername'] ?? '').toString();
    }
  }

  Future<void> _refresh() async {
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final data = await _manage.fetchGitCredentials();
      if (!mounted) return;
      final creds = (data['credentials'] as List? ?? [])
          .whereType<Map>()
          .map((e) => e.cast<String, dynamic>())
          .toList();
      final presets = (data['presets'] as List? ?? [])
          .whereType<Map>()
          .map((e) => e.cast<String, dynamic>())
          .toList();
      setState(() {
        _credentials = creds;
        _presets = presets;
        _loading = false;
        if (_originCtrl.text.isEmpty && presets.isNotEmpty) {
          _applyPreset(_selectedPreset);
        }
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _error = '$e';
      });
    }
  }

  Future<void> _save() async {
    final origin = _originCtrl.text.trim();
    final user = _userCtrl.text.trim();
    final token = _tokenCtrl.text.trim();
    if (origin.isEmpty) {
      setState(() => _saveStatus = t('airGitCredHostRequired'));
      return;
    }
    if (token.isEmpty) {
      setState(() => _saveStatus = t('airGitCredTokenMissing'));
      return;
    }
    setState(() {
      _saving = true;
      _saveStatus = null;
    });
    try {
      await _manage.saveGitCredential(
        originKey: origin,
        username: user,
        token: token,
        note: _noteCtrl.text.trim(),
      );
      if (!mounted) return;
      _tokenCtrl.clear();
      setState(() {
        _saving = false;
        _saveStatus = t('airGitCredSaved', {'origin': origin});
      });
      await _refresh();
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _saveStatus = '$e';
      });
    }
  }

  Future<void> _delete(String originKey) async {
    try {
      await _manage.deleteGitCredential(originKey);
      await _refresh();
    } catch (e) {
      if (!mounted) return;
      setState(() => _saveStatus = '$e');
    }
  }

  @override
  Widget build(BuildContext context) {
    final preset = _currentPreset();
    final tokenUrl = (preset?['tokenUrl'] ?? '').toString();

    return Scaffold(
      appBar: AppBar(
        leading: const NamedBackButton(),
        title: Text(t('airAdminPanelGitAuth')),
      ),
      body: ListView(
        padding: const EdgeInsets.all(16),
        children: [
          Container(
            padding: const EdgeInsets.all(16),
            decoration: BoxDecoration(
              color: AppColors.panel,
              borderRadius: BorderRadius.circular(16),
              border: Border.all(color: AppColors.line),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Text(
                  t('airGitCredAddTitle'),
                  style: const TextStyle(
                    fontSize: 15,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 6),
                Text(
                  t('airGitCredSecurityHint'),
                  style: const TextStyle(fontSize: 12, color: AppColors.muted),
                ),
                if (_presets.isNotEmpty) ...[
                  const SizedBox(height: 12),
                  DropdownButtonFormField<String>(
                    value: _selectedPreset,
                    decoration: InputDecoration(
                      labelText: t('airGitCredPlatformLabel'),
                    ),
                    items: [
                      for (final p in _presets)
                        DropdownMenuItem<String>(
                          value: p['id'].toString(),
                          child: Text(
                            (p['host'] ?? '').toString().isNotEmpty
                                ? '${p['label']} (${p['host']})'
                                : t('airGitCredPresetCustom'),
                          ),
                        ),
                    ],
                    onChanged: (v) {
                      if (v != null) setState(() => _applyPreset(v));
                    },
                  ),
                ],
                const SizedBox(height: 10),
                TextField(
                  controller: _originCtrl,
                  decoration: InputDecoration(
                    labelText: t('airGitCredHostLabel'),
                    hintText: 'https://git.company.com',
                  ),
                ),
                const SizedBox(height: 10),
                TextField(
                  controller: _userCtrl,
                  decoration: InputDecoration(
                    labelText: t('airGitCredUserLabel'),
                  ),
                ),
                const SizedBox(height: 10),
                TextField(
                  controller: _tokenCtrl,
                  obscureText: true,
                  decoration: InputDecoration(
                    labelText: t('airGitCredTokenLabel'),
                  ),
                ),
                const SizedBox(height: 10),
                TextField(
                  controller: _noteCtrl,
                  decoration: InputDecoration(
                    labelText: t('airGitCredNoteLabel'),
                  ),
                ),
                if (tokenUrl.isNotEmpty) ...[
                  const SizedBox(height: 8),
                  Align(
                    alignment: Alignment.centerLeft,
                    child: TextButton.icon(
                      onPressed: () {
                        final uri = Uri.tryParse(tokenUrl);
                        if (uri != null) {
                          launchUrl(uri, mode: LaunchMode.externalApplication);
                        }
                      },
                      icon: const Icon(Icons.open_in_new, size: 16),
                      label: Text(
                        t('airGitOpenTokenPage', {
                          'provider': (preset?['label'] ?? 'Git').toString(),
                        }),
                      ),
                    ),
                  ),
                ],
                if (_saveStatus != null) ...[
                  const SizedBox(height: 6),
                  Text(
                    _saveStatus!,
                    style: const TextStyle(fontSize: 12.5),
                  ),
                ],
                const SizedBox(height: 12),
                FilledButton(
                  onPressed: _saving ? null : _save,
                  child: Text(t('save')),
                ),
              ],
            ),
          ),
          const SizedBox(height: 16),
          Text(
            t('airGitCredSavedTitle'),
            style: const TextStyle(fontSize: 14, fontWeight: FontWeight.w700),
          ),
          const SizedBox(height: 8),
          if (_loading)
            const Center(
              child: Padding(
                padding: EdgeInsets.all(24),
                child: CircularProgressIndicator(),
              ),
            )
          else if (_error != null)
            Text(_error!, style: const TextStyle(color: AppColors.danger))
          else if (_credentials.isEmpty)
            Text(
              t('airGitCredEmpty'),
              style: const TextStyle(color: AppColors.muted),
            )
          else
            for (final c in _credentials)
              Card(
                margin: const EdgeInsets.only(bottom: 8),
                child: ListTile(
                  leading: const Icon(Icons.lock_outline),
                  title: Text('${c['providerLabel'] ?? 'Git'} · ${c['originKey']}'),
                  subtitle: Text(
                    [
                      if ((c['accountLogin'] ?? '').toString().isNotEmpty)
                        '@${c['accountLogin']}',
                      if ((c['username'] ?? '').toString().isNotEmpty)
                        '${c['username']}',
                      if ((c['note'] ?? '').toString().isNotEmpty)
                        '${c['note']}',
                    ].join(' · '),
                  ),
                  trailing: IconButton(
                    icon: const Icon(Icons.delete_outline),
                    onPressed: () => _delete((c['originKey'] ?? '').toString()),
                  ),
                ),
              ),
        ],
      ),
    );
  }
}
