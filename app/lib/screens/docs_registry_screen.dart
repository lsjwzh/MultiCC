import 'dart:async';

import 'package:flutter/material.dart';
import '../widgets/named_back_button.dart';
import 'package:http/http.dart' as http;
import 'package:shared_preferences/shared_preferences.dart';
import 'package:url_launcher/url_launcher.dart';

import '../i18n.dart';
import '../models/docs_registry_entry.dart';
import '../services/manage_service.dart';
import '../services/settings_service.dart';
import '../theme.dart';

/// 登记条目的 URL 是「服务器自己视角」——通常是 loopback
/// （http://127.0.0.1:端口/）。手机/外网（局域网 IP、Tailscale 域名）打开
/// 条目时，设备上的 127.0.0.1 指向设备自身而非服务器，因此把 loopback host
/// 替换为「App 当前连接的 multicc 服务器 host」；端口、协议、路径、查询保留。
/// 非 loopback 绝对 URL、相对路径不动；服务器本身配成 loopback 访问时也不动。
/// Best-effort：多网卡 / 反代 / 服务只绑 loopback 时改写后仍可能不可达，
/// 客户端无法验证。语义与 web 端 public/docs-registry.js 的
/// rewriteLoopbackUrl 完全一致（两端行为互为镜像，测试同套用例）。
bool isLoopbackHost(String hostname) {
  final h = hostname.toLowerCase();
  return h == 'localhost' || h == '127.0.0.1' || h == '::1' || h == '[::1]';
}

String rewriteLoopbackUrl(String rawUrl, String currentHost) {
  final url = rawUrl.trim();
  final host = currentHost.trim().toLowerCase();
  if (!url.startsWith('http://') && !url.startsWith('https://')) return url;
  if (host.isEmpty || isLoopbackHost(host)) return url;
  final uri = Uri.tryParse(url);
  if (uri == null || !uri.hasScheme || !isLoopbackHost(uri.host)) return url;
  // replace 只换 host：scheme / port / path / query 原样保留。
  return uri.replace(host: host).toString();
}

/// 解析登记条目最终要交给浏览器的 URL。
///
/// 单机作用域：相对路径（/docs/…、/artifacts/…）拼到当前服务器 origin 并附
/// token（同源凭据安全）；绝对 http(s) URL 打开前做 loopback host 改写，绝不
/// 附带 token，避免把服务器凭据泄露给第三方 host。
///
/// 机器作用域：资源根（/artifacts|/services|/plugins）由目标电脑 origin 提供；
/// loopback 绝对地址把 host 换成**目标电脑**的 host（端口、协议、路径保持），
/// 与单机用入口 host 改写对称；其它相对路径交给 [SettingsService.machinePageUrl]
/// 带上 machine 参数开入口页面。返回 null 表示目标 origin 未知 —— 调用方必须
/// 提示不可用，绝不能回落到入口电脑地址。
@visibleForTesting
Uri? docsRegistryEntryUri(SettingsService settings, DocsRegistryEntry e) {
  if (settings.isMachineScoped) {
    if (settings.isMachineResourcePath(e.url)) {
      return settings.machineResourceUrl(e.url);
    }
    final absolute = e.url.startsWith('http://') ||
        e.url.startsWith('https://');
    if (absolute) {
      final uri = Uri.tryParse(e.url);
      if (uri != null && isLoopbackHost(uri.host)) {
        final machineHost = Uri.tryParse(settings.machineOrigin)?.host ?? '';
        if (machineHost.isEmpty) return null;
        return Uri.parse(rewriteLoopbackUrl(e.url, machineHost));
      }
      return Uri.parse(e.url);
    }
    final page = settings.machinePageUrl(e.url);
    return page == null ? null : Uri.parse(page);
  }
  final remote = settings.machineResourceUrl(e.url);
  if (remote != null) return remote;
  if (e.url.startsWith('http://') || e.url.startsWith('https://')) {
    final serverHost = Uri.tryParse(settings.buildHttpUrl('/'))?.host ?? '';
    return Uri.parse(rewriteLoopbackUrl(e.url, serverHost));
  }
  final token = settings.token.trim();
  return Uri.parse(settings.buildHttpUrl(e.url)).replace(
    queryParameters: {
      ...?Uri.tryParse(e.url)?.queryParameters,
      if (token.isNotEmpty) 'token': token,
    },
  );
}

