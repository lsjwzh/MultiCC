import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:url_launcher/url_launcher.dart';

import '../../i18n.dart';
import '../../services/session_service.dart';
import '../../theme.dart';

/// Guided bottom sheet shown when a directory push fails (auth required, remote
/// ahead, permission denied, missing remote, SSH key issue, etc.) so beginners
/// on mobile/desktop can resolve it in-place for ANY Git host (GitHub, GitLab,
/// Gitee, Bitbucket, Codeup, CNB, self-hosted).
Future<bool> showAirGitPushSheet(
  BuildContext context, {
  required String dirId,
  required String dirName,
  required SessionService service,
  required Map<String, dynamic> initialResult,
}) async {
  final pushed = await showModalBottomSheet<bool>(
    context: context,
    isScrollControlled: true,
    backgroundColor: AppColors.panel,
    shape: const RoundedRectangleBorder(
      borderRadius: BorderRadius.vertical(top: Radius.circular(20)),
    ),
    builder: (ctx) => _AirGitPushSheet(
      dirId: dirId,
      dirName: dirName,
      service: service,
      initialResult: initialResult,
    ),
  );
  return pushed == true;
}

class _AirGitPushSheet extends StatefulWidget {
  const _AirGitPushSheet({
    required this.dirId,
    required this.dirName,
    required this.service,
    required this.initialResult,
  });

  final String dirId;
  final String dirName;
  final SessionService service;
  final Map<String, dynamic> initialResult;

  @override
  State<_AirGitPushSheet> createState() => _AirGitPushSheetState();
}

class _AirGitPushSheetState extends State<_AirGitPushSheet> {
  late Map<String, dynamic> _result = Map<String, dynamic>.from(
    widget.initialResult,
  );
  bool _busy = false;
  bool _showDetails = false;
  String? _statusMsg;

  late final TextEditingController _originCtrl = TextEditingController();
  late final TextEditingController _userCtrl = TextEditingController();
  late final TextEditingController _tokenCtrl = TextEditingController();
  late final TextEditingController _remoteUrlCtrl = TextEditingController();

  Timer? _pollTimer;
  String? _deviceCode;
  String? _userCode;
  String? _verificationUri;

  Map<String, dynamic>? get _remote {
    final r = _result['remote'];
    return r is Map ? r.cast<String, dynamic>() : null;
  }

  String get _code {
    final c = (_result['code'] ?? '').toString();
    if (c.isNotEmpty && c != 'invalid') return c;
    final err = (_result['error'] ?? '').toString();
    if (err.contains('未设置 remote')) return 'git_no_remote';
    return 'git_unknown';
  }

  String get _rawError =>
      (_result['rawError'] ?? _result['error'] ?? '').toString();

  @override
  void initState() {
    super.initState();
    _syncControllersFromRemote();
  }

  void _syncControllersFromRemote() {
    final r = _remote;
    if (r == null) return;
    if (_originCtrl.text.isEmpty) {
      _originCtrl.text = (r['originKey'] ?? r['url'] ?? '').toString();
    }
    if (_userCtrl.text.isEmpty) {
      _userCtrl.text =
          (r['savedUsername'] ??
                  r['urlUsername'] ??
                  r['defaultUsername'] ??
                  '')
              .toString();
    }
    if (_remoteUrlCtrl.text.isEmpty) {
      _remoteUrlCtrl.text = (r['url'] ?? '').toString();
    }
  }

  @override
  void dispose() {
    _pollTimer?.cancel();
    _originCtrl.dispose();
    _userCtrl.dispose();
    _tokenCtrl.dispose();
    _remoteUrlCtrl.dispose();
    super.dispose();
  }

