import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../services/agy_accounts_service.dart';
import '../services/manage_service.dart';
import '../services/share_code.dart';
import '../theme.dart';

const String _customBaseValue = '__custom__';

String _formatShareTimestamp(Object? raw) {
  if (raw == null) return '从未';
  DateTime? dt;
  if (raw is num) {
    final ms = raw.toInt();
    if (ms > 0) dt = DateTime.fromMillisecondsSinceEpoch(ms).toLocal();
  } else if (raw is String && raw.trim().isNotEmpty) {
    final asInt = int.tryParse(raw.trim());
    if (asInt != null && asInt > 0) {
      dt = DateTime.fromMillisecondsSinceEpoch(asInt).toLocal();
    } else {
      dt = DateTime.tryParse(raw.trim())?.toLocal();
    }
  }
  if (dt == null) return '未知';
  String two(int v) => v.toString().padLeft(2, '0');
  return '${dt.year}-${two(dt.month)}-${two(dt.day)} ${two(dt.hour)}:${two(dt.minute)}';
}

String _errorMessage(Object error) {
  final text = error.toString();
  return text.startsWith('Exception: ') ? text.substring(11) : text;
}

/// 展示单个可复制的分享码弹层（用于「复制原始导入信息」或从共享记录重新取码）。
Future<void> showShareCodeResultDialog(
  BuildContext context, {
  required String title,
  required String hint,
  required String code,
}) {
  final parsedBase = parseShareCode(code).payload?.baseUrl;
  return showDialog<void>(
    context: context,
    builder: (dialogContext) => _ShareCodeResultDialog(
      title: title,
      hint: hint,
      code: code,
      networkHint: parsedBase != null && parsedBase.isNotEmpty
          ? relayAccessHintForUrl(parsedBase)
          : null,
    ),
  );
}

class _ShareCodeResultDialog extends StatefulWidget {
  const _ShareCodeResultDialog({
    required this.title,
    required this.hint,
    required this.code,
    this.networkHint,
  });

  final String title;
  final String hint;
  final String code;
  final String? networkHint;

  @override
  State<_ShareCodeResultDialog> createState() => _ShareCodeResultDialogState();
}

class _ShareCodeResultDialogState extends State<_ShareCodeResultDialog> {
  String? _status;

  Future<void> _copy() async {
    await Clipboard.setData(ClipboardData(text: widget.code));
    if (!mounted) return;
    setState(() => _status = '✓ 已复制到剪贴板，可以直接发给对方');
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      backgroundColor: AppColors.panel,
      title: Text(widget.title, style: const TextStyle(fontSize: 16)),
      content: SizedBox(
        width: 440,
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                widget.hint,
                style: const TextStyle(
                  color: AppColors.faint,
                  fontSize: 12,
                  height: 1.5,
                ),
              ),
              const SizedBox(height: 10),
              Container(
                padding: const EdgeInsets.all(10),
                decoration: BoxDecoration(
                  color: AppColors.bgSoft,
                  border: Border.all(color: AppColors.line),
                  borderRadius: BorderRadius.circular(10),
                ),
                child: SelectableText(
                  widget.code,
                  key: const ValueKey('share-code-result-text'),
                  style: const TextStyle(
                    fontFamily: 'monospace',
                    fontSize: 11.5,
                    color: AppColors.text,
                    height: 1.4,
                  ),
                ),
              ),
              if (widget.networkHint != null) ...[
                const SizedBox(height: 8),
                Text(
                  widget.networkHint!,
                  style: const TextStyle(
                    color: AppColors.faint,
                    fontSize: 11.5,
                    height: 1.45,
                  ),
                ),
              ],
              if (_status != null) ...[
                const SizedBox(height: 8),
                Text(
                  _status!,
                  style: const TextStyle(color: AppColors.success, fontSize: 12),
                ),
              ],
            ],
          ),
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('关闭'),
        ),
        FilledButton.icon(
          key: const ValueKey('share-code-result-copy'),
          onPressed: _copy,
          icon: const Icon(Icons.copy_rounded, size: 16),
          label: const Text('复制分享码'),
        ),
      ],
    );
  }
}

/// 跨设备共享记录（查看 / 重新复制分享码 / 撤销）。对应 Web `manageRelayShares`。
Future<void> showRelaySharesDialog(
  BuildContext context, {
  required ManageService manage,
  String? appType,
  String? providerId,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    backgroundColor: AppColors.panel,
    shape: const RoundedRectangleBorder(
      borderRadius: BorderRadius.vertical(top: Radius.circular(18)),
    ),
    builder: (_) => _RelaySharesSheet(
      manage: manage,
      appType: appType,
      providerId: providerId,
    ),
  );
}

class _RelaySharesSheet extends StatefulWidget {
  const _RelaySharesSheet({
    required this.manage,
    this.appType,
    this.providerId,
  });

  final ManageService manage;
  final String? appType;
  final String? providerId;

  @override
  State<_RelaySharesSheet> createState() => _RelaySharesSheetState();
}