/// 打开一个登记条目，返回是否成功交给系统浏览器。解析规则见
/// [docsRegistryEntryUri]。
///
/// 服务与文档页与「本目录产物」页共用这一份实现 —— 两个页面点同一条登记
/// 必须得到同一种打开行为（改写规则只写一次）。
Future<bool> openDocsRegistryEntry(
  SettingsService settings,
  DocsRegistryEntry e,
) async {
  final uri = docsRegistryEntryUri(settings, e);
  if (uri == null) return false;
  try {
    return await launchUrl(uri, mode: LaunchMode.externalApplication);
  } catch (_) {
    return false;
  }
}

/// 服务与文档 (Docs & web-services registry)。镜像网页管理台 /manage 的同名
/// 面板：agent 发布的网页/文件（7 天清理，置顶豁免）+ 手动登记的本地 Web
/// 服务（探活状态、启停、日志）。后端契约见 src/docs-registry.js。
class DocsRegistryScreen extends StatefulWidget {
  final SettingsService settings;

  /// Tests inject a MockClient; production leaves it null.
  final http.Client? httpClient;
  const DocsRegistryScreen({super.key, required this.settings, this.httpClient});

  @override
  State<DocsRegistryScreen> createState() => _DocsRegistryScreenState();
}

/// 列表的排列方式：按时间（服务端的永久→置顶→最新）或按目录分组。
enum DocsScope { time, dir }

class _DocsRegistryScreenState extends State<DocsRegistryScreen> {
  /// 排列方式是个纯 UI 选择，落盘在本地（同一个 key 跨启动沿用）。
  static const String _scopePrefsKey = 'multicc_docs_scope';

  late final ManageService _manage = ManageService(
    settings: widget.settings,
    httpClient: widget.httpClient,
  );

  List<DocsRegistryEntry> _entries = [];
  bool _loading = true;
  String? _error;
  DocsScope _scope = DocsScope.time;

  /// Ids with an in-flight action (start/stop/log) — their buttons disable.
  final Set<String> _busyIds = {};

  Timer? _poll;
  bool _inflight = false;

  @override
  void initState() {
    super.initState();
    _refresh();
    _restoreScope();
    // 服务状态是活的：页面在栈顶时每 5s 静默重拉（服务端 30s TCP 探活的
    // 读取端），与 web 面板「可见才拉」一致。
    _poll = Timer.periodic(const Duration(seconds: 5), (_) {
      if (!mounted) return;
      if (ModalRoute.of(context)?.isCurrent == false) return;
      _refresh(silent: true);
    });
  }

  @override
  void dispose() {
    _poll?.cancel();
    super.dispose();
  }

  /// 读回上次选的排列方式。prefs 不可用（测试/平台限制）就保持默认的按时间，
  /// 绝不因为一个展示偏好让整页起不来。
  Future<void> _restoreScope() async {
    try {
      final prefs = await SharedPreferences.getInstance();
      final saved = prefs.getString(_scopePrefsKey);
      if (!mounted || saved != 'dir') return;
      setState(() => _scope = DocsScope.dir);
    } catch (_) {}
  }

  void _setScope(DocsScope next) {
    if (_scope == next) return;
    setState(() => _scope = next);
    SharedPreferences.getInstance()
        .then((prefs) => prefs.setString(_scopePrefsKey, next.name))
        .catchError((_) => false);
  }

  Future<void> _refresh({bool silent = false}) async {
    if (_inflight) return;
    _inflight = true;
    if (!silent) {
      setState(() {
        // Only spin on first load — later manual refreshes keep the list.
        _loading = _entries.isEmpty;
        _error = null;
      });
    }
    try {
      final entries = await _manage.fetchDocsRegistry();
      if (!mounted) return;
      setState(() {
        _entries = entries;
        _error = null;
        _loading = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        // 静默轮询失败且手里已有数据：保留列表，不打断用户。
        if (!silent || _entries.isEmpty) _error = '$e';
      });
    } finally {
      _inflight = false;
    }
  }