  Future<void> _retryPush() async {
    setState(() {
      _busy = true;
      _statusMsg = null;
    });
    try {
      final next = await widget.service.pushDirectory(widget.dirId);
      if (!mounted) return;
      if (next['ok'] != false) {
        Navigator.of(context).pop(true);
        return;
      }
      setState(() {
        _result = next;
        _busy = false;
      });
      _syncControllersFromRemote();
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _busy = false;
        _statusMsg = '$e';
      });
    }
  }

  Future<void> _saveCredentialAndRetry() async {
    final r = _remote;
    final origin = _originCtrl.text.trim();
    final user = _userCtrl.text.trim();
    final token = _tokenCtrl.text.trim();
    final requiresUser = r?['requiresUsername'] == true;
    if (origin.isEmpty) {
      setState(() => _statusMsg = t('airGitCredHostRequired'));
      return;
    }
    if (requiresUser && user.isEmpty) {
      setState(
        () => _statusMsg = t('airGitCredUserMissing', {
          'provider': (r?['providerLabel'] ?? 'Git').toString(),
        }),
      );
      return;
    }
    if (token.isEmpty) {
      setState(() => _statusMsg = t('airGitCredTokenMissing'));
      return;
    }
    setState(() {
      _busy = true;
      _statusMsg = null;
    });
    final saved = await widget.service.saveGitCredential(
      originKey: origin,
      username: user,
      token: token,
      note: (r?['providerLabel'] ?? '').toString(),
    );
    if (!mounted) return;
    if (saved['ok'] == false) {
      setState(() {
        _busy = false;
        _statusMsg = (saved['error'] ?? '').toString();
      });
      return;
    }
    _tokenCtrl.clear();
    await _retryPush();
  }

  Future<void> _switchSshToHttps() async {
    final r = _remote;
    final httpsUrl = (r?['httpsEquivalentUrl'] ?? '').toString();
    if (httpsUrl.isEmpty) return;
    setState(() {
      _busy = true;
      _statusMsg = null;
    });
    final updated = await widget.service.setDirectoryRemote(
      widget.dirId,
      httpsUrl,
      name: (r?['name'] ?? 'origin').toString(),
    );
    if (!mounted) return;
    if (updated['ok'] == false) {
      setState(() {
        _busy = false;
        _statusMsg = (updated['error'] ?? '').toString();
      });
      return;
    }
    setState(() {
      _busy = false;
      _result = {
        'ok': false,
        'code': 'git_auth_required',
        'remote': updated['remote'],
        'rawError': t('airGitSwitchedToHttpsHint'),
      };
      _originCtrl.clear();
      _userCtrl.clear();
    });
    _syncControllersFromRemote();
  }

  Future<void> _syncAndRetry() async {
    setState(() {
      _busy = true;
      _statusMsg = t('airGitSyncing');
    });
    final synced = await widget.service.syncDirectory(widget.dirId);
    if (!mounted) return;
    if (synced['ok'] == false) {
      setState(() {
        _busy = false;
        _statusMsg = null;
        _result = synced;
      });
      return;
    }
    await _retryPush();
  }

  Future<void> _bindRemoteAndRetry() async {
    final url = _remoteUrlCtrl.text.trim();
    if (url.isEmpty) {
      setState(() => _statusMsg = t('airGitRemoteUrlRequired'));
      return;
    }
    setState(() {
      _busy = true;
      _statusMsg = null;
    });
    final res = await widget.service.setDirectoryRemote(
      widget.dirId,
      url,
      name: (_remote?['name'] ?? 'origin').toString(),
    );
    if (!mounted) return;
    if (res['ok'] == false) {
      setState(() {
        _busy = false;
        _statusMsg = (res['error'] ?? '').toString();
      });
      return;
    }
    await _retryPush();
  }

  Future<void> _startGithubDeviceFlow() async {
    setState(() {
      _busy = true;
      _statusMsg = null;
    });
    final started = await widget.service.startGithubDeviceFlow();
    if (!mounted) return;
    if (started['ok'] == false) {
      setState(() {
        _busy = false;
        _statusMsg = (started['error'] ?? '').toString();
      });
      return;
    }
    final intervalSec = (started['interval'] is num)
        ? (started['interval'] as num).toInt().clamp(5, 30)
        : 5;
    setState(() {
      _busy = false;
      _deviceCode = (started['deviceCode'] ?? '').toString();
      _userCode = (started['userCode'] ?? '').toString();
      _verificationUri =
          (started['verificationUri'] ?? 'https://github.com/login/device')
              .toString();
      _statusMsg = t('airGitDeviceWaiting');
    });
    _pollTimer?.cancel();
    _pollTimer = Timer.periodic(Duration(seconds: intervalSec), (_) async {
      final code = _deviceCode;
      if (code == null || code.isEmpty || !mounted) return;
      final res = await widget.service.pollGithubDeviceFlow(code);
      if (!mounted) return;
      final status = (res['status'] ?? '').toString();
      if (status == 'authorized') {
        _pollTimer?.cancel();
        setState(() {
          _deviceCode = null;
          _userCode = null;
          _statusMsg = t('airGitDeviceAuthorized');
        });
        await _retryPush();
      } else if (status == 'expired' || status == 'denied' || status == 'error') {
        _pollTimer?.cancel();
        setState(() {
          _deviceCode = null;
          _userCode = null;
          _statusMsg = (res['error'] ?? t('airGitDeviceFailed')).toString();
        });
      }
    });
  }

  Future<void> _openUrl(String raw) async {
    final uri = Uri.tryParse(raw);
    if (uri != null) {
      await launchUrl(uri, mode: LaunchMode.externalApplication);
    }
  }

  @override
  Widget build(BuildContext context) {
    final r = _remote;
    final providerLabel = (r?['providerLabel'] ?? r?['host'] ?? 'Git')
        .toString();
    final protocol = (r?['protocol'] ?? '').toString();
    final tokenUrl = (r?['tokenUrl'] ?? '').toString();
    final supportsDeviceFlow = r?['supportsDeviceFlow'] == true;
    final httpsEquiv = (r?['httpsEquivalentUrl'] ?? '').toString();
    final code = _code;

    return Padding(
      padding: EdgeInsets.fromLTRB(
        20,
        16,
        20,
        MediaQuery.of(context).viewInsets.bottom + 24,
      ),
      child: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        widget.dirName,
                        style: const TextStyle(
                          fontSize: 12,
                          color: AppColors.muted,
                        ),
                      ),
                      const SizedBox(height: 2),
                      Text(
                        _titleForCode(code, protocol, providerLabel),
                        style: const TextStyle(
                          fontSize: 17,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ],
                  ),
                ),
                IconButton(
                  onPressed: () => Navigator.of(context).pop(false),
                  icon: const Icon(Icons.close),
                ),
              ],
            ),
            const SizedBox(height: 8),
            Text(
              _descForCode(code, protocol, providerLabel, r),
              style: const TextStyle(fontSize: 13.5, color: AppColors.muted),
            ),
            if (r != null && (r['url'] ?? '').toString().isNotEmpty) ...[
              const SizedBox(height: 10),
              Container(
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 8,
                ),
                decoration: BoxDecoration(
                  color: AppColors.bg,
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(color: AppColors.line),
                ),
                child: Text(
                  '${r['providerLabel'] ?? 'Git'} · ${r['url']}',
                  style: const TextStyle(fontSize: 12, fontFamily: 'monospace'),
                ),
              ),
            ],
            const SizedBox(height: 14),
            if (code == 'git_auth_required' && protocol == 'ssh') ...[
              if (httpsEquiv.isNotEmpty)
                FilledButton(
                  onPressed: _busy ? null : _switchSshToHttps,
                  child: Text(t('airGitSwitchToHttps')),
                ),
              const SizedBox(height: 8),
              OutlinedButton(
                onPressed: _busy ? null : _retryPush,
                child: Text(t('retry')),
              ),
            ] else if (code == 'git_auth_required' ||
                code == 'git_permission_denied') ...[
              if (supportsDeviceFlow && _userCode == null) ...[
                FilledButton.icon(
                  onPressed: _busy ? null : _startGithubDeviceFlow,
                  icon: const Icon(Icons.login, size: 18),
                  label: Text(t('airGitDeviceLoginBtn')),
                ),
                const SizedBox(height: 12),
              ],
              if (_userCode != null) ...[
                Container(
                  padding: const EdgeInsets.all(14),
                  decoration: BoxDecoration(
                    color: AppColors.bg,
                    borderRadius: BorderRadius.circular(12),
                    border: Border.all(color: AppColors.accent),
                  ),
                  child: Column(
                    children: [
                      Text(
                        _userCode!,
                        style: const TextStyle(
                          fontSize: 24,
                          fontWeight: FontWeight.w700,
                          letterSpacing: 4,
                          fontFamily: 'monospace',
                        ),
                      ),
                      const SizedBox(height: 8),
                      FilledButton(
                        onPressed: () async {
                          await Clipboard.setData(
                            ClipboardData(text: _userCode!),
                          );
                          await _openUrl(
                            _verificationUri ??
                                'https://github.com/login/device',
                          );
                        },
                        child: Text(t('airGitDeviceCopyAndOpen')),
                      ),
                    ],
                  ),
                ),
                const SizedBox(height: 12),
              ],
              if (tokenUrl.isNotEmpty)
                Align(
                  alignment: Alignment.centerLeft,
                  child: TextButton.icon(
                    onPressed: () => _openUrl(tokenUrl),
                    icon: const Icon(Icons.open_in_new, size: 16),
                    label: Text(
                      t('airGitOpenTokenPage', {'provider': providerLabel}),
                    ),
                  ),
                ),
              TextField(
                controller: _originCtrl,
                decoration: InputDecoration(
                  labelText: t('airGitCredHostLabel'),
                  hintText: 'https://git.example.com',
                ),
              ),
              const SizedBox(height: 8),
              TextField(
                controller: _userCtrl,
                decoration: InputDecoration(
                  labelText: r?['requiresUsername'] == true
                      ? t('airGitCredUserRequired')
                      : t('airGitCredUserOptional'),
                ),
              ),
              const SizedBox(height: 8),
              TextField(
                controller: _tokenCtrl,
                obscureText: true,
                decoration: InputDecoration(
                  labelText: t('airGitCredTokenLabel'),
                  hintText: t('airGitCredTokenPlaceholder'),
                ),
              ),
              const SizedBox(height: 12),
              FilledButton(
                onPressed: _busy ? null : _saveCredentialAndRetry,
                child: Text(t('airGitSaveAndRetry')),
              ),
            ] else if (code == 'git_remote_ahead') ...[
              FilledButton(
                onPressed: _busy ? null : _syncAndRetry,
                child: Text(t('airGitSyncAndRetry')),
              ),
            ] else if (code == 'git_no_remote' ||
                code == 'git_repo_not_found') ...[
              TextField(
                controller: _remoteUrlCtrl,
                decoration: InputDecoration(
                  labelText: t('airGitRemoteUrlLabel'),
                  hintText: 'https://github.com/user/repo.git',
                ),
              ),
              const SizedBox(height: 12),
              FilledButton(
                onPressed: _busy ? null : _bindRemoteAndRetry,
                child: Text(t('airGitRemoteBindSubmit')),
              ),
            ] else ...[
              FilledButton(
                onPressed: _busy ? null : _retryPush,
                child: Text(t('retry')),
              ),
            ],
            if (_statusMsg != null && _statusMsg!.isNotEmpty) ...[
              const SizedBox(height: 10),
              Text(
                _statusMsg!,
                style: const TextStyle(fontSize: 12.5, color: AppColors.danger),
              ),
            ],
            if (_rawError.isNotEmpty) ...[
              const SizedBox(height: 10),
              TextButton(
                onPressed: () => setState(() => _showDetails = !_showDetails),
                child: Text(t('airGitTechDetails')),
              ),
              if (_showDetails)
                Container(
                  padding: const EdgeInsets.all(10),
                  decoration: BoxDecoration(
                    color: AppColors.bg,
                    borderRadius: BorderRadius.circular(10),
                  ),
                  child: SelectableText(
                    _rawError,
                    style: const TextStyle(
                      fontSize: 11,
                      fontFamily: 'monospace',
                    ),
                  ),
                ),
            ],
          ],
        ),
      ),
    );
  }

  String _titleForCode(String code, String protocol, String provider) {
    if (code == 'git_auth_required') {
      return protocol == 'ssh'
          ? t('airGitErrSshTitle', {'provider': provider})
          : t('airGitErrAuthTitle', {'provider': provider});
    }
    if (code == 'git_remote_ahead') return t('airGitErrAheadTitle');
    if (code == 'git_sync_conflict') return t('airGitErrConflictTitle');
    if (code == 'git_permission_denied') {
      return t('airGitErrPermTitle', {'provider': provider});
    }
    if (code == 'git_no_remote') return t('airGitRemoteTitle');
    if (code == 'git_repo_not_found') return t('airGitErrNotFoundTitle');
    if (code == 'git_network_error') {
      return t('airGitErrNetworkTitle', {'host': provider});
    }
    return t('airGitErrGenericTitle');
  }

  String _descForCode(
    String code,
    String protocol,
    String provider,
    Map<String, dynamic>? r,
  ) {
    final host = (r?['host'] ?? provider).toString();
    if (code == 'git_auth_required') {
      return protocol == 'ssh'
          ? t('airGitErrSshDesc', {'host': host})
          : t('airGitErrAuthDesc', {'host': host});
    }
    if (code == 'git_remote_ahead') return t('airGitErrAheadDesc');
    if (code == 'git_sync_conflict') return t('airGitErrConflictDesc');
    if (code == 'git_permission_denied') {
      return t('airGitErrPermDesc', {'target': host});
    }
    if (code == 'git_no_remote') return t('airGitRemoteBindHint');
    if (code == 'git_repo_not_found') return t('airGitErrNotFoundDesc');
    if (code == 'git_network_error') return t('airGitErrNetworkDesc');
    return t('airGitErrGenericDesc');
  }
}
