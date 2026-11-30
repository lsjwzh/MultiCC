import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:url_launcher/url_launcher.dart';

import '../i18n.dart';
import '../services/agy_accounts_service.dart';
import '../theme.dart';

/// 反重力（agy）网页授权登录：和 Claude/Codex 一样，把整条 Google 授权链接
/// 交给持有账号的浏览器，再把浏览器最终停下的地址粘回来，由服务端完成换取。
/// 成功后 pop `true`。
class AgySigninDialog extends StatefulWidget {
  const AgySigninDialog({
    super.key,
    required this.accounts,
    required this.accountId,
    required this.oauthUrl,
    required this.name,
  });

  final AgyAccountsService accounts;
  final String accountId;
  final String oauthUrl;
  final String name;

  @override
  State<AgySigninDialog> createState() => _AgySigninDialogState();
}

class _AgySigninDialogState extends State<AgySigninDialog> {
  final _callback = TextEditingController();
  Timer? _poll;
  bool _submitting = false;
  bool _done = false;
  String _phase = '';
  String _error = '';

  bool get _locked => _submitting || _done;

  @override
  void initState() {
    super.initState();
    _phase = t('airOfficialAcctSigninWaiting');
    _callback.addListener(() => setState(() {}));
    _poll = Timer.periodic(const Duration(seconds: 2), (_) => _check());
  }

  @override
  void dispose() {
    _poll?.cancel();
    _callback.dispose();
    super.dispose();
  }

  Future<void> _check() async {
    try {
      final s = await widget.accounts.remoteLoginStatus(widget.accountId);
      if (!mounted || _done) return;
      final state = s['state']?.toString();
      if (state == 'complete') {
        _finish(s['email']?.toString() ?? '');
      } else if (state == 'error') {
        _poll?.cancel();
        setState(() {
          _submitting = false;
          _phase = '';
          _error = s['error']?.toString() ?? t('airOfficialAcctSigninFailed');
        });
      }
    } catch (_) {
      // transient — keep polling
    }
  }

  void _finish(String email) {
    _poll?.cancel();
    setState(() {
      _done = true;
      _submitting = false;
      _error = '';
      _phase = email.isEmpty
          ? t('airOfficialAcctAgyLoginDone')
          : t('airOfficialAcctAgyLoginDoneEmail', {'email': email});
    });
    Future.delayed(const Duration(milliseconds: 1200), () {
      if (mounted) Navigator.of(context).pop(true);
    });
  }

  Future<void> _submit() async {
    final raw = _callback.text.trim();
    if (_locked || raw.isEmpty) return;
    setState(() {
      _submitting = true;
      _error = '';
      _phase = t('airOfficialAcctSigninSubmitting');
    });
    try {
      await widget.accounts.submitRemoteLogin(widget.accountId, raw);
      if (!mounted) return;
      await _check();
      if (!mounted || _done) return;
      if (_error.isEmpty) {
        setState(() {
          _submitting = false;
          _phase = t('airOfficialAcctPasteAccepted');
        });
      }
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _submitting = false;
        _phase = t('airOfficialAcctSigninWaiting');
        _error = e.toString().replaceFirst('Exception: ', '');
      });
    }
  }

  Future<void> _copy() async {
    await Clipboard.setData(ClipboardData(text: widget.oauthUrl));
    if (!mounted) return;
    ScaffoldMessenger.of(context)
        .showSnackBar(SnackBar(content: Text(t('airOfficialAcctSigninCopied'))));
  }

  @override
  Widget build(BuildContext context) {
    const small = TextStyle(color: AppColors.muted, fontSize: 12, height: 1.5);
    return AlertDialog(
      title: Text(t('airOfficialAcctAgySigninTitle', {'name': widget.name})),
      content: SizedBox(
        width: 520,
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              if (_phase.isNotEmpty)
                Padding(
                  padding: const EdgeInsets.only(bottom: 8),
                  child: Text(_phase,
                      style: TextStyle(
                          color: _done ? AppColors.success : AppColors.warning,
                          fontSize: 12)),
                ),
              Text(t('airOfficialAcctSigninStep1'), style: small),
              const SizedBox(height: 6),
              Container(
                width: double.infinity,
                padding: const EdgeInsets.all(8),
                decoration: BoxDecoration(
                  color: AppColors.well,
                  border: Border.all(color: AppColors.line),
                  borderRadius: BorderRadius.circular(6),
                ),
                child: SelectableText(widget.oauthUrl,
                    maxLines: 3,
                    style: const TextStyle(
                        fontFamily: 'monospace',
                        fontSize: 11.5,
                        color: AppColors.text)),
              ),
              Wrap(spacing: 4, children: [
                TextButton.icon(
                  onPressed: _copy,
                  icon: const Icon(Icons.copy_rounded, size: 16),
                  label: Text(t('airOfficialAcctSigninCopy')),
                ),
                TextButton.icon(
                  onPressed: () => launchUrl(Uri.parse(widget.oauthUrl),
                      mode: LaunchMode.externalApplication),
                  icon: const Icon(Icons.open_in_new_rounded, size: 16),
                  label: Text(t('airOfficialAcctSigninOpen')),
                ),
              ]),
              const SizedBox(height: 4),
              Text(t('airOfficialAcctSigninStep2'), style: small),
              const SizedBox(height: 8),
              TextField(
                controller: _callback,
                enabled: !_locked,
                autocorrect: false,
                enableSuggestions: false,
                style: const TextStyle(fontSize: 13),
                decoration: InputDecoration(
                  labelText: t('airOfficialAcctSigninCallbackLabel'),
                  hintText: t('airOfficialAcctPastePlaceholder'),
                  errorText: _error.isEmpty ? null : _error,
                  errorMaxLines: 4,
                ),
                onSubmitted: (_) => _submit(),
              ),
            ],
          ),
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(_done),
          child: Text(_done
              ? t('airOfficialAcctSigninClose')
              : t('airOfficialAcctSigninLater')),
        ),
        FilledButton(
          onPressed: _locked || _callback.text.trim().isEmpty ? null : _submit,
          child: Text(t('airOfficialAcctPasteAction')),
        ),
      ],
    );
  }
}