  void _snack(String msg, {bool isError = false}) {
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(msg),
        backgroundColor: isError ? AppColors.danger : null,
      ),
    );
  }

  /// 打开条目 —— 见 [openDocsRegistryEntry]（与「本目录产物」页同一份实现）。
  Future<void> _open(DocsRegistryEntry e) async {
    final ok = await openDocsRegistryEntry(widget.settings, e);
    if (ok) return;
    // 目标电脑 origin 未知时不要提示成「打开失败再试一次」：那条路根本不该
    // 回落到入口电脑。
    final unavailable =
        widget.settings.isMachineResourcePath(e.url) &&
        widget.settings.machineResourceUrl(e.url) == null;
    _snack(
      t(unavailable ? 'airMachinesUnavailable' : 'openBrowserFailed'),
      isError: true,
    );
  }

  Future<void> _togglePin(DocsRegistryEntry e) async {
    try {
      await _manage.updateDocsEntry(e.id, pinned: !e.pinned);
      await _refresh(silent: true);
    } catch (err) {
      _snack('$err', isError: true);
    }
  }

  /// 永久保留开关。与置顶完全独立：置顶只影响排序，永久保留是唯一的
  /// 「永不被回收」承诺（后端 src/docs-registry.js 的 keep-list 只认它）。
  Future<void> _togglePermanent(DocsRegistryEntry e) async {
    try {
      await _manage.updateDocsEntry(e.id, permanent: !e.permanent);
      _snack(t(e.permanent ? 'docsregPermanentOff' : 'docsregPermanentOn'));
      await _refresh(silent: true);
    } catch (err) {
      _snack('$err', isError: true);
    }
  }

  Future<void> _delete(DocsRegistryEntry e) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: Text(t('delete')),
        content: Text(t('docsregConfirmDelete', {'title': e.title})),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialogContext, false),
            child: Text(t('cancel'), style: const TextStyle(color: AppColors.muted)),
          ),
          TextButton(
            onPressed: () => Navigator.pop(dialogContext, true),
            child: Text(t('delete'), style: const TextStyle(color: AppColors.danger)),
          ),
        ],
      ),
    );
    if (ok != true) return;
    try {
      await _manage.deleteDocsEntry(e.id);
      _snack(t('docsregDeleted'));
      await _refresh(silent: true);
    } catch (err) {
      _snack('$err', isError: true);
    }
  }

  Future<void> _svcAction(DocsRegistryEntry e, String action) async {
    setState(() => _busyIds.add(e.id));
    try {
      if (action == 'start') {
        await _manage.startDocsService(e.id);
        _snack(t('docsregStarted'));
      } else {
        await _manage.stopDocsService(e.id);
        _snack(t('docsregStopped'));
      }
    } catch (err) {
      _snack('$err', isError: true);
    } finally {
      if (mounted) setState(() => _busyIds.remove(e.id));
      await _refresh(silent: true);
    }
  }

  Future<void> _showLog(DocsRegistryEntry e) async {
    setState(() => _busyIds.add(e.id));
    String log;
    try {
      log = await _manage.fetchDocsServiceLog(e.id);
    } catch (err) {
      _snack('$err', isError: true);
      if (mounted) setState(() => _busyIds.remove(e.id));
      return;
    }
    if (!mounted) return;
    setState(() => _busyIds.remove(e.id));
    await showDialog<void>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: Text(
          '${e.title} · ${t('docsregLog')}',
          style: const TextStyle(fontSize: 15),
        ),
        content: SizedBox(
          width: double.maxFinite,
          child: SingleChildScrollView(
            child: SelectableText(
              log.isEmpty ? '(no log yet)' : log,
              style: const TextStyle(
                color: AppColors.text,
                fontSize: 12,
                fontFamily: 'monospace',
                height: 1.45,
              ),
            ),
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialogContext),
            child: Text(t('close')),
          ),
        ],
      ),
    );
  }

  Future<void> _openAddSheet() async {
    final saved = await showModalBottomSheet<bool>(
      context: context,
      isScrollControlled: true,
      backgroundColor: AppColors.panel,
      shape: const RoundedRectangleBorder(
        borderRadius: BorderRadius.vertical(top: Radius.circular(18)),
      ),
      builder: (_) => _AddServiceSheet(manage: _manage),
    );
    if (saved == true) {
      _snack(t('docsregAdded'));
      await _refresh(silent: true);
    }
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      backgroundColor: AppColors.bg,
      appBar: AppBar(
        leading: const NamedBackButton(),
        leadingWidth: 110,
        title: Text(t('docsServices')),
        actions: [
          IconButton(
            icon: const Icon(Icons.refresh_rounded, color: AppColors.muted),
            tooltip: t('refresh'),
            onPressed: _loading ? null : _refresh,
          ),
        ],
      ),
      floatingActionButton: FloatingActionButton.extended(
        onPressed: _openAddSheet,
        backgroundColor: AppColors.accentDark,
        foregroundColor: const Color(0xFFffffff),
        icon: const Icon(Icons.playlist_add_rounded),
        label: Text(t('docsregAddService')),
      ),
      body: _loading
          ? const Center(
              child: CircularProgressIndicator(color: AppColors.accent),
            )
          : _error != null
          ? _ErrorView(message: _error!, onRetry: () => _refresh())
          : Column(
              children: [
                _DocsScopeSwitch(scope: _scope, onChanged: _setScope),
                // RefreshIndicator 仍然包着真正滚动的那一层（切排列方式只是
                // 换里面的列表，下拉刷新与 5s 静默轮询都不受影响）。
                Expanded(
                  child: RefreshIndicator(
                    color: AppColors.accent,
                    backgroundColor: AppColors.panel,
                    onRefresh: () => _refresh(),
                    child: _list(),
                  ),
                ),
              ],
            ),
    );
  }

  Widget _entryCard(DocsRegistryEntry e) => _DocsEntryCard(
    entry: e,
    busy: _busyIds.contains(e.id),
    onOpen: () => _open(e),
    onTogglePin: () => _togglePin(e),
    onTogglePermanent: () => _togglePermanent(e),
    onDelete: () => _delete(e),
    onSvcAction: (action) => _svcAction(e, action),
    onLog: () => _showLog(e),
  );

  Widget _list() {
    if (_entries.isEmpty) {
      return ListView(
        children: const [
          SizedBox(height: 120),
          _EmptyView(icon: Icons.travel_explore_outlined),
        ],
      );
    }
    if (_scope == DocsScope.time) {
      // 按时间：服务端顺序原样（永久 → 置顶 → 最新），不在这里重排。
      return ListView.separated(
        padding: const EdgeInsets.fromLTRB(12, 12, 12, 96),
        itemCount: _entries.length,
        separatorBuilder: (_, __) => const SizedBox(height: 10),
        itemBuilder: (_, i) => _entryCard(_entries[i]),
      );
    }
    // 按目录：分组带标题，标题不能当分隔符跳过，所以这里换成一条拍平的
    // [组头条, 卡片…, 组头条, 卡片…] 列表 —— 间距由组头和卡片自己的
    // padding 出，不再用 separatorBuilder。
    return ListView(
      padding: const EdgeInsets.fromLTRB(12, 12, 12, 96),
      children: _groupedRows(),
    );
  }

  /// 按 entry.dir 分组。组序 = 服务端响应里首次出现的顺序（永久保留的条目
  /// 本来就在最前，含它的组自然靠前）；组内保持服务端顺序；dir 为空的行
  /// 垫底，归到「未归属目录」。
  List<Widget> _groupedRows() {
    final groups = <String, List<DocsRegistryEntry>>{};
    for (final e in _entries) {
      (groups[e.dir] ??= []).add(e);
    }
    final keys = groups.keys.where((k) => k.isNotEmpty).toList();
    if (groups.containsKey('')) keys.add('');
    return [
      for (final dir in keys) ...[
        _DirGroupHeader(dir: dir, count: groups[dir]!.length),
        for (final e in groups[dir]!)
          Padding(padding: const EdgeInsets.only(bottom: 10), child: _entryCard(e)),
      ],
    ];
  }
}