class _RelaySharesSheetState extends State<_RelaySharesSheet> {
  List<Map<String, dynamic>> _shares = const [];
  bool _loading = true;
  String? _busyId;
  String? _error;
  String? _notice;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final shares = await widget.manage.listProviderRelayShares(
        appType: widget.appType,
        providerId: widget.providerId,
      );
      if (!mounted) return;
      setState(() {
        _shares = shares;
        _loading = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _error = _errorMessage(e);
        _loading = false;
      });
    }
  }

  Future<void> _copyShareCode(String shareId) async {
    setState(() {
      _busyId = shareId;
      _error = null;
      _notice = null;
    });
    try {
      final data = await widget.manage.fetchProviderRelayShareCode(shareId);
      final code = data['code']?.toString() ?? '';
      if (code.isEmpty) throw Exception('服务端未返回分享码');
      if (!mounted) return;
      await showShareCodeResultDialog(
        context,
        title: '复制分享码',
        hint: '与创建时相同的分享码。拿到的人共用这条分享的凭据，撤销后会一起失效。',
        code: code,
      );
    } catch (e) {
      if (!mounted) return;
      setState(() => _error = '获取分享码失败：${_errorMessage(e)}');
    } finally {
      if (mounted) setState(() => _busyId = null);
    }
  }

  Future<void> _revoke(Map<String, dynamic> share) async {
    final shareId = share['id']?.toString() ?? '';
    if (shareId.isEmpty) return;
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        backgroundColor: AppColors.panel,
        title: const Text('撤销跨设备共享'),
        content: const Text('撤销后，其他设备将立即无法继续使用这条共享线路。继续吗？'),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(false),
            child: const Text('取消', style: TextStyle(color: AppColors.muted)),
          ),
          TextButton(
            key: const ValueKey('relay-share-revoke-confirm'),
            onPressed: () => Navigator.of(dialogContext).pop(true),
            child: const Text('撤销', style: TextStyle(color: AppColors.danger)),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;
    setState(() {
      _busyId = shareId;
      _error = null;
      _notice = null;
    });
    try {
      await widget.manage.revokeProviderRelayShare(shareId);
      if (!mounted) return;
      setState(() => _notice = '已撤销共享记录');
      await _load();
    } catch (e) {
      if (!mounted) return;
      setState(() => _error = '撤销失败：${_errorMessage(e)}');
    } finally {
      if (mounted) setState(() => _busyId = null);
    }
  }

  @override
  Widget build(BuildContext context) {
    final maxHeight = MediaQuery.of(context).size.height * 0.82;
    return SafeArea(
      child: ConstrainedBox(
        constraints: BoxConstraints(maxHeight: maxHeight),
        child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 16, 16),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Center(
                child: Container(
                  width: 38,
                  height: 4,
                  margin: const EdgeInsets.only(bottom: 12),
                  decoration: BoxDecoration(
                    color: AppColors.line,
                    borderRadius: BorderRadius.circular(2),
                  ),
                ),
              ),
              Row(
                children: [
                  const Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          '跨设备共享记录',
                          style: TextStyle(
                            color: AppColors.textBright,
                            fontSize: 16,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                        SizedBox(height: 3),
                        Text(
                          '每条分享可单独撤销；访问次数只统计成功连接。',
                          style: TextStyle(color: AppColors.faint, fontSize: 12),
                        ),
                      ],
                    ),
                  ),
                  IconButton(
                    onPressed: _loading ? null : _load,
                    icon: const Icon(Icons.refresh_rounded, size: 20),
                    color: AppColors.muted,
                    tooltip: '刷新',
                  ),
                ],
              ),
              if (_notice != null) ...[
                const SizedBox(height: 8),
                Text(_notice!,
                    style: const TextStyle(color: AppColors.success, fontSize: 12)),
              ],
              if (_error != null) ...[
                const SizedBox(height: 8),
                Text(_error!,
                    style: const TextStyle(color: AppColors.danger, fontSize: 12)),
              ],
              const SizedBox(height: 10),
              if (_loading)
                const Padding(
                  padding: EdgeInsets.symmetric(vertical: 28),
                  child: Center(
                    child: CircularProgressIndicator(color: AppColors.accent),
                  ),
                )
              else if (_shares.isEmpty)
                const Padding(
                  padding: EdgeInsets.symmetric(vertical: 24),
                  child: Text(
                    '尚未分享给其他设备',
                    key: ValueKey('relay-shares-empty'),
                    textAlign: TextAlign.center,
                    style: TextStyle(color: AppColors.faint, fontSize: 13),
                  ),
                )
              else
                Flexible(
                  child: ListView.separated(
                    shrinkWrap: true,
                    itemCount: _shares.length,
                    separatorBuilder: (_, __) => const SizedBox(height: 8),
                    itemBuilder: (_, index) => _buildShareTile(_shares[index]),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildShareTile(Map<String, dynamic> share) {
    final id = share['id']?.toString() ?? '';
    final active = share['status'] == 'active';
    final recoverable = share['recoverable'] == true;
    final mode = share['mode']?.toString() == 'cli' ? '远程 CLI 分享' : '反代分享';
    final title = (share['label']?.toString().trim().isNotEmpty == true)
        ? share['label'].toString().trim()
        : (share['providerName']?.toString().trim().isNotEmpty == true
            ? share['providerName'].toString().trim()
            : share['providerId']?.toString() ?? id);
    final busy = _busyId == id;
    return Container(
      key: ValueKey('relay-share-row-$id'),
      padding: const EdgeInsets.all(11),
      decoration: BoxDecoration(
        color: AppColors.panel2,
        border: Border.all(color: AppColors.line),
        borderRadius: BorderRadius.circular(11),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Expanded(
                child: Text(
                  title,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    color: AppColors.textBright,
                    fontSize: 13.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                decoration: BoxDecoration(
                  color: (active ? AppColors.success : AppColors.muted)
                      .withValues(alpha: 0.14),
                  borderRadius: BorderRadius.circular(6),
                ),
                child: Text(
                  active ? '有效' : '已撤销',
                  style: TextStyle(
                    color: active ? AppColors.success : AppColors.muted,
                    fontSize: 11,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(height: 4),
          Text(
            '${share['appType'] ?? ''} · ${share['providerName'] ?? share['providerId'] ?? ''} · $mode',
            style: const TextStyle(color: AppColors.muted, fontSize: 11.5),
          ),
          if ((share['relayBaseUrl']?.toString() ?? '').isNotEmpty) ...[
            const SizedBox(height: 2),
            Text(
              '地址：${share['relayBaseUrl']}',
              style: const TextStyle(
                color: AppColors.faint,
                fontSize: 11,
                fontFamily: 'monospace',
              ),
            ),
          ],
          const SizedBox(height: 2),
          Text(
            '指纹：${share['tokenFingerprint'] ?? '—'} · 创建：${_formatShareTimestamp(share['createdAt'])}',
            style: const TextStyle(color: AppColors.faint, fontSize: 11),
          ),
          Text(
            '访问：${share['accessCount'] ?? 0} 次 · 最后使用：${_formatShareTimestamp(share['lastUsedAt'])}',
            style: const TextStyle(color: AppColors.faint, fontSize: 11),
          ),
          if (active) ...[
            const SizedBox(height: 8),
            Wrap(
              spacing: 8,
              runSpacing: 4,
              children: [
                if (recoverable)
                  OutlinedButton(
                    key: ValueKey('relay-share-copy-$id'),
                    onPressed: busy ? null : () => _copyShareCode(id),
                    style: OutlinedButton.styleFrom(
                      visualDensity: VisualDensity.compact,
                      side: const BorderSide(color: AppColors.line),
                    ),
                    child: const Text('复制分享码', style: TextStyle(fontSize: 12)),
                  )
                else
                  const Padding(
                    padding: EdgeInsets.symmetric(vertical: 6),
                    child: Text(
                      '旧版创建，无法再复制',
                      style: TextStyle(color: AppColors.faint, fontSize: 11.5),
                    ),
                  ),
                TextButton(
                  key: ValueKey('relay-share-revoke-$id'),
                  onPressed: busy ? null : () => _revoke(share),
                  style: TextButton.styleFrom(
                    visualDensity: VisualDensity.compact,
                    foregroundColor: AppColors.danger,
                  ),
                  child: const Text('撤销', style: TextStyle(fontSize: 12)),
                ),
              ],
            ),
          ],
        ],
      ),
    );
  }
}

/// 共享 Claude / Codex Provider 线路给其他设备（对应 Web `shareRelayProvider`）。
Future<void> showProviderRelayShareDialog(
  BuildContext context, {
  required ManageService manage,
  required Map<String, dynamic> provider,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    backgroundColor: AppColors.panel,
    shape: const RoundedRectangleBorder(
      borderRadius: BorderRadius.vertical(top: Radius.circular(18)),
    ),
    builder: (_) => _RelayShareSheet(
      manage: manage,
      appType: provider['appType']?.toString() ?? 'claude',
      providerId: provider['id']?.toString() ?? '',
      displayName: provider['name']?.toString() ?? '',
      allowModeSwitch: true,
      initialMode: provider['cliRelay'] == true ? 'cli' : 'proxy',
    ),
  );
}

/// 反重力（agy）分享方式选择弹窗（对应 Web `chooseAgyShare`）。
/// 返回 `'relay'`、`'ssh'` 或 `null`。
Future<String?> showAgyShareMethodDialog(
  BuildContext context, {
  required AgyAccount account,
}) {
  return showDialog<String>(
    context: context,
    builder: (dialogContext) => AlertDialog(
      backgroundColor: AppColors.panel,
      title: Text(
        '分享「${account.displayName}」',
        style: const TextStyle(fontSize: 16),
      ),
      content: SizedBox(
        width: 420,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            const Text(
              '选择分享方式。两种方式都会生成可撤销、可统计的分享码。',
              style: TextStyle(color: AppColors.faint, fontSize: 12, height: 1.5),
            ),
            const SizedBox(height: 12),
            _shareMethodCard(
              key: const ValueKey('agy-share-choice-relay'),
              title: '远程借道分享 · Remote MCP（推荐）',
              description: '对方免装 agy、免开 SSH，只借能力不交本机登录权，流量锁定本机出口 IP。',
              primary: true,
              onTap: () => Navigator.of(dialogContext).pop('relay'),
            ),
            const SizedBox(height: 10),
            _shareMethodCard(
              key: const ValueKey('agy-share-choice-ssh'),
              title: 'SSH + 文件同步 · Mutagen（进阶/自用）',
              description: '适合自己多台电脑直连，支持 Mutagen 双向同步；需对方能连上本机 SSH 端口。',
              primary: false,
              onTap: () => Navigator.of(dialogContext).pop('ssh'),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(dialogContext).pop(),
          child: const Text('取消', style: TextStyle(color: AppColors.muted)),
        ),
      ],
    ),
  );
}

Widget _shareMethodCard({
  required Key key,
  required String title,
  required String description,
  required bool primary,
  required VoidCallback onTap,
}) {
  return Material(
    color: primary
        ? AppColors.accent.withValues(alpha: 0.12)
        : AppColors.panel2,
    borderRadius: BorderRadius.circular(12),
    child: InkWell(
      key: key,
      borderRadius: BorderRadius.circular(12),
      onTap: onTap,
      child: Container(
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(
          border: Border.all(
            color: primary ? AppColors.accent : AppColors.line,
          ),
          borderRadius: BorderRadius.circular(12),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              title,
              style: TextStyle(
                color: primary ? AppColors.accent : AppColors.textBright,
                fontSize: 13.5,
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(height: 4),
            Text(
              description,
              style: const TextStyle(
                color: AppColors.muted,
                fontSize: 11.5,
                height: 1.45,
              ),
            ),
          ],
        ),
      ),
    ),
  );
}

/// 共享反重力（agy）账号的 Remote MCP 借道码（对应 Web `shareAgyAccount`）。
/// 返回 `'switch_ssh'` 表示用户在弹层内切换为 SSH 借用码。
Future<String?> showAgyRelayShareDialog(
  BuildContext context, {
  required ManageService manage,
  required AgyAccountsService agySvc,
  required AgyAccount account,
}) {
  return showModalBottomSheet<String>(
    context: context,
    isScrollControlled: true,
    backgroundColor: AppColors.panel,
    shape: const RoundedRectangleBorder(
      borderRadius: BorderRadius.vertical(top: Radius.circular(18)),
    ),
    builder: (_) => _RelayShareSheet(
      manage: manage,
      agySvc: agySvc,
      appType: 'agy',
      providerId: account.id,
      displayName: account.displayName,
      allowModeSwitch: false,
      initialMode: 'cli',
    ),
  );
}

class _RelayShareSheet extends StatefulWidget {
  const _RelayShareSheet({
    required this.manage,
    required this.appType,
    required this.providerId,
    required this.displayName,
    required this.allowModeSwitch,
    required this.initialMode,
    this.agySvc,
  });

  final ManageService manage;
  final AgyAccountsService? agySvc;
  final String appType;
  final String providerId;
  final String displayName;
  final bool allowModeSwitch;
  final String initialMode;

  @override
  State<_RelayShareSheet> createState() => _RelayShareSheetState();
}

class _RelayShareSheetState extends State<_RelayShareSheet> {
  final _labelCtrl = TextEditingController();
  final _customBaseCtrl = TextEditingController();
  late String _mode = widget.initialMode;

  List<RelayBaseUrlOption> _options = const [];
  String _selectedBase = _customBaseValue;
  bool _loadingBases = true;
  bool _generating = false;
  String _code = '';
  String? _status;
  bool _statusIsError = false;

  bool get _isAgy => widget.appType == 'agy';

  String get _effectiveBaseUrl => _selectedBase == _customBaseValue
      ? _customBaseCtrl.text.trim()
      : _selectedBase;

  @override
  void initState() {
    super.initState();
    _customBaseCtrl.addListener(_onCustomChanged);
    _loadBases();
  }

  void _onCustomChanged() {
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    _labelCtrl.dispose();
    _customBaseCtrl.removeListener(_onCustomChanged);
    _customBaseCtrl.dispose();
    super.dispose();
  }

  Future<void> _loadBases() async {
    final opts = await widget.manage.fetchRelayBaseUrlOptions();
    if (!mounted) return;
    final preferred = preferredRelayBaseUrl(opts);
    setState(() {
      _options = opts;
      _selectedBase = preferred?.url ?? _customBaseValue;
      _loadingBases = false;
    });
  }

  Future<void> _generate() async {
    final base = _effectiveBaseUrl;
    if (base.isEmpty) {
      setState(() {
        _status = '请填写其他设备可访问的 http(s) 地址';
        _statusIsError = true;
      });
      return;
    }
    setState(() {
      _generating = true;
      _status = null;
      _statusIsError = false;
    });
    try {
      final Map<String, dynamic> res;
      if (_isAgy) {
        res = await widget.agySvc!.relayShare(
          widget.providerId,
          publicBaseUrl: base,
          label: _labelCtrl.text.trim(),
        );
      } else {
        res = await widget.manage.createProviderRelayShare(
          widget.appType,
          widget.providerId,
          publicBaseUrl: base,
          mode: _mode,
          label: _labelCtrl.text.trim(),
        );
      }
      final code = res['code']?.toString() ?? '';
      if (code.isEmpty) throw Exception('服务端返回的分享码为空');
      final share = res['share'] is Map ? res['share'] as Map : null;
      final fp = share?['tokenFingerprint']?.toString() ?? '';
      if (!mounted) return;
      setState(() {
        _code = code;
        _generating = false;
        _status = fp.isNotEmpty
            ? '已记录链接 $fp，可点下方按钮复制分享码。'
            : '分享码已生成，可点下方按钮复制。';
        _statusIsError = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _generating = false;
        _status = '生成失败：${_errorMessage(e)}';
        _statusIsError = true;
      });
    }
  }

  Future<void> _copyCode() async {
    if (_code.isEmpty) return;
    await Clipboard.setData(ClipboardData(text: _code));
    if (!mounted) return;
    setState(() {
      _status = '✓ 已复制到剪贴板，可以直接粘贴发给对方';
      _statusIsError = false;
    });
  }

  @override
  Widget build(BuildContext context) {
    final bottom = MediaQuery.of(context).viewInsets.bottom;
    final maxHeight = MediaQuery.of(context).size.height * 0.88;
    return SafeArea(
      child: ConstrainedBox(
        constraints: BoxConstraints(maxHeight: maxHeight),
        child: Padding(
          padding: EdgeInsets.fromLTRB(16, 12, 16, 16 + bottom),
          child: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Center(
                  child: Container(
                    width: 38,
                    height: 4,
                    margin: const EdgeInsets.only(bottom: 12),
                    decoration: BoxDecoration(
                      color: AppColors.line,
                      borderRadius: BorderRadius.circular(2),
                    ),
                  ),
                ),
                Text(
                  _isAgy
                      ? '反重力借道分享 · ${widget.displayName}'
                      : '共享到其他设备 · ${widget.displayName}',
                  style: const TextStyle(
                    color: AppColors.textBright,
                    fontSize: 16,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 6),
                Text(
                  _isAgy
                      ? '生成独立可撤销的反重力分享码。对方免装 agy、免配 SSH 即可直接使用此账号，流量自动锁定本 Host 出口 IP；命令与文件读写仍在对方真机执行。'
                      : '系统会自动生成这次分享专用的安全凭据。对方只能使用这条 AI 线路，看不到你的上游密钥；以后可单独查看使用次数或撤销。',
                  style: const TextStyle(
                    color: AppColors.faint,
                    fontSize: 12,
                    height: 1.5,
                  ),
                ),
                const SizedBox(height: 12),
                if (widget.allowModeSwitch) ...[
                  const Text(
                    '分享方式（写进分享码，接收方导入时不用再选）',
                    style: TextStyle(color: AppColors.muted, fontSize: 12),
                  ),
                  const SizedBox(height: 6),
                  _modeOption(
                    value: 'proxy',
                    title: '反代分享',
                    subtitle: '接收方本机照常安装 CLI；API 请求经本机代理转发，只共享这一条 AI 线路。',
                  ),
                  const SizedBox(height: 6),
                  _modeOption(
                    value: 'cli',
                    title: '远程 CLI 分享',
                    subtitle: '接收方免装 CLI：由本机运行原装 CLI，文件读写与命令回调到接收方真机执行。',
                  ),
                  const SizedBox(height: 12),
                ] else ...[
                  Container(
                    padding: const EdgeInsets.all(10),
                    decoration: BoxDecoration(
                      color: AppColors.panel2,
                      border: Border.all(color: AppColors.line),
                      borderRadius: BorderRadius.circular(10),
                    ),
                    child: const Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          '分享方式：远程 CLI 分享',
                          style: TextStyle(
                            color: AppColors.textBright,
                            fontSize: 12.5,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                        SizedBox(height: 3),
                        Text(
                          '反重力没有 HTTP 反代通道，固定以远程 CLI 方式借道；分享码里已写定，对方导入即生效。',
                          style: TextStyle(
                            color: AppColors.faint,
                            fontSize: 11.5,
                            height: 1.4,
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 12),
                ],
                TextField(
                  key: const ValueKey('relay-share-label-input'),
                  controller: _labelCtrl,
                  maxLength: 100,
                  decoration: const InputDecoration(
                    labelText: '链接备注（可选）',
                    hintText: '例如：办公室 Mac / 同事试用',
                    counterText: '',
                  ),
                ),
                const SizedBox(height: 10),
                const Text(
                  '其他设备访问本机时使用的地址',
                  style: TextStyle(color: AppColors.muted, fontSize: 12),
                ),
                const SizedBox(height: 6),
                if (_loadingBases)
                  const Padding(
                    padding: EdgeInsets.symmetric(vertical: 10),
                    child: Row(
                      children: [
                        SizedBox(
                          width: 16,
                          height: 16,
                          child: CircularProgressIndicator(
                            strokeWidth: 2,
                            color: AppColors.accent,
                          ),
                        ),
                        SizedBox(width: 8),
                        Text(
                          '正在读取可用地址…',
                          style: TextStyle(color: AppColors.faint, fontSize: 12),
                        ),
                      ],
                    ),
                  )
                else
                  DropdownButtonFormField<String>(
                    key: const ValueKey('relay-share-base-select'),
                    value: _selectedBase,
                    isExpanded: true,
                    dropdownColor: AppColors.panel2,
                    decoration: const InputDecoration(
                      contentPadding: EdgeInsets.symmetric(horizontal: 12, vertical: 10),
                    ),
                    items: [
                      for (final opt in _options)
                        DropdownMenuItem<String>(
                          value: opt.url,
                          child: Text(
                            opt.displayLabel,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(fontSize: 13),
                          ),
                        ),
                      const DropdownMenuItem<String>(
                        value: _customBaseValue,
                        child: Text('自定义地址…', style: TextStyle(fontSize: 13)),
                      ),
                    ],
                    onChanged: (value) {
                      if (value == null) return;
                      setState(() => _selectedBase = value);
                    },
                  ),
                if (_selectedBase == _customBaseValue) ...[
                  const SizedBox(height: 8),
                  TextField(
                    key: const ValueKey('relay-share-base-custom'),
                    controller: _customBaseCtrl,
                    autocorrect: false,
                    enableSuggestions: false,
                    decoration: const InputDecoration(
                      hintText: 'https://…（对方能连上的完整地址）',
                    ),
                  ),
                ],
                const SizedBox(height: 6),
                Text(
                  relayAccessHintForUrl(_effectiveBaseUrl),
                  style: const TextStyle(
                    color: AppColors.faint,
                    fontSize: 11.5,
                    height: 1.45,
                  ),
                ),
                if (_code.isNotEmpty) ...[
                  const SizedBox(height: 12),
                  Container(
                    padding: const EdgeInsets.all(10),
                    decoration: BoxDecoration(
                      color: AppColors.bgSoft,
                      border: Border.all(color: AppColors.line),
                      borderRadius: BorderRadius.circular(10),
                    ),
                    child: SelectableText(
                      _code,
                      key: const ValueKey('relay-share-generated-code'),
                      style: const TextStyle(
                        fontFamily: 'monospace',
                        fontSize: 11.5,
                        color: AppColors.text,
                        height: 1.4,
                      ),
                    ),
                  ),
                ],
                if (_status != null) ...[
                  const SizedBox(height: 8),
                  Text(
                    _status!,
                    key: const ValueKey('relay-share-status'),
                    style: TextStyle(
                      color: _statusIsError ? AppColors.danger : AppColors.success,
                      fontSize: 12,
                      height: 1.4,
                    ),
                  ),
                ],
                const SizedBox(height: 14),
                Wrap(
                  alignment: WrapAlignment.end,
                  spacing: 8,
                  runSpacing: 8,
                  children: [
                    if (_isAgy)
                      OutlinedButton(
                        key: const ValueKey('relay-share-switch-ssh'),
                        onPressed: _generating
                            ? null
                            : () => Navigator.of(context).pop('switch_ssh'),
                        child: const Text('改用 SSH 借用码…', style: TextStyle(fontSize: 12.5)),
                      ),
                    OutlinedButton(
                      key: const ValueKey('relay-share-records'),
                      onPressed: _generating
                          ? null
                          : () => showRelaySharesDialog(
                                context,
                                manage: widget.manage,
                                appType: widget.appType,
                                providerId: widget.providerId,
                              ),
                      child: const Text('共享记录', style: TextStyle(fontSize: 12.5)),
                    ),
                    if (_code.isNotEmpty)
                      OutlinedButton.icon(
                        key: const ValueKey('relay-share-copy'),
                        onPressed: _copyCode,
                        icon: const Icon(Icons.copy_rounded, size: 15),
                        label: const Text('复制分享码', style: TextStyle(fontSize: 12.5)),
                      ),
                    FilledButton(
                      key: const ValueKey('relay-share-generate'),
                      onPressed: (_loadingBases || _generating) ? null : _generate,
                      child: _generating
                          ? const SizedBox(
                              width: 16,
                              height: 16,
                              child: CircularProgressIndicator(
                                strokeWidth: 2,
                                color: Color(0xFFffffff),
                              ),
                            )
                          : const Text('生成分享码', style: TextStyle(fontSize: 12.5)),
                    ),
                  ],
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _modeOption({
    required String value,
    required String title,
    required String subtitle,
  }) {
    final selected = _mode == value;
    return Material(
      color: selected
          ? AppColors.accent.withValues(alpha: 0.1)
          : AppColors.panel2,
      borderRadius: BorderRadius.circular(10),
      child: InkWell(
        key: ValueKey('relay-share-mode-$value'),
        borderRadius: BorderRadius.circular(10),
        onTap: () => setState(() => _mode = value),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
          decoration: BoxDecoration(
            border: Border.all(
              color: selected ? AppColors.accent : AppColors.line,
            ),
            borderRadius: BorderRadius.circular(10),
          ),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Icon(
                selected
                    ? Icons.radio_button_checked_rounded
                    : Icons.radio_button_off_rounded,
                size: 18,
                color: selected ? AppColors.accent : AppColors.muted,
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      title,
                      style: const TextStyle(
                        color: AppColors.textBright,
                        fontSize: 13,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    const SizedBox(height: 2),
                    Text(
                      subtitle,
                      style: const TextStyle(
                        color: AppColors.faint,
                        fontSize: 11.5,
                        height: 1.4,
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// 共享反重力（agy）账号的 SSH / Mutagen 借用码（对应 Web `shareAgySshAccount`）：
/// 自动带入 `/api/tunnel/ssh` 出口、拉取 preflight（sshd / authorized_keys /
/// macOS 钥匙串提醒 / 已借出列表及撤销），并在不自动写入时展示 `authorizedKeysLine`。
Future<void> showAgySshShareDialog(
  BuildContext context, {
  required ManageService manage,
  required AgyAccountsService agySvc,
  required AgyAccount account,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    backgroundColor: AppColors.panel,
    shape: const RoundedRectangleBorder(
      borderRadius: BorderRadius.vertical(top: Radius.circular(18)),
    ),
    builder: (_) => _AgySshShareSheet(
      manage: manage,
      agySvc: agySvc,
      account: account,
    ),
  );
}

class _AgySshShareSheet extends StatefulWidget {
  const _AgySshShareSheet({
    required this.manage,
    required this.agySvc,
    required this.account,
  });

  final ManageService manage;
  final AgyAccountsService agySvc;
  final AgyAccount account;

  @override
  State<_AgySshShareSheet> createState() => _AgySshShareSheetState();
}

class _AgySshShareSheetState extends State<_AgySshShareSheet> {
  final _targetCtrl = TextEditingController();
  final _portCtrl = TextEditingController(text: '22');
  String _fileMode = 'mutagen';
  bool _install = true;

  bool _loadingPreflight = true;
  Map<String, dynamic>? _preflight;
  String? _preflightError;
  String? _egressHint;

  bool _generating = false;
  String? _revokingId;
  String _code = '';
  String _authorizedKeysLine = '';
  String? _status;
  bool _statusIsError = false;

  @override
  void initState() {
    super.initState();
    _targetCtrl.addListener(_onTargetChanged);
    _loadInitial();
  }

  void _onTargetChanged() {
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    _targetCtrl.removeListener(_onTargetChanged);
    _targetCtrl.dispose();
    _portCtrl.dispose();
    super.dispose();
  }

  Future<void> _loadInitial() async {
    await Future.wait([
      _loadPreflight(),
      _loadSshEgress(),
    ]);
  }

  Future<void> _loadSshEgress() async {
    try {
      final data = await widget.manage.fetchSshTunnelStatus();
      if (!mounted) return;
      final snap = data['snapshot'];
      final suggested = snap is Map ? snap['suggested'] : null;
      if (suggested is Map) {
        final target = (suggested['sshTarget'] ?? '').toString().trim();
        final port = suggested['sshPort'];
        if (target.isNotEmpty) {
          if (_targetCtrl.text.trim().isEmpty) {
            _targetCtrl.text = target;
          }
          if (port != null && '$port'.trim().isNotEmpty) {
            _portCtrl.text = '$port';
          }
          final note = (suggested['note'] ?? 'SSH 22 出口').toString().trim();
          final reachable = snap is Map && snap['remoteReachable'] == true;
          setState(() {
            _egressHint =
                '已带入 $note（${reachable ? '已验证可达' : '已保存'}），上方 SSH 目标与端口已自动填入。';
          });
        }
      }
    } catch (_) {
      // 出口预填失败不影响手动输入。
    }
  }

  Future<void> _loadPreflight() async {
    setState(() {
      _loadingPreflight = true;
      _preflightError = null;
    });
    try {
      final data = await widget.agySvc.sshPreflight(widget.account.id);
      if (!mounted) return;
      setState(() {
        _preflight = data;
        _loadingPreflight = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _preflightError = '无法检查本机 SSH 状态：${_errorMessage(e)}';
        _loadingPreflight = false;
      });
    }
  }

  Future<void> _generate() async {
    final target = _targetCtrl.text.trim();
    if (target.isEmpty) {
      setState(() {
        _status = '请填写对方连接使用的 SSH 目标（形如 用户名@地址）';
        _statusIsError = true;
      });
      return;
    }
    final parsedPort = int.tryParse(_portCtrl.text.trim()) ?? 22;
    setState(() {
      _generating = true;
      _status = null;
      _statusIsError = false;
      _authorizedKeysLine = '';
    });
    try {
      final res = await widget.agySvc.sshShare(
        widget.account.id,
        sshTarget: target,
        sshPort: parsedPort,
        fileMode: _fileMode,
        install: _install,
      );
      final code = res['code']?.toString() ?? '';
      if (code.isEmpty) throw Exception('服务端返回的借用码为空');
      final share = res['share'] is Map ? res['share'] as Map : null;
      final installed = share?['installed'] == true;
      final fp = share?['fingerprint']?.toString() ?? '';
      final aksLine = res['authorizedKeysLine']?.toString() ?? '';
      if (!mounted) return;
      setState(() {
        _code = code;
        _authorizedKeysLine = installed ? '' : aksLine;
        _generating = false;
        _status = installed
            ? '已写入 authorized_keys${fp.isNotEmpty ? '（指纹 $fp）' : ''}。把借用码发给对方，用完记得撤销。'
            : '未写入本机：请把下方 authorized_keys 公钥行手动加到 ~/.ssh/authorized_keys。';
        _statusIsError = false;
      });
      unawaited(_loadPreflight());
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _generating = false;
        _status = '生成失败：${_errorMessage(e)}';
        _statusIsError = true;
      });
    }
  }

  Future<void> _revokeShare(String shareId) async {
    setState(() {
      _revokingId = shareId;
      _status = null;
      _statusIsError = false;
    });
    try {
      await widget.agySvc.revokeSshShare(widget.account.id, shareId);
      if (!mounted) return;
      setState(() {
        _status = '已撤销，并从 authorized_keys 删除该密钥。';
        _statusIsError = false;
      });
      await _loadPreflight();
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _status = '撤销失败：${_errorMessage(e)}';
        _statusIsError = true;
      });
    } finally {
      if (mounted) setState(() => _revokingId = null);
    }
  }

  Future<void> _copyText(String text, String okMsg) async {
    if (text.isEmpty) return;
    await Clipboard.setData(ClipboardData(text: text));
    if (!mounted) return;
    setState(() {
      _status = okMsg;
      _statusIsError = false;
    });
  }

  @override
  Widget build(BuildContext context) {
    final bottom = MediaQuery.of(context).viewInsets.bottom;
    final maxHeight = MediaQuery.of(context).size.height * 0.9;
    final pre = _preflight;
    final sshd = pre?['sshd'] is Map ? pre!['sshd'] as Map : null;
    final sshdListening = sshd?['listening'] == true;
    final aks = pre?['authorizedKeys'] is Map ? pre!['authorizedKeys'] as Map : null;
    final auth = pre?['accountAuth'] is Map ? pre!['accountAuth'] as Map : null;
    final sharedKeychain = auth?['sharedMacosKeychain'] == true;
    final shares = (pre?['shares'] is List ? pre!['shares'] as List : const [])
        .whereType<Map>()
        .where((s) => s['accountId']?.toString() == widget.account.id)
        .toList();

    return SafeArea(
      child: ConstrainedBox(
        constraints: BoxConstraints(maxHeight: maxHeight),
        child: Padding(
          padding: EdgeInsets.fromLTRB(16, 12, 16, 16 + bottom),
          child: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Center(
                  child: Container(
                    width: 38,
                    height: 4,
                    margin: const EdgeInsets.only(bottom: 12),
                    decoration: BoxDecoration(
                      color: AppColors.line,
                      borderRadius: BorderRadius.circular(2),
                    ),
                  ),
                ),
                Text(
                  '反重力 SSH 借用码 · ${widget.account.displayName}',
                  style: const TextStyle(
                    color: AppColors.textBright,
                    fontSize: 16,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 10),
                Container(
                  padding: const EdgeInsets.all(10),
                  decoration: BoxDecoration(
                    color: AppColors.danger.withValues(alpha: 0.08),
                    border: Border.all(
                      color: AppColors.danger.withValues(alpha: 0.55),
                    ),
                    borderRadius: BorderRadius.circular(10),
                  ),
                  child: const Text(
                    '借用码里包含一次性生成的私钥；拿到的人可以以你的用户身份 SSH 登录本机，只发给自己信任的设备。用完请在下方「已借出」撤销。',
                    style: TextStyle(
                      color: AppColors.danger,
                      fontSize: 12,
                      height: 1.5,
                    ),
                  ),
                ),
                const SizedBox(height: 10),
                TextField(
                  key: const ValueKey('ssh-share-target-input'),
                  controller: _targetCtrl,
                  autocorrect: false,
                  enableSuggestions: false,
                  decoration: const InputDecoration(
                    labelText: '对方连接使用的 SSH 目标',
                    hintText: '用户名@地址，例如 me@192.168.1.20',
                  ),
                ),
                const SizedBox(height: 8),
                Row(
                  children: [
                    SizedBox(
                      width: 92,
                      child: TextField(
                        key: const ValueKey('ssh-share-port-input'),
                        controller: _portCtrl,
                        keyboardType: TextInputType.number,
                        decoration: const InputDecoration(labelText: '端口'),
                      ),
                    ),
                    const SizedBox(width: 10),
                    Expanded(
                      child: DropdownButtonFormField<String>(
                        key: const ValueKey('ssh-share-filemode-select'),
                        value: _fileMode,
                        isExpanded: true,
                        decoration: const InputDecoration(labelText: '文件同步方式'),
                        items: const [
                          DropdownMenuItem(
                            value: 'mutagen',
                            child: Text('Mutagen 双向同步', style: TextStyle(fontSize: 13)),
                          ),
                          DropdownMenuItem(
                            value: 'remote_mcp',
                            child: Text('remote_mcp（不落盘）', style: TextStyle(fontSize: 13)),
                          ),
                        ],
                        onChanged: (value) {
                          if (value != null) setState(() => _fileMode = value);
                        },
                      ),
                    ),
                  ],
                ),
                if (_egressHint != null) ...[
                  const SizedBox(height: 6),
                  Text(
                    _egressHint!,
                    key: const ValueKey('ssh-share-egress-hint'),
                    style: const TextStyle(color: AppColors.success, fontSize: 11.5),
                  ),
                ],
                CheckboxListTile(
                  key: const ValueKey('ssh-share-install-checkbox'),
                  contentPadding: EdgeInsets.zero,
                  value: _install,
                  onChanged: (value) => setState(() => _install = value ?? false),
                  title: const Text(
                    '自动写入 ~/.ssh/authorized_keys（带 restrict）',
                    style: TextStyle(fontSize: 12),
                  ),
                ),
                if (_loadingPreflight)
                  const Padding(
                    padding: EdgeInsets.symmetric(vertical: 6),
                    child: Text(
                      '正在检查本机 SSH 状态…',
                      style: TextStyle(color: AppColors.faint, fontSize: 12),
                    ),
                  )
                else if (_preflightError != null)
                  Text(
                    _preflightError!,
                    style: const TextStyle(color: AppColors.warning, fontSize: 12),
                  )
                else ...[
                  if (sshdListening)
                    const Text(
                      '✓ 本机 SSH 正在监听 22 端口',
                      style: TextStyle(color: AppColors.success, fontSize: 12),
                    )
                  else
                    Container(
                      padding: const EdgeInsets.all(10),
                      margin: const EdgeInsets.only(bottom: 6),
                      decoration: BoxDecoration(
                        color: AppColors.warning.withValues(alpha: 0.1),
                        border: Border.all(
                          color: AppColors.warning.withValues(alpha: 0.5),
                        ),
                        borderRadius: BorderRadius.circular(10),
                      ),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          const Text(
                            '⚠ 本机 22 端口未开启 SSH 服务（必须先开启）',
                            style: TextStyle(
                              color: AppColors.warning,
                              fontSize: 12,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                          const SizedBox(height: 4),
                          const Text(
                            'macOS 请在「系统设置 → 通用 → 共享 → 远程登录」开启并勾选完全磁盘访问权限；Linux 请运行 sudo systemctl enable --now ssh。',
                            style: TextStyle(
                              color: AppColors.text,
                              fontSize: 11.5,
                              height: 1.45,
                            ),
                          ),
                          const SizedBox(height: 6),
                          OutlinedButton(
                            onPressed: _loadPreflight,
                            style: OutlinedButton.styleFrom(
                              visualDensity: VisualDensity.compact,
                            ),
                            child: const Text('重新检测', style: TextStyle(fontSize: 12)),
                          ),
                        ],
                      ),
                    ),
                  if (aks?['writable'] == false)
                    Text(
                      '${aks?['path'] ?? '~/.ssh/authorized_keys'} 不可写，请检查权限后再试。',
                      style: const TextStyle(color: AppColors.danger, fontSize: 12),
                    ),
                  if (sharedKeychain)
                    Container(
                      key: const ValueKey('ssh-share-keychain-warning'),
                      margin: const EdgeInsets.only(top: 6),
                      padding: const EdgeInsets.all(10),
                      decoration: BoxDecoration(
                        color: AppColors.warning.withValues(alpha: 0.12),
                        border: Border.all(
                          color: AppColors.warning.withValues(alpha: 0.55),
                        ),
                        borderRadius: BorderRadius.circular(10),
                      ),
                      child: Text(
                        (auth?['warning']?.toString().trim().isNotEmpty == true)
                            ? auth!['warning'].toString()
                            : '当前账号复用 macOS 宿主登录钥匙串，SSH 借用将无法读取凭据。请改用「Remote MCP 借道分享」，或重新网页授权登录独立账号后再通过 SSH 借出。',
                        style: const TextStyle(
                          color: AppColors.warning,
                          fontSize: 11.5,
                          height: 1.45,
                        ),
                      ),
                    ),
                  if (shares.isNotEmpty) ...[
                    const SizedBox(height: 10),
                    const Text(
                      '已借出：',
                      style: TextStyle(
                        color: AppColors.textBright,
                        fontSize: 12,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    const SizedBox(height: 4),
                    for (final s in shares)
                      Padding(
                        padding: const EdgeInsets.only(bottom: 4),
                        child: Row(
                          children: [
                            Expanded(
                              child: Text(
                                '${s['label'] ?? 'SSH 借用'} · ${s['sshTarget'] ?? ''} · ${_formatShareTimestamp(s['createdAt'])}',
                                style: const TextStyle(
                                  color: AppColors.muted,
                                  fontSize: 11.5,
                                ),
                              ),
                            ),
                            TextButton(
                              key: ValueKey('ssh-share-revoke-${s['id']}'),
                              onPressed: _revokingId == s['id']?.toString()
                                  ? null
                                  : () => _revokeShare(s['id'].toString()),
                              style: TextButton.styleFrom(
                                visualDensity: VisualDensity.compact,
                                foregroundColor: AppColors.danger,
                              ),
                              child: const Text('撤销', style: TextStyle(fontSize: 12)),
                            ),
                          ],
                        ),
                      ),
                  ],
                ],
                if (_code.isNotEmpty) ...[
                  const SizedBox(height: 10),
                  Container(
                    padding: const EdgeInsets.all(10),
                    decoration: BoxDecoration(
                      color: AppColors.bgSoft,
                      border: Border.all(color: AppColors.line),
                      borderRadius: BorderRadius.circular(10),
                    ),
                    child: SelectableText(
                      _code,
                      key: const ValueKey('ssh-share-generated-code'),
                      style: const TextStyle(
                        fontFamily: 'monospace',
                        fontSize: 11.5,
                        color: AppColors.text,
                        height: 1.4,
                      ),
                    ),
                  ),
                ],
                if (_authorizedKeysLine.isNotEmpty) ...[
                  const SizedBox(height: 8),
                  const Text(
                    '手动添加到 ~/.ssh/authorized_keys：',
                    style: TextStyle(color: AppColors.muted, fontSize: 11.5),
                  ),
                  const SizedBox(height: 4),
                  Container(
                    padding: const EdgeInsets.all(9),
                    decoration: BoxDecoration(
                      color: AppColors.bgSoft,
                      border: Border.all(color: AppColors.line),
                      borderRadius: BorderRadius.circular(10),
                    ),
                    child: SelectableText(
                      _authorizedKeysLine,
                      key: const ValueKey('ssh-share-aks-line'),
                      style: const TextStyle(
                        fontFamily: 'monospace',
                        fontSize: 11,
                        color: AppColors.text,
                      ),
                    ),
                  ),
                ],
                if (_status != null) ...[
                  const SizedBox(height: 8),
                  Text(
                    _status!,
                    key: const ValueKey('ssh-share-status'),
                    style: TextStyle(
                      color: _statusIsError ? AppColors.danger : AppColors.success,
                      fontSize: 12,
                      height: 1.4,
                    ),
                  ),
                ],
                const SizedBox(height: 14),
                Wrap(
                  alignment: WrapAlignment.end,
                  spacing: 8,
                  runSpacing: 8,
                  children: [
                    if (_authorizedKeysLine.isNotEmpty)
                      OutlinedButton(
                        key: const ValueKey('ssh-share-copy-aks'),
                        onPressed: () => _copyText(
                          _authorizedKeysLine,
                          '✓ 已复制 authorized_keys 公钥行',
                        ),
                        child: const Text('复制公钥行', style: TextStyle(fontSize: 12.5)),
                      ),
                    if (_code.isNotEmpty)
                      OutlinedButton.icon(
                        key: const ValueKey('ssh-share-copy'),
                        onPressed: () => _copyText(_code, '✓ 借用码已复制到剪贴板'),
                        icon: const Icon(Icons.copy_rounded, size: 15),
                        label: const Text('复制借用码', style: TextStyle(fontSize: 12.5)),
                      ),
                    FilledButton(
                      key: const ValueKey('ssh-share-generate'),
                      onPressed:
                          (_generating || _targetCtrl.text.trim().isEmpty)
                              ? null
                              : _generate,
                      child: _generating
                          ? const SizedBox(
                              width: 16,
                              height: 16,
                              child: CircularProgressIndicator(
                                strokeWidth: 2,
                                color: Color(0xFFffffff),
                              ),
                            )
                          : const Text('生成借用码', style: TextStyle(fontSize: 12.5)),
                    ),
                  ],
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