// ── Entry card ───────────────────────────────────────────────────────────────

/// 条目时间戳的展示格式（MM/DD HH:MM，本地时区）。与「本目录产物」页共用，
/// 两个页面上的同一时刻必须长得一样。
String docsEntryTimeLabel(String iso) {
  if (iso.isEmpty) return '';
  final d = DateTime.tryParse(iso)?.toLocal();
  if (d == null) return iso;
  String two(int n) => n.toString().padLeft(2, '0');
  return '${two(d.month)}/${two(d.day)} ${two(d.hour)}:${two(d.minute)}';
}

Color? _statusColor(String? status) => switch (status) {
  'up' => AppColors.codex,
  'down' => AppColors.faint,
  'starting' => AppColors.amber,
  _ => AppColors.muted,
};

/// 条目种类的图标。与「本目录产物」页共用一份表（那里过滤掉 service，
/// 但仍要有 page / file 两种区分）。
IconData docsEntryKindIcon(String kind) => switch (kind) {
  'file' => Icons.attach_file_rounded,
  'service' => Icons.language_rounded,
  _ => Icons.description_outlined,
};

// ── 排列方式切换（按时间 / 按目录）────────────────────────────────────────────

/// 列表顶部那道排列方式切换。形状与目录首页的 Chat / Terminal 切换
/// （`_DirectoryModeSwitch`，air_tasks_view.dart）一致：同一层描边容器里放
/// 两个等宽的选中态按钮，选中项用面板色 + 阴影浮起。
class _DocsScopeSwitch extends StatelessWidget {
  const _DocsScopeSwitch({required this.scope, required this.onChanged});

  final DocsScope scope;
  final ValueChanged<DocsScope> onChanged;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      container: true,
      label: t('docsScopeLabel'),
      child: Container(
        key: const ValueKey('docs-scope'),
        padding: const EdgeInsets.fromLTRB(12, 12, 12, 0),
        child: Container(
          padding: const EdgeInsets.all(3),
          decoration: BoxDecoration(
            color: AppColors.bg,
            border: Border.all(color: AppColors.line),
            borderRadius: BorderRadius.circular(10),
          ),
          child: Row(
            children: [
              _DocsScopeButton(
                keyName: 'docs-scope-time',
                icon: Icons.schedule_rounded,
                label: t('docsScopeTime'),
                selected: scope == DocsScope.time,
                onTap: () => onChanged(DocsScope.time),
              ),
              const SizedBox(width: 3),
              _DocsScopeButton(
                keyName: 'docs-scope-dir',
                icon: Icons.folder_outlined,
                label: t('docsScopeDir'),
                selected: scope == DocsScope.dir,
                onTap: () => onChanged(DocsScope.dir),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _DocsScopeButton extends StatelessWidget {
  const _DocsScopeButton({
    required this.keyName,
    required this.icon,
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final String keyName;
  final IconData icon;
  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final color = selected ? AppColors.accent : AppColors.muted;
    return Expanded(
      child: InkWell(
        key: ValueKey(keyName),
        onTap: onTap,
        borderRadius: BorderRadius.circular(8),
        child: Container(
          padding: const EdgeInsets.symmetric(vertical: 8),
          decoration: BoxDecoration(
            color: selected ? AppColors.panel : null,
            borderRadius: BorderRadius.circular(8),
            boxShadow: selected
                ? [
                    BoxShadow(
                      color: Colors.black.withValues(alpha: 0.06),
                      blurRadius: 6,
                      offset: const Offset(0, 2),
                    ),
                  ]
                : null,
          ),
          child: Row(
            mainAxisAlignment: MainAxisAlignment.center,
            children: [
              Icon(icon, size: 14, color: color),
              const SizedBox(width: 6),
              Text(
                label,
                style: TextStyle(
                  color: color,
                  fontSize: 12.5,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// 按目录视图的组头：目录名 + 该组条数，绝对路径做副行。组头只写目录，
/// 绝不重复组内某条目的标题（否则列表里会出现两处同样的文案）。
class _DirGroupHeader extends StatelessWidget {
  final String dir;
  final int count;
  const _DirGroupHeader({required this.dir, required this.count});

  @override
  Widget build(BuildContext context) {
    // 目录名取 dirName；空 dir（以及 normalizeDir 折成 '/' 这种没有名字的
    // 极端值）落到「未归属目录」。
    final base = DocsRegistryEntry.basename(dir);
    final name = base.isEmpty ? t('docsNoDir') : base;
    return Padding(
      padding: const EdgeInsets.fromLTRB(2, 8, 2, 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(
                dir.isEmpty ? Icons.help_outline_rounded : Icons.folder_outlined,
                size: 14,
                color: AppColors.muted,
              ),
              const SizedBox(width: 6),
              Flexible(
                child: Text(
                  name,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    color: AppColors.textBright,
                    fontSize: 12.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              const SizedBox(width: 6),
              Text(
                '$count',
                style: const TextStyle(color: AppColors.faint, fontSize: 11),
              ),
            ],
          ),
          if (dir.isNotEmpty)
            Padding(
              padding: const EdgeInsets.only(top: 2, left: 20),
              child: Text(
                dir,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(
                  color: AppColors.faint,
                  fontSize: 10.5,
                  fontFamily: 'monospace',
                ),
              ),
            ),
        ],
      ),
    );
  }
}

class _DocsEntryCard extends StatelessWidget {
  final DocsRegistryEntry entry;
  final bool busy;
  final VoidCallback onOpen;
  final VoidCallback onTogglePin;
  final VoidCallback onTogglePermanent;
  final VoidCallback onDelete;
  final ValueChanged<String> onSvcAction;
  final VoidCallback onLog;

  const _DocsEntryCard({
    required this.entry,
    required this.busy,
    required this.onOpen,
    required this.onTogglePin,
    required this.onTogglePermanent,
    required this.onDelete,
    required this.onSvcAction,
    required this.onLog,
  });

  @override
  Widget build(BuildContext context) {
    final e = entry;
    final card = Container(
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
              Icon(docsEntryKindIcon(e.kind), size: 18, color: AppColors.muted),
              if (e.isService) ...[
                const SizedBox(width: 8),
                Container(
                  width: 8,
                  height: 8,
                  decoration: BoxDecoration(
                    color: _statusColor(e.status),
                    shape: BoxShape.circle,
                  ),
                ),
                const SizedBox(width: 6),
                Text(
                  t('docsregStatus_${e.status ?? 'unknown'}'),
                  style: TextStyle(
                    color: _statusColor(e.status),
                    fontSize: 11.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ],
              const SizedBox(width: 8),
              Expanded(
                child: InkWell(
                  onTap: onOpen,
                  borderRadius: BorderRadius.circular(6),
                  child: Row(
                    children: [
                      Flexible(
                        child: Text(
                          e.title,
                          style: const TextStyle(
                            color: AppColors.blue,
                            decoration: TextDecoration.underline,
                            decorationColor: AppColors.lineStrong,
                            fontSize: 14.5,
                            fontWeight: FontWeight.w600,
                          ),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                      const SizedBox(width: 4),
                      const Icon(
                        Icons.open_in_new_rounded,
                        size: 13,
                        color: AppColors.faint,
                      ),
                    ],
                  ),
                ),
              ),
              if (e.pinned)
                const Padding(
                  padding: EdgeInsets.only(left: 6),
                  child: Icon(
                    Icons.push_pin_rounded,
                    size: 13,
                    color: AppColors.amber,
                  ),
                ),
              // 🔒 永久保留：与置顶徽标、已过期徽标同排，用同一套描边 chip。
              if (e.permanent)
                Container(
                  margin: const EdgeInsets.only(left: 6),
                  padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 1),
                  decoration: BoxDecoration(
                    border: Border.all(color: AppColors.accent.withValues(alpha: 0.4)),
                    borderRadius: BorderRadius.circular(10),
                  ),
                  child: const Text('🔒', style: TextStyle(fontSize: 10.5)),
                ),
              if (e.expired)
                Container(
                  margin: const EdgeInsets.only(left: 6),
                  padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
                  decoration: BoxDecoration(
                    border: Border.all(color: AppColors.amber.withValues(alpha: 0.4)),
                    borderRadius: BorderRadius.circular(10),
                  ),
                  child: Text(
                    t('docsregExpired'),
                    style: const TextStyle(color: AppColors.amber, fontSize: 10.5),
                  ),
                ),
            ],
          ),
          const SizedBox(height: 5),
          Text(
            [
              e.url,
              if (e.isService && e.port != null) ':${e.port}',
              if (e.sessionId.isNotEmpty) e.sessionId,
              docsEntryTimeLabel(e.createdAt),
            ].join(' · '),
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: const TextStyle(
              color: AppColors.faint,
              fontSize: 11,
              fontFamily: 'monospace',
            ),
          ),
          const Divider(height: 14, color: AppColors.line),
          Row(
            mainAxisAlignment: MainAxisAlignment.end,
            children: [
              if (e.isService) ...[
                TextButton.icon(
                  onPressed: busy ? null : onLog,
                  icon: const Icon(
                    Icons.article_outlined,
                    size: 16,
                    color: AppColors.muted,
                  ),
                  label: Text(
                    t('docsregLog'),
                    style: const TextStyle(color: AppColors.muted, fontSize: 12.5),
                  ),
                ),
                if (e.canStop)
                  TextButton.icon(
                    onPressed: busy ? null : () => onSvcAction('stop'),
                    icon: const Icon(
                      Icons.stop_circle_outlined,
                      size: 17,
                      color: AppColors.danger,
                    ),
                    label: Text(
                      t('docsregStop'),
                      style: const TextStyle(color: AppColors.danger, fontSize: 12.5),
                    ),
                  )
                else
                  TextButton.icon(
                    // 无 startCmd 的服务无法从面板启动：按钮保留但禁用，
                    // tooltip 说明原因（与 web 一致）。
                    onPressed: (busy || !e.canStart) ? null : () => onSvcAction('start'),
                    icon: Icon(
                      Icons.play_arrow_rounded,
                      size: 18,
                      color: e.canStart ? AppColors.codex : AppColors.faint,
                    ),
                    label: Text(
                      t('docsregStart'),
                      style: TextStyle(
                        color: e.canStart ? AppColors.codex : AppColors.faint,
                        fontSize: 12.5,
                      ),
                    ),
                  ),
              ],
              // 永久保留与置顶是两个独立开关：前者是唯一的「永不被回收」
              // 承诺（7 天清理 + 注册表淘汰都只认它），后者只管排序。
              IconButton(
                key: ValueKey('docsreg-permanent-${e.id}'),
                onPressed: onTogglePermanent,
                icon: Icon(
                  e.permanent ? Icons.lock : Icons.lock_outline,
                  size: 17,
                  color: e.permanent ? AppColors.accent : AppColors.muted,
                ),
                tooltip: t(
                  e.permanent ? 'artifactKeepForeverOff' : 'artifactKeepForever',
                ),
              ),
              IconButton(
                onPressed: onTogglePin,
                icon: Icon(
                  e.pinned ? Icons.push_pin_rounded : Icons.push_pin_outlined,
                  size: 17,
                  color: e.pinned ? AppColors.amber : AppColors.muted,
                ),
                tooltip: t(e.pinned ? 'docsregUnpin' : 'docsregPin'),
              ),
              IconButton(
                onPressed: onDelete,
                icon: const Icon(
                  Icons.delete_outline_rounded,
                  size: 18,
                  color: AppColors.danger,
                ),
                tooltip: t('delete'),
              ),
            ],
          ),
        ],
      ),
    );
    // 已过期的 artifact 登记整卡降透明度（内容已清理，仅剩登记）。
    return e.expired ? Opacity(opacity: 0.55, child: card) : card;
  }
}

// ── Add-service bottom sheet ─────────────────────────────────────────────────

class _AddServiceSheet extends StatefulWidget {
  final ManageService manage;
  const _AddServiceSheet({required this.manage});

  @override
  State<_AddServiceSheet> createState() => _AddServiceSheetState();
}

class _AddServiceSheetState extends State<_AddServiceSheet> {
  late final TextEditingController _title;
  late final TextEditingController _url;
  late final TextEditingController _startCmd;
  late final TextEditingController _cwd;
  bool _saving = false;
  String? _err;

  @override
  void initState() {
    super.initState();
    _title = TextEditingController();
    _url = TextEditingController();
    _startCmd = TextEditingController();
    _cwd = TextEditingController();
  }

  @override
  void dispose() {
    _title.dispose();
    _url.dispose();
    _startCmd.dispose();
    _cwd.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    final title = _title.text.trim();
    final url = _url.text.trim();
    if (title.isEmpty) return setState(() => _err = t('docsregAddTitle'));
    final urlOk = url.startsWith('/') ||
        url.startsWith('http://') ||
        url.startsWith('https://');
    if (!urlOk) return setState(() => _err = t('docsregAddUrl'));
    setState(() {
      _saving = true;
      _err = null;
    });
    try {
      await widget.manage.registerDocsService(
        title: title,
        url: url,
        startCmd: _startCmd.text,
        cwd: _cwd.text,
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
  }

  @override
  Widget build(BuildContext context) {
    final bottom = MediaQuery.of(context).viewInsets.bottom;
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
                decoration: BoxDecoration(
                  color: AppColors.line,
                  borderRadius: BorderRadius.circular(2),
                ),
              ),
            ),
            Text(
              t('docsregAddService'),
              style: const TextStyle(
                color: AppColors.textBright,
                fontSize: 16,
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(height: 16),
            _FieldLabel(t('docsregAddTitle')),
            _input(_title),
            const SizedBox(height: 14),
            _FieldLabel(t('docsregAddUrl')),
            _input(_url, mono: true),
            const SizedBox(height: 14),
            _FieldLabel(t('docsregAddCmd')),
            _input(_startCmd, mono: true),
            const SizedBox(height: 14),
            _FieldLabel(t('docsregAddCwd')),
            _input(_cwd, mono: true),
            if (_err != null) ...[
              const SizedBox(height: 10),
              Text(
                _err!,
                style: const TextStyle(color: AppColors.danger, fontSize: 12.5),
              ),
            ],
            const SizedBox(height: 18),
            Row(
              children: [
                Expanded(
                  child: SizedBox(
                    height: 46,
                    child: OutlinedButton(
                      onPressed: _saving ? null : () => Navigator.pop(context),
                      style: OutlinedButton.styleFrom(
                        side: const BorderSide(color: AppColors.lineStrong),
                      ),
                      child: Text(
                        t('cancel'),
                        style: const TextStyle(color: AppColors.muted),
                      ),
                    ),
                  ),
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: SizedBox(
                    height: 46,
                    child: ElevatedButton(
                      onPressed: _saving ? null : _save,
                      child: _saving
                          ? const SizedBox(
                              width: 20,
                              height: 20,
                              child: CircularProgressIndicator(
                                strokeWidth: 2,
                                color: Color(0xFFffffff),
                              ),
                            )
                          : Text(t('add')),
                    ),
                  ),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }

  Widget _input(TextEditingController c, {bool mono = false}) => TextField(
    controller: c,
    style: TextStyle(
      color: AppColors.text,
      fontSize: 14,
      fontFamily: mono ? 'monospace' : null,
    ),
    decoration: sheetInputDecoration(hint: ''),
  );
}

class _FieldLabel extends StatelessWidget {
  final String text;
  const _FieldLabel(this.text);
  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.only(bottom: 6, left: 2),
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

// ── Shared small views ───────────────────────────────────────────────────────

class _EmptyView extends StatelessWidget {
  final IconData icon;
  const _EmptyView({required this.icon});
  @override
  Widget build(BuildContext context) => Center(
    child: Padding(
      padding: const EdgeInsets.symmetric(horizontal: 40),
      child: Column(
        children: [
          Icon(icon, size: 46, color: AppColors.faint),
          const SizedBox(height: 14),
          Text(
            t('docsregEmpty'),
            textAlign: TextAlign.center,
            style: const TextStyle(
              color: AppColors.muted,
              fontSize: 12.5,
              height: 1.6,
            ),
          ),
        ],
      ),
    ),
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
          Text(
            message,
            textAlign: TextAlign.center,
            style: const TextStyle(
              color: AppColors.muted,
              fontSize: 13,
              height: 1.5,
            ),
          ),
          const SizedBox(height: 16),
          OutlinedButton(
            onPressed: onRetry,
            style: OutlinedButton.styleFrom(
              side: const BorderSide(color: AppColors.lineStrong),
            ),
            child: Text(t('retry'), style: const TextStyle(color: AppColors.accent)),
          ),
        ],
      ),
    ),
  );
}
