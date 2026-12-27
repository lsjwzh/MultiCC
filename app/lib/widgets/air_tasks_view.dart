import '../screens/air_employees_screen.dart';
import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:http/http.dart' as http;
import 'package:provider/provider.dart';
import 'package:url_launcher/url_launcher.dart';

import '../i18n.dart';
import '../models/message.dart';
import '../providers/session_manager.dart';
import '../screens/docs_registry_screen.dart';
import '../screens/directory_artifacts_screen.dart';
import '../screens/memo_screen.dart';
import '../screens/aux_screen.dart';
import '../screens/memory_graph_screen.dart';
import '../screens/push_settings_screen.dart';
import '../screens/settings_screen.dart';
import '../screens/setup_screen.dart';
import '../screens/task_graph_screen.dart';
import '../screens/terminal_screen.dart';
import '../services/air_service.dart';
import '../services/air_sync_service.dart';
import '../services/connection_diagnostic_service.dart';
import '../services/session_service.dart';
import '../services/settings_service.dart';
import '../services/update_service.dart';
import '../theme.dart';
import '../utils/format.dart';
import 'air/air_console.dart';
import 'air/air_directory_schedules.dart';
import 'air/air_directory_search.dart';
import 'air/air_directory_task_panel.dart';
import 'air/air_destinations.dart';
import 'air/air_git_push_sheet.dart';
import 'air/air_dirty_files_sheet.dart';
import 'air/air_fleet_sharing.dart';
import 'air/air_new_task_sheet.dart';
import 'air/air_ops.dart';
import 'air/air_ops_store.dart';
import 'air/air_palette.dart';
import 'air/air_panels.dart';
import 'air/air_schedules.dart';
import 'hook_list_view.dart';
import 'air/air_sidebar.dart';
import 'air/air_task_config.dart';
import 'air/air_task_details.dart';
import 'run_config/run_config_sheet.dart' show runSubagentSyncAfterSave;
import 'air/air_task_status.dart';
import 'air/air_task_actions.dart';
import 'air/air_workspace_card.dart';
import 'air/air_mobile_workspace.dart';
import 'air/air_mobile_setup.dart';
import '../screens/air_settings_screen.dart';
import '../screens/machine_settings_screen.dart';
import 'create_session_dialog.dart';
import 'connection_diagnostic_banner.dart';
import 'computer_spaces_shell.dart';

import 'tour_overlay.dart';
import 'workspace_navigation_drawer.dart';

part 'air/air_mobile_shell.dart';
part 'air/air_tasks_view_actions.dart';
part 'air/air_tasks_view_sync.dart';

/// Air 的移动端首页：目录优先，任务是行，对话开在自己的聊天页里。
///
/// 这一层是 Web `public/air.html` 的壳：左侧边栏（[AirSidebar]）、任务头部
/// （☰ / 面包屑 / 标题 / 状态 / ⋯）和两块主区 —— 目录库（[AirDirectoryLibrary]）
/// 与当前目录（统计 + 最近任务 + 快捷创建 `AirQuickComposer`）。数据仍走同一个
/// 摘要索引的分页与增量接口，目录和任务继续使用同一套模型。
class AirTasksView extends StatefulWidget {
  final SettingsService settings;
  final http.Client? httpClient;
  final VoidCallback? onSwitchServer;

  /// 「更多与系统」里那些已经有原生页面的入口（定时任务、服务与文档…）交给宿主
  /// 决定怎么开——Air 只负责列出来。
  final ValueChanged<WorkspaceDestination>? onOpenDestination;

  /// 机器级语音通话。原生独占：麦克风要 HTTPS，Web 侧没有这一页，所以由宿主
  /// 提供；宿主不提供时侧栏就不显示这一行。
  final VoidCallback? onOpenVoiceCall;

  /// ☰ 按下之后、抽屉拉开之前的这一步。
  ///
  /// 抽屉是这一层 Scaffold 的，而打开着的对话浮层挂在它上面（宿主把它叠在外层
  /// Stack 里）—— 不先把浮层让开，抽屉就拉在浮层底下，屏幕上什么也看不到。宿主
  /// 知道当前开着的是哪一层、也知道它什么时候滑完，所以这件事交给宿主；这里只负责
  /// 等它回来再开抽屉。不提供 = 直接开。
  final Future<void> Function()? beforeOpenNavigation;
  final ConnectionDiagnosticService? diagnosticService;

  const AirTasksView({
    super.key,
    required this.settings,
    this.httpClient,
    this.diagnosticService,
    this.onSwitchServer,
    this.onOpenDestination,
    this.onOpenVoiceCall,
    this.beforeOpenNavigation,
  });

  @override
  State<AirTasksView> createState() => _AirTasksViewState();
}

/// Air 首页主区里的几页，同一层，共用同一条页头（含左上角的 ☰）。
///
/// `console` 是控制台 —— Web 那边它也是主区域里的一页（`?view=overview`），不是
/// 盖在别处的一层。App 从前把它做成一条 push 的路由，于是左上角长出一颗返回
/// 箭头，跟别的页不是一路；现在它回到主区里来，页头就只剩同一颗 ☰ 了。
///
/// 手机上原来还有一页「最近任务」（recent），已并进控制台下段的整份清单，这里不再
/// 有这一页。
enum _AirMode { console, tasks, library, schedules }

/// 目录首页顶部那道切换（Web `public/air.html` 的 `#directory-mode`）。
///
/// [chat] = 任务与对话（默认），[terminal] = **本目录**的终端会话。两类东西一次
/// 只显示一种 —— 终端不混进任务清单，任务行也不混进终端列表。
enum _DirectoryMode { chat, terminal }

class _AirTasksViewState extends State<AirTasksView>
    with WidgetsBindingObserver, _AirTasksViewActions {
  @override
  late final AirService _service = AirService(
    settings: widget.settings,
    httpClient: widget.httpClient,
  );
  late final AirOpsStore _ops = AirOpsStore(
    settings: widget.settings,
    httpClient: widget.httpClient,
  );
  final _scaffoldKey = GlobalKey<ScaffoldState>();
  final _mobileSchedules = GlobalKey<AirSchedulePanelState>();
  final _mobileHooks = GlobalKey<HookListViewState>();
  bool _mobileHooksTab = false; // 定时任务页的「触发器任务」分页
  final _mobileSetup = GlobalKey<AirMobileSetupState>();
  void _updateMobile(VoidCallback change) => setState(change);
  // 新手引导（Web `public/tour.js`）落在首页的那两步：第 1 步圈目录库的
  // 「添加」，第 2 步圈输入区。见 [TourOverlay]。
  final _tourKey = GlobalKey<TourOverlayState>();
  final _tourLibraryKey = GlobalKey();
  final _tourComposerKey = GlobalKey();
  bool _tourStarted = false;
  AirLocalStore? _store;
  @override
  AirSnapshot? _data;
  AirCreateAttempt? _attempt;

  /// 上一次 [_createFromComposer] 交出去的那份草稿有没有归属 —— 整条链路成了，
  /// 或者任务建出来了只是第一条消息没确认送达，两种都算「交出去了」。承载它的弹层
  /// （侧栏那颗「＋ 新任务」）靠它决定收不收：这两种情况都不该再把那一层留在屏幕上
  /// （同 Web 的 closeNewTaskComposer，两条路径都关）。真是一个任务都没建起来时它是
  /// false，弹层留着、草稿还在输入框里，重试就是原样再点一次。
  bool _lastCreateHandedOff = false;
  late String? _directoryId = widget.settings.machineDirectoryId;
  String _error = '';
  String _lastCreateError = '';
  bool _capacityError = false;
  ConnectionDiagnosticService? _ownedDiagnosticService;
  ConnectionDiagnosticReport? _connectionDiagnostic;
  bool _diagnosingConnection = false;
  int _diagGen = 0;
  DateTime? _lastDiagAt;
  static const Duration _autoDiagCooldown = Duration(seconds: 30);
  bool _loading = false, _submitting = false, _foreground = true;
  bool _openingTerminal = false;
  bool _reclaiming = false;
  bool _pushing = false;
  bool _committing = false;
  final _taskSearch = TextEditingController();
  late final _directorySearch = AirDirectorySearch(_service)
    ..addListener(_searchChanged);
  bool _fullText = true;
  String _taskQuery = '';
  AirDirectoryTaskFilter _taskStatus = AirDirectoryTaskFilter.open;
  AirDirectoryTaskSort _taskSort = AirDirectoryTaskSort.message;

  /// 清单一页摆多少条。翻页之后不再有「越滚越长的清单」，页大小就是「一屏能读
  /// 完、不用一直滚」的那个数。
  static const _tasksPageSize = 20;

  /// 现在第几页（从 1 起）。换目录、改筛选、改搜索都回到第 1 页 —— 换了条件还停
  /// 在第 7 页，看到的往往是空的。
  int _tasksPage = 1;
  final _taskPageScroll = ScrollController();

  /// 分页时被钉住的那个表头。只为一件事：换页之后把表头带回视野（同 Web 的
  /// `MultiCCAirTaskPager.go()`）—— 人是在页尾点「下一页」的，不回滚就只能看到
  /// 新页的尾巴。滚动口本身从 [_taskPageScroll] 的 position 上取，不用另挂 key。
  final _taskHeadKey = GlobalKey();

  /// 打开 Air 就落在控制台（Web 那边裸 `/air` 也落这一页）。第一眼要看到的是
  /// 「有什么在跑、有什么在等我」，而不是某一个目录里的对话。
  late _AirMode _mode = widget.settings.machineDirectoryId == null ? _AirMode.console : _AirMode.tasks;
  // 手机控制台下段清单按哪个目录看（null = 全部项目）。这只是那一页的筛选，不改
  // [_directoryId]（原「最近任务」页的目录筛选，两页合并后归控制台）。
  String? _mobileConsoleDir;

  /// 当前目录首页显示哪一类东西。默认 Chat（任务/对话），和 Web 一致；换一个
  /// 目录也回到 Chat —— 「默认还是 chat 模式」不该被上一次切到 Terminal 记住。
  _DirectoryMode _dirMode = _DirectoryMode.chat;
  String _clientVersion = '…';

  late final _sync = AirSyncService(
    _service,
    include: () => _store?.recentTasks ?? const [],
  )..addListener(_syncChanged);

  @override
  void initState() {
    super.initState();
    unawaited(
      UpdateService.currentVersion().then((version) {
        if (mounted) setState(() => _clientVersion = version);
      }),
    );
    WidgetsBinding.instance.addObserver(this);
    unawaited(_loadStore());
    _ops.start();
    _refresh();
    widget.settings.advancedMode.addListener(_onAdvancedModeChanged);
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    _foreground = state == AppLifecycleState.resumed;
    if (_foreground) {
      unawaited(_sync.resume().then<void>((_) {}, onError: (Object _) {}));
    } else {
      _sync.pause();
    }
  }

  /// 换页之后把表头带回视野（同 Web `MultiCCAirTaskPager.go()` 里那句
  /// `empty.scrollTop += heading.top - empty.top`）。
  ///
  /// 只在表头**还在滚动口下面**时才滚：它已经钉在顶上（甚至更上面）时位移是负的，
  /// 再滚一次会把人往回转，那是倒退不是复位。
  void _changeTaskPage(int value) {
    setState(() => _tasksPage = value);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      if (!_taskPageScroll.hasClients) return;
      final viewport =
          _taskPageScroll.position.context.storageContext.findRenderObject()
              as RenderBox?;
      final head =
          _taskHeadKey.currentContext?.findRenderObject() as RenderBox?;
      if (viewport == null ||
          head == null ||
          !viewport.hasSize ||
          !head.hasSize) {
        return;
      }
      final delta =
          head.localToGlobal(Offset.zero).dy -
          viewport.localToGlobal(Offset.zero).dy;
      if (delta <= 0.5) return;
      final position = _taskPageScroll.position;
      _taskPageScroll.jumpTo(
        (position.pixels + delta).clamp(
          position.minScrollExtent,
          position.maxScrollExtent,
        ),
      );
    });
  }

  void _onAdvancedModeChanged() {
    if (mounted) setState(() {});
  }

  @override
  void dispose() {
    _diagGen++;
    _ownedDiagnosticService?.close();
    _taskPageScroll.dispose();
    _directorySearch.dispose();
    _sync.dispose();
    _taskSearch.dispose();
    widget.settings.advancedMode.removeListener(_onAdvancedModeChanged);
    _service.close();
    _ops.dispose();
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  Future<void> _loadStore() async {
    final store = await AirLocalStore.load(scope: widget.settings.storageScope);
    if (!mounted) return;
    setState(() {
      _store = store;
      _taskSort = store.taskSort == 'visit'
          ? AirDirectoryTaskSort.visit
          : AirDirectoryTaskSort.message;
    });
    if (_sync.indexed && store.recentTasks.isNotEmpty) {
      _sync.page('include', {
        'status': 'all',
        'ids': store.recentTasks.take(50).join(','),
        'limit': 50,
      });
    }
  }

  @override
  Future<void> _refresh() => _refreshAir();

  /// 侧栏里的每一次点击都要先把抽屉收回去。这里不能用 `Navigator.pop`：抽屉不是
  /// 一条路由，首页又是栈底那一条，`canPop()` 会直接说「没得弹」。
  void _closeDrawer() => _scaffoldKey.currentState?.closeDrawer();

  /// ☰：先请宿主把浮层让开（对话），让开了再拉抽屉 —— 抽屉属于这一层
  /// Scaffold，浮层不滑落的话它会被压在上面盖住（见 [AirTasksView.beforeOpenNavigation]）。
  /// ScaffoldState 在 await 之前就取好：跨过 await 再碰 BuildContext 是不合法的。
  Future<void> _openNavigation(BuildContext drawerContext) async {
    final scaffold = Scaffold.of(drawerContext);
    final before = widget.beforeOpenNavigation;
    if (before != null) await before();
    if (!mounted) return;
    scaffold.openDrawer();
  }

  /// 引导只在首页真正拿到数据之后开一次。没走完就再进 App，autoStart 会接着上次
  /// 那一步（进度存在 SharedPreferences 里，键名跟 Web 一样）。
  void _maybeStartTour() {
    if (_tourStarted || _data == null) return;
    _tourStarted = true;
    _tourKey.currentState?.autoStart();
  }

  /// 引导走到第 1 步就摆出目录库，走到第 2 步摆回当前目录 —— Web 那两步的目标
  /// 分别在「新建目录」和「新建会话」上，App 里对应的是这两块。第 1 步圈的是
  /// 目录库那颗「添加」，不切过去的用户根本看不到它。
  void _onTourStep(int step) {
    if (step == 1 && _mode != _AirMode.library) {
      setState(() => _mode = _AirMode.library);
    } else if (step == 2 && _mode != _AirMode.tasks) {
      setState(() => _mode = _AirMode.tasks);
    }
  }

  void _selectDirectory(String dirId) {
    _directorySearch.reset();
    _closeDrawer();
    setState(() {
      _directoryId = dirId;
      _mode = _AirMode.tasks;
      // 每个目录都从 Chat 起步：切过去先看这个目录的活，终端是下一跳的事。
      _dirMode = _DirectoryMode.chat;
      _tasksPage = 1;
      _taskQuery = '';
      _taskStatus = AirDirectoryTaskFilter.open;
      _taskSearch.clear();
    });
  }

  SessionManager? _maybeSessionManager() {
    try {
      return context.read<SessionManager>();
    } on ProviderNotFoundException {
      return null;
    }
  }

  /// 点击后立即显示加载页，再解析可续接的会话；只读记录回到原来的会话。
  Future<void> _open(AirTask task) => _openTask(task.id);

  /// 按 id 打开任务对话。
  ///
  /// 列表之外还有一个入口会走到这里：任务图谱节点详情里的「在 Air 打开」
  /// （[_openTaskFromGraph]）—— 图谱是跨目录的，那一行不一定在当前目录的快照
  /// 里，所以打开这件事按 id 收口，不要求先能拿到 [AirTask]。
  Future<void> _openTask(String taskId) async {
    _tourKey.currentState?.handOffToChat();
    final mgr = context.read<SessionManager>();
    final task = _data?.tasks.where((task) => task.id == taskId).firstOrNull;
    final dirName = task != null
        ? (_data?.directoryOf(task.dirId)?.name ?? '')
        : '';
    final opened = await mgr.openChatAfterLoad(
      title: task?.title ?? t('chatOpeningTask'),
      dirName: dirName,
      load: () => _service.openTaskSession(
        taskId,
        cachedSession: (id) =>
            mgr.sessions.where((session) => session.id == id).firstOrNull,
      ),
    );
    if (mounted && opened) {
      unawaited(_store?.rememberTask(taskId));
      setState(() {});
    }
  }

  /// 重启一条终端（`POST /api/sessions/:id/restart`，只对终端有效）：杀掉 tmux 里的
  /// 进程、按这条会话当前的 CLI/Provider 重新 spawn。CLI 以全新对话重开（服务端会清
  /// cliSessionId），所以先问一句。它也是托管路由失联时的愈合路径。
  Future<void> _restartTerminal(AirSession session) async {
    final label = session.label;
    final confirmed = await _confirmTerminalAction(
      title: t('restart'),
      body: t('airTerminalRestartConfirm', {'label': label}),
      confirmLabel: t('restart'),
    );
    if (confirmed != true || !mounted) return;
    final mgr = context.read<SessionManager>();
    try {
      await mgr.restartSession(session.id);
      await _refresh();
    } catch (error) {
      if (mounted) {
        setState(
          () => _error = t('restartFailed', {'error': error.toString()}),
        );
      }
    }
  }

  /// 删一条终端会话（`DELETE /api/sessions/:id`）。
  ///
  /// 工作区里还有未提交改动 / 未合入的提交时，服务端按安全规则先拒绝（409 +
  /// reasons）——这时把风险说清楚再问一次，同意才带 force 重来；和 Web 那条删除、
  /// 以及目录任务行那颗删除同一个规矩。
  Future<void> _deleteTerminal(AirSession session) async {
    final label = session.label;
    final confirmed = await _confirmTerminalAction(
      title: t('deleteSessionConfirm'),
      body: t('deleteSessionBody', {'id': label}),
      confirmLabel: t('delete'),
    );
    if (confirmed != true || !mounted) return;
    final mgr = context.read<SessionManager>();
    try {
      await mgr.deleteSession(session.id);
      await _refresh();
    } on SessionDeleteBlockedException catch (blocked) {
      if (!mounted) return;
      final findings = [
        if (blocked.dirty) t('airDeleteRiskDirty'),
        if (blocked.unmerged) t('airDeleteRiskUnmerged'),
      ].join('\n');
      final forced = await _confirmTerminalAction(
        title: t('deleteTerminalRiskTitle'),
        body: t('deleteTerminalRiskBody', {'id': label, 'findings': findings}),
        confirmLabel: t('delete'),
      );
      if (forced != true || !mounted) return;
      try {
        await mgr.deleteSession(session.id, force: true);
        await _refresh();
      } catch (error) {
        if (mounted) setState(() => _error = error.toString());
      }
    } catch (error) {
      if (mounted) setState(() => _error = error.toString());
    }
  }

  /// 重命名一条终端（`PATCH /api/sessions/:id` 的 label）。服务端早就收这个字段
  /// （chat 那边用的是同一条），这里只负责问一句和把回执说出来。
  /// 留空 = 撤掉自定义名：服务端把空 label 存成 null，行文案退回 id。
  Future<void> _renameTerminal(AirSession session) async {
    final label = session.label;
    final controller = TextEditingController(
      text: label == session.id ? '' : label,
    );
    final next = await showDialog<String>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        backgroundColor: AppColors.panel,
        title: Text(
          t('airTerminalRenamePrompt', {'label': label}),
          style: const TextStyle(color: AppColors.text, fontSize: 15),
        ),
        content: TextField(
          controller: controller,
          autofocus: true,
          maxLength: 80,
          style: const TextStyle(color: AppColors.text, fontSize: 13),
          decoration: InputDecoration(
            hintText: session.id,
            hintStyle: const TextStyle(color: AppColors.faint),
            counterStyle: const TextStyle(color: AppColors.faint),
          ),
          onSubmitted: (value) => Navigator.of(dialogContext).pop(value),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(),
            child: Text(
              t('cancel'),
              style: const TextStyle(color: AppColors.muted),
            ),
          ),
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(controller.text),
            child: Text(
              t('save'),
              style: const TextStyle(
                color: AppColors.accent,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
        ],
      ),
    );
    if (next == null || !mounted) return;
    final mgr = context.read<SessionManager>();
    try {
      await mgr.renameSession(session.id, next.trim());
      await _refresh();
      if (mounted) {
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(SnackBar(content: Text(t('airTerminalRenamed'))));
      }
    } catch (error) {
      if (mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(
              t('airTerminalRenameFailed', {'error': error.toString()}),
            ),
          ),
        );
      }
    }
  }

  /// 复制 id。终端页地址、派发目标、报障定位都要这串随机 id，手抄必错。
  /// 「已复制」这句话必须是真的：Clipboard 抛了就老实说失败。
  Future<void> _copyTerminalId(AirSession session) async {
    try {
      await Clipboard.setData(ClipboardData(text: session.id));
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(t('airTerminalIdCopied', {'id': session.id}))),
      );
    } catch (_) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(t('airTerminalCopyIdFailed', {'id': session.id})),
        ),
      );
    }
  }

  Future<bool?> _confirmTerminalAction({
    required String title,
    required String body,
    required String confirmLabel,
  }) => showDialog<bool>(
    context: context,
    builder: (dialogContext) => AlertDialog(
      backgroundColor: AppColors.panel,
      title: Text(
        title,
        style: const TextStyle(color: AppColors.text, fontSize: 15),
      ),
      content: Text(
        body,
        style: const TextStyle(color: AppColors.text, fontSize: 13),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(dialogContext).pop(false),
          child: Text(
            t('cancel'),
            style: const TextStyle(color: AppColors.muted),
          ),
        ),
        TextButton(
          onPressed: () => Navigator.of(dialogContext).pop(true),
          child: Text(
            confirmLabel,
            style: const TextStyle(color: AppColors.danger),
          ),
        ),
      ],
    ),
  );

  /// Terminal 模式点开一行：直接用已知会话或快照字段立即可用，不等一次额外的
  /// `/api/sessions` 网络往返 —— `TerminalScreen` 要的就是 id 和 label。
  Future<void> _openTerminal(AirSession entry) async {
    _closeDrawer();
    if (_openingTerminal) return;
    _openingTerminal = true;
    try {
      final mgr = _maybeSessionManager();
      final session = mgr?.sessions.where((s) => s.id == entry.id).firstOrNull;
      final target = session ?? entry.toSession();
      if (!mounted) return;
      await Navigator.of(context).push(
        MaterialPageRoute<void>(
          builder: (_) =>
              TerminalScreen(settings: widget.settings, session: target),
        ),
      );
    } catch (error) {
      if (mounted) setState(() => _error = error.toString());
    } finally {
      _openingTerminal = false;
    }
  }

  /// 任务详情：Web Air 是右侧那一栏，手机上没有地方并排放，所以做成从下方升起
  /// 的一层。它自己拉 `/api/air/tasks/:id`，「进入对话」把这一层换成聊天页。
  Future<void> _openDetails(AirTask task) async {
    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      backgroundColor: AppColors.bg,
      shape: const RoundedRectangleBorder(
        borderRadius: BorderRadius.vertical(
          top: Radius.circular(AppColors.radiusPanel),
        ),
      ),
      builder: (sheetContext) => DraggableScrollableSheet(
        expand: false,
        initialChildSize: 0.82,
        maxChildSize: 0.94,
        minChildSize: 0.4,
        builder: (context, controller) => Column(
          children: [
            const SizedBox(height: 8),
            Container(
              width: 38,
              height: 4,
              decoration: BoxDecoration(
                color: AppColors.line,
                borderRadius: BorderRadius.circular(AppColors.radiusPill),
              ),
            ),
            Expanded(
              child: AirTaskDetailsPanel(
                taskId: task.id,
                service: _service,
                onOpenConversation: () {
                  Navigator.pop(sheetContext);
                  unawaited(_open(task));
                },
                onOpenSeparatedTask: (targetTaskId) {
                  Navigator.pop(sheetContext);
                  unawaited(() async {
                    await _refresh();
                    if (mounted) _openTaskById(task.dirId, targetTaskId);
                  }());
                },
                directories: _data?.directories ?? const <AirDirectory>[],
                dirId: task.dirId,
                task: task,
                todo: _data?.isTodo(task.id) ?? false,
                todoIgnored: _data?.isTodoIgnored(task.id) ?? false,
                onToggleTodo: () => _toggleTodo(task),
                onToggleIgnore: () => _toggleIgnore(task),
                onMarkAchieved: () => _markAchieved(task),
                // 归档/恢复只改这一条任务的状态：重拉快照，面板自己已经刷新过了。
                onTaskChanged: () => unawaited(_refresh()),
                // 移动之后这条任务属于别的目录了，所以先关掉这一层，再刷新并跟着
                // 挪过去 —— 和 Web 的 `navigate(chosen, taskId)` 一个意思。
                onTaskMoved: (dirId) {
                  Navigator.pop(sheetContext);
                  unawaited(() async {
                    await _refresh();
                    if (mounted) {
                      _selectDirectory(dirId);
                      _openTaskById(dirId, task.id);
                    }
                  }());
                },
                // 删除之后任务已经不存在，只能关掉面板：留在原处刷新的话，详情
                // 面板会去取一条已删掉的任务（Web 也是先离开再刷新）。
                onTaskRemoved: () {
                  Navigator.pop(sheetContext);
                  unawaited(_refresh());
                },
              ),
            ),
          ],
        ),
      ),
    );
  }

  /// 描述一段话就建一个任务，并把这段话作为第一条消息发出去。三步的顺序不能
  /// 换：角色绑定只对下一条消息生效，而下一条消息正是这一条（同 Web Air）。
  ///
  /// 在有 [SessionManager] 的完整应用壳内，点击提交后**立即**打开会话壳并在
  /// 会话内展示用户刚发出的首条消息与创建进度，不再卡在新建弹层或输入区等待网络
  /// 往返；失败时留在会话内提供一键重试、容量清理和「返回修改（保留草稿）」。
  Future<bool> _createFromComposer({
    String? targetDirectoryId,
    required String text,
    required String cli,
    required AirTaskRuntime runtime,
    required List<AirRoleBinding> roles,
    String? assigneeEmployeeId,
    Map<String, dynamic>? unattended,
  }) async {
    final dirId = targetDirectoryId ?? _directoryId;
    if (dirId == null || _submitting) return false;
    final rawTitle = text
        .split(RegExp(r'\n'))
        .firstWhere((line) => line.trim().isNotEmpty, orElse: () => text)
        .trim();
    final clippedTitle = rawTitle.length > 120
        ? rawTitle.substring(0, 120)
        : rawTitle;
    // 指纹要把线路也包进来：同一次重试（内容一模一样）沿用旧的幂等键，换了
    // 线路或角色再点就是另一次创建（同 Web Air 的 fingerprint）。
    _attempt = AirCreateAttempt.forFingerprint(
      '$dirId|$text|$cli|${runtime.summary}|'
      '${roles.map((r) => '${r.name}:${r.prompt}').join(',')}|'
      '${jsonEncode(unattended ?? const <String, dynamic>{})}|${assigneeEmployeeId ?? ''}',
      _attempt,
    );
    final attempt = _attempt!;
    final needsAgyAccount =
        runtime.agyAccountId.isNotEmpty &&
        (cli == 'agy' ||
            runtime.providerSelection?.candidates.any(
                  (row) => row.cli == 'agy',
                ) ==
                true);
    // 建任务成功之后可能还要补一次「同步到全部同 CLI 任务」或首条消息提示；
    // 先把 messenger 捏在手上。
    final messenger = ScaffoldMessenger.maybeOf(context);
    final mgr = _maybeSessionManager();

    // 完整应用壳：立刻进入会话并在会话内推进创建链路，不再阻塞在新建界面。
    if (mgr != null) {
      _tourKey.currentState?.handOffToChat();
      _attempt = null;
      _lastCreateHandedOff = true;
      setState(() {
        _error = '';
        _lastCreateError = '';
        _capacityError = false;
      });
      final dirName = _data?.directoryOf(dirId)?.name ?? '';
      String? created;
      var configured = false;
      unawaited(
        mgr.openChatAfterLoad(
          title: clippedTitle,
          dirName: dirName,
          initialUserText: text,
          initialUserClientMsgId: attempt.sendId,
          initialStatus: t('chatCreatingTask'),
          isCapacityError: (error) => error is AirTaskCapacityException,
          onOpenCapacityCleanup: () {
            if (!mounted) return;
            unawaited(
              showAirTaskRetentionDialog(
                context,
                service: _service,
                directoryId: dirId,
                onChanged: _refresh,
              ),
            );
          },
          onEditDraft: () {
            mgr.cancelPendingChatOpen();
            if (!mounted) return;
            unawaited(
              _newTask(
                preferDirectoryId: dirId,
                initialText: text,
                initialRuntime: runtime,
                initialRoles: roles,
                initialUnattended: unattended,
              ),
            );
          },
          loadTask: (updateStatus) async {
            if (created == null) {
              updateStatus(t('chatCreatingTask'));
              created = await _service.createTask(
                dirId: dirId,
                title: clippedTitle,
                clientMsgId: attempt.createId,
                assigneeEmployeeId: assigneeEmployeeId,
                cli: cli,
                runtime: runtime.toCreateBody(),
              );
              if (runtime.syncSubagentDefaults && messenger != null) {
                unawaited(
                  runSubagentSyncAfterSave(
                    messenger: messenger,
                    settings: widget.settings,
                    httpClient: widget.httpClient,
                    cli: cli,
                    subagent: runtime.subagent,
                  ),
                );
              }
            }
            final taskId = created!;
            if (!configured && (roles.isNotEmpty || needsAgyAccount)) {
              updateStatus(t('chatConfiguringTask'));
              await Future.wait([
                if (roles.isNotEmpty)
                  _service.updateRoles(
                    taskId,
                    expectedVersion: 0,
                    bindings: roles,
                    clientMsgId: '${attempt.createId}-roles',
                  ),
                if (needsAgyAccount)
                  _service.patchSessionCliAccounts(
                    taskId.startsWith('tsk_')
                        ? 'task-${taskId.substring(4)}'
                        : taskId,
                    {'agy': runtime.agyAccountId},
                  ),
              ]);
              configured = true;
            }
            updateStatus(t('chatSendingFirstMessage'));
            Object? firstMessageError;
            final sendFuture = _service
                .sendFirstMessage(
                  taskId: taskId,
                  text: text,
                  clientMsgId: attempt.sendId,
                  unattended: unattended,
                )
                .then<bool>(
                  (_) => true,
                  onError: (Object err) {
                    firstMessageError = err;
                    return false;
                  },
                );
            final sessionFuture = _service.openTaskSession(
              taskId,
              cachedSession: (id) =>
                  mgr.sessions.where((session) => session.id == id).firstOrNull,
            );
            final results = await Future.wait<Object?>([
              sendFuture,
              sessionFuture,
            ]);
            final firstMessageSent = results[0] == true;
            final session = results[1]! as Session;
            unawaited(_store?.rememberTask(taskId));
            unawaited(_refresh());
            if (!firstMessageSent && firstMessageError != null) {
              messenger?.showSnackBar(
                SnackBar(
                  content: Text('任务已创建，但第一条消息未确认送达：$firstMessageError'),
                ),
              );
            }
            return PendingChatResolution(
              session,
              seedInitialUserText: firstMessageSent,
              initialUserClientMsgId: attempt.sendId,
            );
          },
        ),
      );
      return true;
    }

    // 独立挂载（无 SessionManager，如单测宿主）：保留原内联链路。
    _lastCreateHandedOff = false;
    setState(() {
      _submitting = true;
      _error = '';
      _lastCreateError = '';
      _capacityError = false;
    });
    String? created;
    try {
      created = await _service.createTask(
        dirId: dirId,
        title: clippedTitle,
        clientMsgId: attempt.createId,
        assigneeEmployeeId: assigneeEmployeeId,
        cli: cli,
        runtime: runtime.toCreateBody(),
      );
      if (runtime.syncSubagentDefaults && messenger != null) {
        unawaited(
          runSubagentSyncAfterSave(
            messenger: messenger,
            settings: widget.settings,
            httpClient: widget.httpClient,
            cli: cli,
            subagent: runtime.subagent,
          ),
        );
      }
      if (roles.isNotEmpty || needsAgyAccount) {
        await Future.wait([
          if (roles.isNotEmpty)
            _service.updateRoles(
              created,
              expectedVersion: 0,
              bindings: roles,
              clientMsgId: '${attempt.createId}-roles',
            ),
          if (needsAgyAccount)
            _service.patchSessionCliAccounts(
              created.startsWith('tsk_')
                  ? 'task-${created.substring(4)}'
                  : created,
              {'agy': runtime.agyAccountId},
            ),
        ]);
      }
      await _service.sendFirstMessage(
        taskId: created,
        text: text,
        clientMsgId: attempt.sendId,
        unattended: unattended,
      );
      _attempt = null;
      unawaited(_refresh());
      if (!mounted) return false;
      setState(() => _submitting = false);
      _lastCreateHandedOff = true;
      return true;
    } catch (error) {
      final taskId = created;
      if (taskId != null) {
        _attempt = null;
        unawaited(_refresh());
        if (!mounted) return false;
        setState(() {
          _submitting = false;
          _error = '任务已创建，但第一条消息未确认送达：$error';
        });
        _lastCreateHandedOff = true;
      } else {
        if (mounted) {
          setState(() {
            _submitting = false;
            _error = error.toString();
            _lastCreateError = _error;
            _capacityError = error is AirTaskCapacityException;
          });
        }
      }
      return false;
    }
  }

  /// 侧栏那颗「＋ 新任务」：开 Web 的 `#quick-task-dialog` —— 里面装的就是目录
  /// 首页那一个统一输入框模块，AI 配置（CLI / 线路 / 模型）和角色都在同一套
  /// 胶囊里，写完一段话就创建并执行。
  ///
  /// 和输入区那条路是同一条流水线（[_createFromComposer]）：那段话既是任务名也是
  /// 第一条消息，建完直接进去。唯一的区别在写法 —— 手上开着别的任务时，它不必先
  /// 把你送回目录首页。
  Future<void> _newTask({
    String? preferDirectoryId,
    String? initialText,
    AirTaskRuntime? initialRuntime,
    List<AirRoleBinding>? initialRoles,
    Map<String, dynamic>? initialUnattended,
  }) async {
    final directories =
        _data?.directories.where((directory) => !directory.external).toList() ??
        const <AirDirectory>[];
    if (directories.isEmpty) {
      setState(() => _error = '请先选一个工作目录。');
      return;
    }
    final wanted = preferDirectoryId ?? _directoryId;
    final directory = directories.any((entry) => entry.id == wanted)
        ? directories.firstWhere((entry) => entry.id == wanted)
        : directories.first;
    await showAirNewTaskSheet(
      context,
      directories: directories,
      initialDirectoryId: directory.id,
      settings: widget.settings,
      service: _service,
      httpClient: widget.httpClient,
      clis: _data?.clis ?? const [],
      lastRuntime: _data?.lastRuntime,
      initialText: initialText,
      initialRuntime: initialRuntime,
      initialRoles: initialRoles,
      initialUnattended: initialUnattended,
      errorText: () => _lastCreateError,
      capacityExceeded: () => _capacityError,
      onSubmit:
          ({
            required String directoryId,
            required String text,
            required String cli,
            required AirTaskRuntime runtime,
            required List<AirRoleBinding> roles,
            String? assigneeEmployeeId,
            Map<String, dynamic>? unattended,
          }) async {
            await _createFromComposer(
              targetDirectoryId: directoryId,
              text: text,
              cli: cli,
              runtime: runtime,
              roles: roles,
              assigneeEmployeeId: assigneeEmployeeId,
              unattended: unattended,
            );
            // 这一层收不收，看的是**草稿有没有归属**，不是「人有没有跳进那个任务」：
            // 整条链路成了、或任务建出来了只是第一条消息没送到，两种都该收掉（同 Web
            // 的 closeNewTaskComposer，两条路径都关）。建都没建起来时留着它 —— 草稿
            // 还在输入框里，重试就是原样再点一次。
            return _lastCreateHandedOff;
          },
    );
  }

  /// 目录卡片 ⋯ 菜单选了一件。四件事各自成一段 —— 它们从同一张菜单来，但
  /// 只有「分享」是本机目录的，「刷新/移除/重新导入」是远端工作区的。
  Future<void> _onDirectoryAction(
    AirDirectory directory,
    AirDirectoryAction action,
  ) async {
    switch (action) {
      case AirDirectoryAction.share:
        await _shareDirectory(directory);
      case AirDirectoryAction.reimport:
        await _reimportExternal(directory);
      case AirDirectoryAction.refresh:
        await _refreshExternal(directory);
      case AirDirectoryAction.remove:
        await _removeExternal(directory);
      case AirDirectoryAction.delete:
        await _deleteDirectory(directory);
    }
  }

  /// 「↗ 分享工作区」（Web `manage-dashboard.js:949` → `openFleetShareModal`）。
  /// 对话框自己管签发、复制和撤销，这里只把外面的列表对齐一次。
  Future<void> _shareDirectory(AirDirectory directory) async {
    final issued = await showFleetShareDialog(
      context,
      directory: directory,
      settings: widget.settings,
      service: _service,
    );
    if (issued == true && mounted) await _refresh();
  }

  /// 「导入共享工作区」——把另一台 MultiCC 的工作区拉进来。
  Future<void> _importExternal() async {
    final fleet = await showFleetImportDialog(
      context,
      settings: widget.settings,
      service: _service,
    );
    if (fleet == null || !mounted) return;
    await _refresh();
    if (!mounted) return;
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text('已导入共享工作区「${fleet.name}」')));
  }

  Future<void> _reimportExternal(AirDirectory directory) async {
    final existing = _data?.externalFleetOf(directory.id);
    if (existing == null) return;
    final fleet = await showFleetImportDialog(
      context,
      settings: widget.settings,
      service: _service,
      existing: existing,
    );
    if (fleet == null || !mounted) return;
    await _refresh();
    if (!mounted) return;
    _snack('已刷新共享工作区「${fleet.name}」');
  }

  /// 工作区卡上的「推送」：把主检出已提交的内容推到远端（同 Web 那颗 ↑N 胶囊，
  /// `POST /api/directories/:id/push`）。完成后重取目录表，让 ahead 数当场归零。
  Future<void> _pushMainCheckout(AirDirectory directory) async {
    final mgr = context.read<SessionManager?>();
    if (_pushing || mgr == null) return;
    setState(() => _pushing = true);
    try {
      final result = await mgr.service.pushDirectory(directory.id);
      if (!mounted) return;
      final failed = result['ok'] == false;
      if (failed) {
        final resolved = await showAirGitPushSheet(
          context,
          dirId: directory.id,
          dirName: directory.name,
          service: mgr.service,
          initialResult: result,
        );
        if (!mounted) return;
        if (resolved) {
          _snack('已推送。');
        }
      } else {
        _snack(result['pushed'] == false ? '没有待推送的提交。' : '已推送。');
      }
      await mgr.loadDashboard();
    } catch (e) {
      if (mounted) _snack('推送失败：$e', danger: true);
    } finally {
      if (mounted) setState(() => _pushing = false);
    }
  }

  /// 工作区卡上的「查看未提交文件」：清单 → 单个文件的改动
  /// （`GET /api/git/directory-status` / `directory-file-diff`）。
  void _showDirtyFiles(AirDirectory directory) {
    final mgr = context.read<SessionManager?>();
    if (mgr == null) return;
    showAirDirtyFilesSheet(
      context,
      fetchFiles: () => mgr.service.fetchDirectoryDirtyFiles(directory.id),
      fetchDiff: (path) =>
          mgr.service.fetchDirectoryFileDiff(directory.id, path),
    );
  }

  /// 工作区卡上的「提交全部改动」：message 留空，服务端按改动文件自动生成提交说明，
  /// 不用再回对话里提需求（`POST /api/directories/:id/commit`）。
  Future<void> _commitMainCheckout(AirDirectory directory) async {
    final mgr = context.read<SessionManager?>();
    if (_committing || mgr == null) return;
    setState(() => _committing = true);
    try {
      final result = await mgr.service.commitAll(directory.id);
      if (!mounted) return;
      final failed = result['ok'] == false;
      _snack(
        failed
            ? '提交失败：${result['error'] ?? ''}'
            : result['committed'] == false
            ? '没有需要提交的改动。'
            : '已提交，提交说明已自动生成。',
        danger: failed,
      );
      await mgr.loadDashboard();
    } catch (e) {
      if (mounted) _snack('提交失败：$e', danger: true);
    } finally {
      if (mounted) setState(() => _committing = false);
    }
  }

  /// 「现在回收」（Web 目录页那颗按钮，`POST /api/air/worktrees/reclaim`）。
  ///
  /// 只删本地 checkout，分支与提交始终保留（下次打开这条任务时按需重建），所以
  /// 这一步不需要「会丢东西」的警告。默认只收过了闲置阈值的；一个都没收到、本地
  /// 却确实还占着地方，才问一句要不要连最近用过的也一起收 —— 那是用户按下按钮
  /// 之后的显式确认，不是自动行为（自动那条路是服务端的定时扫描，阈值见面板）。
  Future<void> _reclaimWorktrees(AirDirectory directory) async {
    if (_reclaiming) return;
    setState(() => _reclaiming = true);
    try {
      var answer = await _service.reclaimWorktrees(directory.id);
      final considered = (answer['considered'] as num?)?.toInt() ?? 0;
      final reclaimable =
          answer['ok'] != false &&
          ((answer['hibernated'] as num?)?.toInt() ?? 0) == 0 &&
          considered > 0;
      if (reclaimable && mounted) {
        final forced = await showDialog<bool>(
          context: context,
          builder: (ctx) => AlertDialog(
            backgroundColor: AppColors.panel,
            content: Text('还有 $considered 个没到闲置阈值。连最近用过的也一起回收吗？'),
            actions: [
              TextButton(
                onPressed: () => Navigator.pop(ctx, false),
                child: const Text('取消'),
              ),
              TextButton(
                key: const ValueKey('air-worktree-reclaim-force'),
                onPressed: () => Navigator.pop(ctx, true),
                child: const Text('一起回收'),
              ),
            ],
          ),
        );
        if (forced == true) {
          answer = await _service.reclaimWorktrees(directory.id, force: true);
        }
      }
      if (!mounted) return;
      final done = (answer['hibernated'] as num?)?.toInt() ?? 0;
      final skipped = (answer['skipped'] as num?)?.toInt() ?? 0;
      final checked = (answer['considered'] as num?)?.toInt() ?? 0;
      final failed = answer['ok'] == false;
      _snack(
        failed
            ? '回收失败：${answer['code'] ?? ''}'
            : done > 0
            ? '已回收 $done 个（检查 $checked 个，跳过 $skipped 个）'
            : '没有可回收的 worktree：都不闲置，或者正被占用。',
        danger: failed,
      );
      await _refresh();
    } catch (e) {
      if (mounted) _snack('回收失败：$e', danger: true);
    } finally {
      if (mounted) setState(() => _reclaiming = false);
    }
  }

  Future<void> _refreshExternal(AirDirectory directory) async {
    try {
      await _service.refreshExternalFleet(directory.id);
      if (!mounted) return;
      await _refresh();
      if (!mounted) return;
      _snack('已刷新「${directory.name}」的远端状态');
    } catch (e) {
      if (mounted) _snack('刷新失败：$e', danger: true);
    }
  }

  /// 「删除工作区」：`DELETE /api/directories/:id`。删的是登记记录，磁盘上的项目
  /// 文件夹本身不动；它名下的会话与 worktree 会被级联销毁，所以先把这件事说清，
  /// 用户点头之后才带 force 发出去。
  Future<void> _deleteDirectory(AirDirectory directory) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        backgroundColor: AppColors.panel,
        title: Text('删除工作区「${directory.name}」？'),
        content: const Text(
          '工作区会从列表移除，它名下的会话与 worktree 也会一起删除；磁盘上的项目文件夹本身不会被删除。此操作不可撤销。',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx, false),
            child: const Text('取消'),
          ),
          TextButton(
            key: const ValueKey('air-directory-delete-confirm'),
            onPressed: () => Navigator.pop(ctx, true),
            child: const Text('删除', style: TextStyle(color: AppColors.danger)),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;
    try {
      await _service.deleteDirectory(directory.id, force: true);
      if (!mounted) return;
      if (_directoryId == directory.id) {
        // 删掉的正是当前打开的那个：把选中挪到下一条，避免页面指着一个不存在的
        // 目录。真的一个都不剩时就留空，宿主会回到「还没有工作区」的空态。
        _directoryId = _data?.directories
            .where((item) => item.id != directory.id)
            .firstOrNull
            ?.id;
      }
      await _refresh();
      if (!mounted) return;
      _snack('已删除「${directory.name}」');
    } catch (e) {
      if (mounted) _snack('删除失败：$e', danger: true);
    }
  }

  Future<void> _removeExternal(AirDirectory directory) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        backgroundColor: AppColors.panel,
        content: Text('移除共享工作区「${directory.name}」？远端那份工作区不会被删掉，只是从本机列表里摘出去。'),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx, false),
            child: const Text('取消'),
          ),
          TextButton(
            key: const ValueKey('air-external-remove-confirm'),
            onPressed: () => Navigator.pop(ctx, true),
            child: const Text('移除', style: TextStyle(color: AppColors.danger)),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;
    try {
      await _service.removeExternalFleet(directory.id);
      if (!mounted) return;
      // 被摘掉的正是当前打开的那个就把选中挪走 —— 留着会指着一条不存在的目录。
      if (_directoryId == directory.id) _directoryId = null;
      await _refresh();
      if (!mounted) return;
      _snack('已移除「${directory.name}」');
    } catch (e) {
      if (mounted) _snack('移除失败：$e', danger: true);
    }
  }

  void _snack(String message, {bool danger = false}) {
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(message),
        backgroundColor: danger ? AppColors.danger : null,
      ),
    );
  }

  Future<void> _addDirectory() async {
    final name = TextEditingController();
    final path = TextEditingController();
    String error = '';
    var saving = false;
    var create = true;
    final created = await showDialog<bool>(
      context: context,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, update) => AlertDialog(
          title: const Text('添加工作目录'),
          content: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                TextField(
                  controller: name,
                  autofocus: true,
                  maxLength: 100,
                  style: const TextStyle(color: AppColors.text),
                  decoration: const InputDecoration(labelText: '名称'),
                ),
                TextField(
                  controller: path,
                  maxLength: 2000,
                  style: const TextStyle(color: AppColors.text),
                  decoration: const InputDecoration(
                    labelText: '本机绝对路径',
                    hintText: '/Users/you/projects/example',
                  ),
                ),
                CheckboxListTile(
                  value: create,
                  dense: true,
                  contentPadding: EdgeInsets.zero,
                  controlAffinity: ListTileControlAffinity.leading,
                  title: const Text(
                    '路径不存在时，创建这个文件夹',
                    style: TextStyle(fontSize: 13),
                  ),
                  onChanged: saving
                      ? null
                      : (value) => update(() => create = value ?? true),
                ),
                const Text(
                  '添加目录后，可在其中创建任务并按需附加角色。',
                  style: TextStyle(color: AppColors.faint, fontSize: 12),
                ),
                if (error.isNotEmpty)
                  Padding(
                    padding: const EdgeInsets.only(top: 8),
                    child: Text(
                      error,
                      style: const TextStyle(color: AppColors.danger),
                    ),
                  ),
              ],
            ),
          ),
          actions: [
            TextButton(
              onPressed: saving ? null : () => Navigator.pop(ctx, false),
              child: const Text('取消'),
            ),
            FilledButton(
              onPressed: saving
                  ? null
                  : () async {
                      if (name.text.trim().isEmpty ||
                          path.text.trim().isEmpty) {
                        update(() => error = '名称和路径都要填。');
                        return;
                      }
                      update(() {
                        saving = true;
                        error = '';
                      });
                      try {
                        await _service.addDirectory(
                          name: name.text.trim(),
                          path: path.text.trim(),
                          create: create,
                        );
                        if (ctx.mounted) Navigator.pop(ctx, true);
                      } catch (e) {
                        if (ctx.mounted) {
                          update(() {
                            error = e.toString();
                            saving = false;
                          });
                        }
                      }
                    },
              child: Text(saving ? '正在添加…' : '添加'),
            ),
          ],
        ),
      ),
    );
    name.dispose();
    path.dispose();
    if (created == true) await _refresh();
  }

  /// 控制台。它是主区里的一页（`_AirMode.console`，见 [AirConsoleBody]），不是
  /// 一条 push 出来的路由 —— 左上角因此跟别的页共用同一颗 ☰，也没有「打开一层、
  /// 点走一条又把它收掉」那套往返（从前每个回调都要先 pop 再落到目标页）。
  ///
  /// 从侧栏点进来时先收抽屉：它盖着的正是刚切过去的那一页。
  void _openConsole() {
    _closeDrawer();
    setState(() => _mode = _AirMode.console);
  }

  /// AI Assistant 那一页。返回的 Future 在页面关掉时完成 —— 控制台上的首启配置卡
  /// 要等这一刻再问一次 `/api/aux/config`，刚在那儿配好的话卡片当场消失（同 Web
  /// 离开 aux 设置页时重查一次）。
  Future<void> _openAiAssistant() async {
    _closeDrawer();
    await Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) => AuxScreen(settings: widget.settings),
      ),
    );
  }

  /// 搜索目录与任务。Web 上这是 ⌘K 唤起的一层浮层；手机上没有键盘，就从侧栏
  /// 和头部菜单各留一个入口。选中什么直接落在宿主身上 —— 目录切过去，任务开
  /// 起来，跟从列表里点是一样的两条路。
  void _openSearch() {
    _closeDrawer();
    final data = _data;
    unawaited(
      Navigator.of(context).push(
        MaterialPageRoute<void>(
          builder: (_) => AirPaletteScreen(
            directories: data?.directories ?? const <AirDirectory>[],
            recentTasks: _sidebarTasks(),
            allTasks: data?.tasks ?? const <AirTask>[],
            sync: _sync,
            onSelectDirectory: _selectDirectory,
            onOpenTask: _openTaskById,
          ),
        ),
      ),
    );
  }

  /// 定时任务中心。规则和它背后那个固定 Air 任务是绑在一起的，所以从卡片上点
  /// 「固定 Air 任务」要能直接进到那条任务 —— 哪怕它在另一个目录里。
  void _openSchedules() {
    _closeDrawer();
    if (MediaQuery.sizeOf(context).width < 760) {
      setState(() => _mode = _AirMode.schedules);
      return;
    }
    final navigator = Navigator.of(context);
    unawaited(
      navigator.push(
        MaterialPageRoute<void>(
          builder: (routeContext) => AirSchedulesScreen(
            settings: widget.settings,
            httpClient: widget.httpClient,
            directories: _data?.directories ?? const <AirDirectory>[],
            initialDirectoryId: _directoryId,
            onOpenTask: (dirId, taskId) {
              Navigator.of(routeContext).pop();
              _openTaskById(dirId, taskId);
            },
          ),
        ),
      ),
    );
  }

  /// **本目录**的定时任务 —— 从底部升起来的一张板子，不是新页面（同 Web 那边
  /// 目录首页那颗入口开的是页内弹层）。里面是定时任务中心那一个面板，只按目录滤过
  /// 一遍；「全部定时任务」那颗再把人送到全局中心去。
  void _openDirectorySchedules(AirDirectory directory) {
    unawaited(
      showAirDirectorySchedules(
        context,
        directory: directory,
        settings: widget.settings,
        httpClient: widget.httpClient,
        directories: _data?.directories ?? const <AirDirectory>[],
        onOpenTask: _openTaskById,
        onOpenAll: _openSchedules,
      ),
    );
  }

  /// 按 id 打开一条任务：跨目录也认，直接开对话，不切目录 —— 在哪打开就回哪去，
  /// 关掉对话回到打开它的那一页（Web 的 `navigate(directoryId, taskId)` 同款）。
  void _openTaskById(String dirId, String taskId) {
    unawaited(_openTask(taskId));
  }

  /// 网页版控制台。原生页已经能干活了，这里留一个明确出口，不是默认入口。
  void _openWebConsole() {
    // 控制台现在就是 Air 自己（`/manage` 会 302 到 `/air?view=overview`，
    // `public/air.js` 里那句「?view=overview 表示打开控制台」）。写旧地址虽然
    // 靠重定向也能到，但那是别人的兼容承诺，不是这一页的入口。
    final uri = Uri.parse(widget.settings.buildHttpUrl('/air')).replace(
      queryParameters: {
        'view': 'overview',
        if (widget.settings.isMachineScoped) 'machine': widget.settings.machineId!,
        if (widget.settings.isMachineScoped) 'machineName': widget.settings.machineName!,
        if (widget.settings.isMachineScoped && widget.settings.machineOrigin.isNotEmpty) 'machineOrigin': widget.settings.machineOrigin,
        if (widget.settings.token.isNotEmpty) 'token': widget.settings.token,
      },
    );
    unawaited(launchUrl(uri, mode: LaunchMode.externalApplication));
  }

  /// 「记忆图谱」（Web `?view=memory`）—— 原生页 [MemoryGraphScreen]。
  ///
  /// 以前这里开的是 `/air?view=memory`（老地址 `/manage?view=memory` 会 302 到
  /// 同一个终点）。原生页补齐之后这个入口不再依赖那张映射表，也不再需要为看一
  /// 张图离开 App —— 详情里的「编辑」直接进原生记忆文件编辑器。
  void _openMemoryGraph() {
    unawaited(_push((_) => MemoryGraphScreen(settings: widget.settings)));
  }

  /// 「任务图谱」（Web `?view=taskgraph`）—— 原生页 [TaskGraphScreen]。
  ///
  /// 以前这里开的是 `/manage?view=taskgraph`，而那条老地址现在 302 到
  /// `/air?view=overview`：点「任务图谱」实际只会看到控制台。原生页补齐之后
  /// 这个入口不再依赖那张映射表。
  Future<void> _openTaskGraph() async {
    final navigator = Navigator.of(context);
    await _push(
      (_) => TaskGraphScreen(
        settings: widget.settings,
        // 图谱不认识 Air 路由，回跳由宿主来做：先把图谱这一层收掉，再走和任务
        // 行完全相同的 [_openTask]（`.pop()` 之后这一帧的 context 就不该再用了，
        // 所以 Navigator 先取出来）。
        onOpenTaskInAir: (dirId, taskId) {
          navigator.pop();
          unawaited(_openTaskFromGraph(dirId, taskId));
        },
      ),
    );
  }

  /// 图谱详情里「在 Air 打开」：直接开对话，不切目录 —— 在哪打开就回哪去，
  /// 关掉对话回到打开它的那一页（Web 的 `navigate(directoryId, taskId)` 同款）。
  ///
  /// 任务可能不在当前目录的快照里（图谱是跨目录的），所以这里按 id 打开，
  /// 不要求先能在这份列表里找到那一行。
  Future<void> _openTaskFromGraph(String dirId, String taskId) async {
    await _openTask(taskId);
  }

  Future<void> _push(WidgetBuilder builder) async {
    _closeDrawer();
    await Navigator.of(context).push(
      MaterialPageRoute<void>(
        settings: RouteSettings(arguments: {'backLabel': _mobileTitle}),
        builder: builder,
      ),
    );
  }

  /// 全部功能：老首页抽屉里那张完整的表。侧栏只摆常用的几个，剩下的从这里进
  /// —— 侧栏变窄不该让任何一个页面变成打不开。
  Future<void> _openAllDestinations() async {
    final picked = await Navigator.of(context).push<WorkspaceDestination>(
      MaterialPageRoute<WorkspaceDestination>(
        builder: (routeContext) => AirAllDestinations(
          onSelected: (destination) =>
              Navigator.of(routeContext).pop(destination),
          onOpenVoiceCall: () {
            Navigator.of(routeContext).pop();
            widget.onOpenVoiceCall?.call();
          },
        ),
      ),
    );
    if (picked != null && mounted) _openDestination(picked);
  }

  void _openDestination(WorkspaceDestination destination) {
    if (destination == WorkspaceDestination.global) {
      unawaited(_mobileSettings());
      return;
    }
    // 定时任务在 Air 里已经有原生中心了，别再散到老抽屉那个只认 CLI 的页面上。
    if (destination == WorkspaceDestination.cron) {
      _openSchedules();
      return;
    }
    if (destination == WorkspaceDestination.goal && openMachineGoalPage(context, widget.settings)) return;
    final handler = widget.onOpenDestination;
    _closeDrawer();
    if (handler != null) {
      handler(destination);
      return;
    }
    unawaited(
      Navigator.of(context).push(
        MaterialPageRoute<void>(
          builder: (_) => switch (destination) {
            WorkspaceDestination.employees => AirEmployeesScreen(settings: widget.settings, httpClient: widget.httpClient),
            WorkspaceDestination.docs => DocsRegistryScreen(
              settings: widget.settings,
            ),
            _ => airScopedSettingsPage(widget.settings),
          },
        ),
      ),
    );
  }

  /// 侧栏的「最近任务」就一条排序规矩：按最近一次动静（最后一条消息时间）倒序，
  /// 不叠别的加权——不分「打开过的优先」也不拿当前目录补位（用户 2026-11-03 定的，
  /// 和 Web Air 的 `#tasks` 同一条规矩，见 public/air-task-notify.js 的 recentTasks）。
  ///
  /// 上限（同 Web 的 `RECENT_LIMIT`）不再按「一屏能放下几条」来定：侧栏的任务带
  /// 现在吃满剩下的高度并在内部滚，列八条会在下面留一大片空白——那片地方本来就
  /// 是给任务准备的。封顶只为挡住真·长尾（一个目录几百条任务时不去建几百个
  /// 按钮），所以给得比任何一屏都宽。完整的那份列表在控制台。
  List<AirTask> _sidebarTasks() {
    final data = _data;
    if (data == null) return const [];
    final rows = <AirTask>[];
    final seen = <String>{};
    // 手机上 pin 住的那几条排在最前面（Web 那边是页头顶上那排 tab，手机宽度下
    // 它整个藏掉、改成置顶在这一份列表里，见 public/air.js 的 sidebarTasks）。
    // 「最近」会掉出列表，pin 不会 —— 这两件事必须分开。
    for (final id in data.taskPins) {
      final task = data.taskOf(id);
      if (task != null && task.status != 'archived' && seen.add(task.id)) rows.add(task);
    }
    final recent = data.tasks.where((task) => task.status != 'archived').toList()
      ..sort((a, b) {
        final primary = b.lastMessageAt.compareTo(a.lastMessageAt);
        return primary != 0 ? primary : a.id.compareTo(b.id);
      });
    for (final task in recent) {
      if (rows.length >= 30) break;
      if (seen.add(task.id)) rows.add(task);
    }
    // 30 是长尾的闸门，不是「一屏」；截的是尾巴，pin 住的那几条在最前面，动不到。
    return rows.length > 30 ? rows.sublist(0, 30) : rows;
  }

  /// 目录首页这份清单（Web `air.js` 的 `renderDirectoryOverview`）：这个目录下
  /// 的任务，按当前排序键倒序，再按状态与搜索词筛一道。
  ///
  /// 从前这里分两档 —— 默认只摆最近几条、剩下的交给「查看全部 N 个任务 ›」。现在
  /// 只有一档：筛选条件常驻，条数由翻页接手（用户要的形态）。所以这里返回的是
  /// **筛完的整份**，切片由 [_pageRows] 做。
  List<AirTask> _visibleTasks(BuildContext context) {
    final data = _data;
    if (data?.indexed == true && _mode == _AirMode.tasks) {
      return [
        for (final id in _directoryPage?.ids ?? const <String>[])
          if (data!.taskOf(id) case final task?) task,
      ];
    }
    final rows = (data?.tasksOf(_directoryId) ?? const <AirTask>[]).toList();
    rows.sort((a, b) {
      final primary = _taskSortAt(b).compareTo(_taskSortAt(a));
      if (primary != 0) return primary;
      final messages = b.lastMessageAt.compareTo(a.lastMessageAt);
      return messages != 0 ? messages : a.id.compareTo(b.id);
    });
    final needle = _taskQuery.trim().toLowerCase();
    if (needle.isNotEmpty && _directorySearch.ids != null) {
      final byId = {for (final task in rows) task.id: task};
      final ranked = [
        for (final id in _directorySearch.ids!)
          if (byId[id] != null) byId[id]!,
      ];
      // 搜索命中照旧保持相关度顺序，但 pin 住的那几条仍然排最前（对齐 Web
      // `renderDirectoryOverview`：`pinFirstInDirectory(filtered)` 对 ranked
      // 结果同样生效）——「我在盯哪些」不因一次搜索而掉队。
      return _pinFirstInDirectory(ranked);
    }
    return _pinFirstInDirectory(rows).where((task) {
      final statusMatches = needle.isNotEmpty || _taskStatus.matches(task);
      return statusMatches &&
          (needle.isEmpty || task.title.toLowerCase().contains(needle));
    }).toList();
  }

  /// 目录首页任务列表（Web `#directory-task-list`）的排序：pin 住的那几条照 pin
  /// 顺序排最前，其余保持传入顺序。与侧栏 `_sidebarTasks` 同一条「置顶」规矩——
  /// pin 清单住在服务端，手机和桌面看到的是同一份顺序。只对**当前这份列表里
  /// 出现**的 pin 生效（web `pinFirstInDirectory` 同一条语义：跨目录搜索命中里
  /// 若含别处 pin 住的任务，也只在命中那份列表里前移，不会把列表外的拉进来）。
  List<AirTask> _pinFirstInDirectory(List<AirTask> rows) {
    final data = _data;
    if (data == null || data.taskPins.isEmpty || rows.isEmpty) return rows;
    final pinned = <AirTask>[];
    final taken = <String>{};
    for (final id in data.taskPins) {
      final task = rows.where((t) => t.id == id).firstOrNull;
      if (task != null && taken.add(task.id)) pinned.add(task);
    }
    if (pinned.isEmpty) return rows;
    final rest = rows.where((t) => !taken.contains(t.id)).toList();
    return [...pinned, ...rest];
  }

  int _taskSortAt(AirTask task) => _taskSort == AirDirectoryTaskSort.visit
      ? (_store?.visitedAt(task.id) ?? 0)
      : task.lastMessageAt;

  void _searchChanged() {
    if (mounted) setState(() {});
  }

  void _searchDirectory(String value) {
    setState(() {
      _taskQuery = value;
      // 换了搜索词就回到第 1 页：停在第 7 页看一份新结果的第 7 页，多半是空的。
      _tasksPage = 1;
      _directorySearch.search(value, _directoryId, _fullText);
    });
  }

  /// 当前这一页的行。页码只在这里夹一次 —— 筛选把条数缩下来时，停在旧页码上会
  /// 得到一张空表，而用户看见的仍然写着「第 7 页」。
  int _pageCountFor(int rows) =>
      rows <= 0 ? 1 : ((rows - 1) ~/ _tasksPageSize) + 1;

  List<AirTask> _pageRows(List<AirTask> rows) {
    if (_data?.indexed == true) return rows;
    final page = _tasksPage.clamp(1, _pageCountFor(rows.length));
    final start = (page - 1) * _tasksPageSize;
    return rows.skip(start).take(_tasksPageSize).toList();
  }

  /// 主检出的 git 状态（工作区卡上半格）。宿主是 Air 页，这一份来自 `SessionManager`
  /// 的目录表（`/api/directories` 的 `pushState`）—— Air 快照自己不带 git 状态。
  ///
  /// 拿不到就不摆那一格（测试里没有 Provider、远端工作区、非 git 仓库都是这一条）。
  DirectoryPushState? get _directoryPushState {
    final id = _directoryId;
    if (id == null) return null;
    final manager = context.watch<SessionManager?>();
    return manager?.directories
        .where((directory) => directory.id == id)
        .firstOrNull
        ?.pushState;
  }

  @override
  Widget build(BuildContext context) {
    final data = _data;
    final directory = data?.directoryOf(_directoryId);
    final tasks = _visibleTasks(context);
    // 「在不在跑」只有一份判定（注册表的 spinner），目录环、页头那颗徽标和任务
    // 行上的转圈说的都是同一件事。
    final runningDirectories = data?.indexed == true
        ? data!.runningDirectoryIds
        : airRunningDirectories(data?.tasks ?? const <AirTask>[]);
    final runningHere =
        data?.count('running', _directoryId) ??
        data?.tasksOf(_directoryId).where(airTaskRunning).length ??
        0;
    // 页头工具条只在够宽时摆出来 —— 阈值跟着 Web `air.css` 收工具条的那个
    // 760px 断点走（那边是「低于它就整条收进 ⋯ 浮层」）。
    final showToolbar = MediaQuery.sizeOf(context).width >= 760;
    // 引导那一层套在 Scaffold 外面：第 1 步的目标在页头之外的目录库里，但光圈
    // 要能盖住整页（含 AppBar），body 里那层盖不住。
    return Stack(
      children: [
        _buildScaffold(
          data: data,
          directory: directory,
          tasks: tasks,
          runningDirectories: runningDirectories,
          runningHere: runningHere,
          showToolbar: showToolbar,
        ),
        TourOverlay(
          key: _tourKey,
          page: TourPage.home,
          anchors: {1: _tourLibraryKey, 2: _tourComposerKey},
          onStepShown: _onTourStep,
        ),
      ],
    );
  }

  Widget _buildScaffold({
    required AirSnapshot? data,
    required AirDirectory? directory,
    required List<AirTask> tasks,
    required Set<String> runningDirectories,
    required int runningHere,
    required bool showToolbar,
  }) {
    if (!showToolbar) {
      return _mobileScaffold(data, directory, tasks, runningDirectories);
    }
    return Scaffold(
      key: _scaffoldKey,
      backgroundColor: AppColors.bg,
      drawer: AirSidebar(
        data: data,
        directoryId: _directoryId,
        recentTasks: _sidebarTasks(),
        pinnedTaskIds: data?.taskPins.toSet() ?? const <String>{},
        advancedMode: widget.settings.advancedMode.value,
        serverLabel: widget.settings.host,
        clientVersion: _clientVersion,
        onSwitchServer: widget.onSwitchServer == null
            ? null
            : () {
                _closeDrawer();
                widget.onSwitchServer!();
              },
        onSelectDirectory: _selectDirectory,
        onOpenLibrary: () {
          _closeDrawer();
          setState(() => _mode = _AirMode.library);
        },
        onOpenSearch: _openSearch,
        onOpenConsole: _openConsole,
        onOpenSchedules: _openSchedules,

        onCreateTask: () {
          _closeDrawer();
          unawaited(_newTask());
        },
        onOpenTask: (task) {
          _closeDrawer();
          unawaited(_open(task));
        },
        onOpenDocs: () => _openDestination(WorkspaceDestination.docs),
        onOpenMemory: () {
          _closeDrawer();
          _openMemoryGraph();
        },
        onOpenTaskGraph: () {
          _closeDrawer();
          unawaited(_openTaskGraph());
        },
        onOpenSettings: () => _openDestination(WorkspaceDestination.global),
        onOpenAllDestinations: () {
          _closeDrawer();
          unawaited(_openAllDestinations());
        },
        onOpenDestination: _openDestination,
        ops: _ops,
        language: widget.settings.lang,
        onLanguage: () => widget.settings.setLanguage(
          widget.settings.lang == 'zh' ? 'en' : 'zh',
        ),
        onOpenPush: () =>
            _push((_) => PushSettingsScreen(settings: widget.settings)),
        onLogout: widget.settings.isMachineScoped ? null : () => unawaited(
          confirmAirLogout(
            context,
            onLogout: () async {
              _closeDrawer();
              // 宿主先拿到手：等令牌清完再去找 Navigator 就太晚了，那中间隔着一个
              // 异步口。
              final navigator = Navigator.of(context, rootNavigator: true);
              await _ops.logout();
              if (!mounted) return;
              // 整个壳都换掉：连接设置那一页接上之后，这一棵树上所有的会话、
              // socket 和轮询都该跟着结束。
              unawaited(
                navigator.pushAndRemoveUntil(
                  MaterialPageRoute<void>(
                    builder: (_) => SetupScreen(settings: widget.settings),
                  ),
                  (route) => false,
                ),
              );
            },
          ),
        ),
        onOpenVoiceCall: widget.onOpenVoiceCall,
        onAdvancedModeChanged: widget.settings.setAdvancedMode,
      ),
      appBar: AppBar(
        backgroundColor: AppColors.panel,
        foregroundColor: AppColors.text,
        elevation: 0,
        scrolledUnderElevation: 0,
        titleSpacing: 0,
        leading: Builder(
          builder: (drawerContext) => IconButton(
            key: const ValueKey('air-menu-button'),
            icon: const Icon(Icons.menu_rounded),
            tooltip: '打开导航',
            onPressed: () => unawaited(_openNavigation(drawerContext)),
          ),
        ),
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            const Text(
              'MultiCC Air',
              style: TextStyle(
                color: AppColors.faint,
                fontSize: 10.5,
                letterSpacing: 0.6,
              ),
            ),
            Text(
              switch (_mode) {
                _AirMode.console => t('airConsole'),
                _AirMode.schedules => t('airScheduledTasks'),
                _AirMode.library => '工作目录',
                _AirMode.tasks => directory?.name ?? '工作目录',
              },
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(
                color: AppColors.text,
                fontSize: 16,
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
        ),
        actions: [
          if (_mode == _AirMode.tasks && directory != null)
            Padding(
              padding: const EdgeInsets.only(right: 4),
              child: Center(
                child: AirStatusBadge(
                  text: runningHere > 0 ? '执行中 $runningHere' : '空闲',
                  onTap: () => unawaited(_showRunningTasks()),
                ),
              ),
            ),
          // 任务头部工具条（Web `air.html:112-139` 的 `#task-tools`）。那边按视图
          // 切换 `hidden`：`air.js:935-937` 让 add-directory 只在目录库出现、
          // schedule-create 只在定时任务视图出现、directory-open-planner 只在没有
          // 打开任务时出现；refresh 一直挂着，所以它没有 hidden。这里照同一套规矩
          // 取可见的那几个，名字进 tooltip —— 手机上放不下「图标 + 名字」并排，
          // 桌面那边名字本来也收在 `.air-tool-name` 里。
          //
          // 但整条工具条只在够宽的时候才摆出来：Web 自己的 `air.css` 760px 块就是
          // 把它整条收进 ⋯ 浮层的（那一段的原话是「手机上一行消息值 23px，这一行
          // 是整屏里最贵的几行之一」）。App 跑在手机上，320px 实测多这三颗就溢出
          // 23px，所以窄屏跟 Web 一样只留 ⋯ —— 而那几件工具本来就在 ⋯ 的完整列表
          // 里，一件都没少。
          //
          // 「合并回基分支 / 自动提交 / 分享此任务 / 详情 / 更多」这五个也不在这里：
          // 它们要的是一个**打开着的任务**，而 App 里打开任务是把聊天页升起来盖住
          // 整个 Air 首页的，工具条会被压在下面点不到。那五个动作因此落在聊天页
          // 自己的头部菜单里（`chat_header.dart` 的 `_HeaderOverflowMenu`）。
          if (showToolbar && _mode == _AirMode.library) ...[
            _AirToolButton(
              keyName: 'air-tool-add-directory',
              icon: Icons.create_new_folder_outlined,
              tooltip: '添加工作目录',
              onTap: () => unawaited(_addDirectory()),
            ),
            _AirToolButton(
              keyName: 'air-tool-schedules',
              icon: Icons.schedule_rounded,
              tooltip: '新建定时任务',
              onTap: () => _openDestination(WorkspaceDestination.cron),
            ),
          ],
          if (showToolbar)
            _AirToolButton(
              keyName: 'air-tool-refresh',
              icon: Icons.refresh_rounded,
              tooltip: '刷新',
              onTap: () => unawaited(_refresh()),
            ),
          PopupMenuButton<String>(
            key: const ValueKey('air-header-menu'),
            icon: const Icon(Icons.more_horiz_rounded),
            tooltip: '更多操作',
            color: AppColors.panel,
            onSelected: (value) {
              switch (value) {
                case 'search':
                  _openSearch();
                case 'library':
                  setState(() => _mode = _AirMode.library);
                case 'add-directory':
                  unawaited(_addDirectory());
                case 'import-fleet':
                  unawaited(_importExternal());
                case 'console-web':
                  _openWebConsole();

                case 'schedules':
                  _openDestination(WorkspaceDestination.cron);
                case 'archive-inactive':
                  unawaited(_archiveInactive());
                case 'retention':
                  if (_directoryId != null) {
                    unawaited(
                      showAirTaskRetentionDialog(
                        context,
                        service: _service,
                        directoryId: _directoryId!,
                        onChanged: _refresh,
                      ),
                    );
                  }
                case 'refresh':
                  unawaited(_refresh());
                case 'onboarding':
                  unawaited(_tourKey.currentState?.restart() ?? Future.value());
              }
            },
            itemBuilder: (context) => [
              PopupMenuItem(value: 'archive-inactive', child: Text(t('airArchiveInactive'))),
              const PopupMenuItem(value: 'search', child: Text('搜索目录与任务')),
              const PopupMenuItem(value: 'library', child: Text('工作目录库')),
              const PopupMenuItem(
                value: 'add-directory',
                child: Text('添加工作目录'),
              ),
              const PopupMenuItem(
                value: 'import-fleet',
                child: Text('导入共享工作区'),
              ),
              // 网页版控制台。只在控制台这一页给：在别处它是一句「跳到另一个页面
              // 的同一页」，读了只会分心 —— 原生控制台现在已经能干活，这条是出口，
              // 不是入口（同 `_openWebConsole` 的注释）。
              if (_mode == _AirMode.console)
                const PopupMenuItem(
                  value: 'console-web',
                  child: Text('在网页里打开控制台'),
                ),

              const PopupMenuItem(value: 'schedules', child: Text('定时任务')),
              if (_directoryId != null)
                const PopupMenuItem(value: 'retention', child: Text('管理任务容量')),
              const PopupMenuItem(value: 'refresh', child: Text('刷新')),
              // Web 那边是 manage 页右上角那颗 ❓（`onclick="startOnboarding()"`）。
              PopupMenuItem(value: 'onboarding', child: Text(t('onboarding'))),
            ],
          ),
        ],
      ),
      body: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (_diagnosingConnection || _connectionDiagnostic != null)
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 10, 16, 4),
              child: ConnectionDiagnosticCard(
                compact: true,
                report: _connectionDiagnostic,
                running: _diagnosingConnection,
                onRetry: () => unawaited(_refresh()),
                onRerun: () => _runConnectionDiagnostic(force: true),
              ),
            )
          else if (_error.isNotEmpty)
            Container(
              width: double.infinity,
              color: AppColors.dangerSoft,
              padding: const EdgeInsets.fromLTRB(18, 10, 18, 10),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    _error,
                    style: const TextStyle(
                      color: AppColors.danger,
                      fontSize: 12.5,
                    ),
                  ),
                  if (_capacityError && _directoryId != null)
                    TextButton(
                      onPressed: () => showAirTaskRetentionDialog(
                        context,
                        service: _service,
                        directoryId: _directoryId!,
                        onChanged: _refresh,
                      ),
                      child: const Text('查看安全清理清单 / 自行管理任务'),
                    ),
                ],
              ),
            ),
          Expanded(
            child: switch (_mode) {
              _AirMode.schedules => _mobileSchedulePanel(data),
              _AirMode.console => AirConsoleBody(
                settings: widget.settings,
                httpClient: widget.httpClient,
                sync: _sync,
                // 点开一条任务 = 直接开对话，不切目录 —— 在哪打开就回哪去：关掉对话回到
                // 控制台这一页（Web 那边 `navigate(directoryId, taskId)` 同款）。
                // 控制台是跨目录的，任务可能不在当前目录里，但打开对话本身不依赖
                // 目录切换。
                onOpenTask: (task) {
                  unawaited(_open(task));
                },
                onOpenLibrary: () => setState(() => _mode = _AirMode.library),
                onSelectDirectory: _selectDirectory,
                onOpenSchedules: _openSchedules,
                onOpenDestination: _openDestination,
                onOpenMemory: _openMemoryGraph,
                onOpenTaskgraph: () => unawaited(_openTaskGraph()),
                onOpenAiAssistant: _openAiAssistant,
              ),
              _AirMode.library => AirDirectoryLibrary(
                directories: data?.directories ?? const [],
                currentDirectoryId: _directoryId,
                tasksOf: (dirId) => data?.tasksOf(dirId) ?? const [],
                counts: data?.taskStats ?? const {},
                runningDirectories: runningDirectories,
                onOpen: _selectDirectory,
                onAddDirectory: () => unawaited(_addDirectory()),
                onAction: (directory, action) =>
                    unawaited(_onDirectoryAction(directory, action)),
                // 第 1 步圈的就是这颗「添加」（Web 第 1 步的目标是「新建
                // 目录」按钮，同一件事）。
                addButtonKey: _tourLibraryKey,
              ),
              _AirMode.tasks => _buildDirectory(data, directory, tasks),
            },
          ),
        ],
      ),
      bottomNavigationBar: SpacesScope.maybeOf(context) != null
          ? const SafeArea(
              top: false,
              child: SpaceDockHandle(key: ValueKey('air-space-dock-handle')),
            )
          : null,
    );
  }

  /// 目录首页 = 顶部那道 Chat / Terminal 切换 + 下面那一种内容。
  ///
  /// 切换摆在整个页面最前面（「Terminal 放到各个目录里面、在前面」），所以两类
  /// 东西都不必先去侧栏里找一遍；一次只显示一种，互不混排。默认 Chat。
  Widget _buildDirectory(
    AirSnapshot? data,
    AirDirectory? directory,
    List<AirTask> tasks,
  ) {
    if (data == null && _error.isEmpty) {
      return const Center(child: CircularProgressIndicator());
    }
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 10, 12, 0),
          child: Row(
            children: [
              Expanded(
                child: _DirectoryModeSwitch(
                  mode: _dirMode,
                  onChanged: (mode) => setState(() => _dirMode = mode),
                ),
              ),
              if (directory != null && !directory.external) ...[
                IconButton(
                  key: const ValueKey('air-directory-memo'),
                  tooltip: '备忘',
                  icon: const Icon(Icons.edit_note_rounded),
                  onPressed: () {
                    final mgr = context.read<SessionManager>();
                    final dir = mgr.directories
                        .where((d) => d.id == directory.id)
                        .firstOrNull;
                    if (dir == null) {
                      ScaffoldMessenger.of(context).showSnackBar(
                        const SnackBar(content: Text('目录信息尚未加载，请稍后重试')),
                      );
                      return;
                    }
                    unawaited(
                      _push((_) => MemoScreen(directory: dir, mgr: mgr)),
                    );
                  },
                ),
                IconButton(
                  key: const ValueKey('air-directory-artifacts'),
                  tooltip: '本目录产物',
                  icon: const Icon(Icons.inventory_2_outlined),
                  onPressed: () => unawaited(
                    _push(
                      (_) => DirectoryArtifactsScreen(
                        dirId: directory.id,
                        dirName: directory.name,
                        dirPath: directory.path,
                        settings: widget.settings,
                        httpClient: widget.httpClient,
                      ),
                    ),
                  ),
                ),
                IconButton(
                  key: const ValueKey('air-directory-schedules'),
                  tooltip: '定时任务',
                  icon: const Icon(Icons.alarm_rounded),
                  onPressed: () => _openDirectorySchedules(directory),
                ),
              ],
            ],
          ),
        ),
        Expanded(
          child: _dirMode == _DirectoryMode.terminal
              ? _buildTerminals(data, directory)
              : _buildTasks(data, directory, tasks),
        ),
        // 创建入口贴底常驻（同聊天页 InputBar 的位置语言）：空闲收成一行，
        // 聚焦/有草稿才展开。Scaffold 默认 resize 会把它抬到键盘上方。
        if (_dirMode != _DirectoryMode.terminal)
          SafeArea(
            top: false,
            child: Padding(
              padding: const EdgeInsets.fromLTRB(12, 0, 12, 8),
              child: KeyedSubtree(
                key: _tourComposerKey,
                child: AirQuickComposer(
                  docked: true,
                  settings: widget.settings,
                  service: _service,
                  httpClient: widget.httpClient,
                  clis: data?.clis ?? const [],
                  lastRuntime: data?.lastRuntime,
                  busy: _submitting,
                  // 参数表就是 [AirComposerSubmit] 那一份，不必再抄一遍转发。
                  onSubmit: _createFromComposer,
                ),
              ),
            ),
          ),
      ],
    );
  }

  /// Terminal 模式：**本目录**的终端会话（`/api/air` 的 `sessions`，服务端已经按
  /// `dirId` 滤过一遍）。它跟的是目录，不是某一条任务 —— 所以列表跟着 [_selectDirectory]
  /// 走，和任务清单读的是同一份快照。
  Widget _buildTerminals(AirSnapshot? data, AirDirectory? directory) {
    final dirId = _directoryId;
    final sessions = data?.terminalSessionsOf(dirId) ?? const <AirSession>[];
    return RefreshIndicator(
      onRefresh: _refresh,
      child: ListView(
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 28),
        children: [
          if (directory != null)
            Text(
              directory.path,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(color: AppColors.faint, fontSize: 11.5),
            ),
          const SizedBox(height: 10),
          FilledButton.icon(
            key: const ValueKey('air-new-terminal-button'),
            onPressed: dirId == null
                ? null
                : () => unawaited(_createTerminal(dirId)),
            icon: const Icon(Icons.add_rounded, size: 17),
            label: const Text('新建终端'),
            style: FilledButton.styleFrom(
              backgroundColor: AppColors.accent.withValues(alpha: 0.16),
              foregroundColor: AppColors.accent,
              minimumSize: const Size.fromHeight(44),
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(9),
              ),
            ),
          ),
          const SizedBox(height: 18),
          Row(
            crossAxisAlignment: CrossAxisAlignment.end,
            children: [
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    const Text(
                      '当前目录',
                      style: TextStyle(color: AppColors.faint, fontSize: 11.5),
                    ),
                    const SizedBox(height: 2),
                    const Text(
                      '终端',
                      key: ValueKey('air-terminals-heading'),
                      style: TextStyle(
                        color: AppColors.text,
                        fontSize: 16,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ],
                ),
              ),
              Text(
                '${sessions.length} 个终端',
                key: const ValueKey('air-terminals-count'),
                style: const TextStyle(color: AppColors.faint, fontSize: 11.5),
              ),
            ],
          ),
          const SizedBox(height: 12),
          // 空态说清楚空的是「这个目录还没开过终端」，不是这一页坏了 —— 同一个
          // 目录下的任务列表跟它无关（任务在另一侧，切回 Chat 就在）。
          if (sessions.isEmpty)
            Container(
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 16),
              decoration: BoxDecoration(
                color: AppColors.bg.withValues(alpha: 0.65),
                border: Border.all(color: AppColors.line),
                borderRadius: BorderRadius.circular(8),
              ),
              child: const Text(
                '本目录暂无终端会话',
                key: ValueKey('air-terminals-empty'),
                textAlign: TextAlign.center,
                style: TextStyle(color: AppColors.faint, fontSize: 12),
              ),
            )
          else
            for (final session in sessions)
              _DirectoryTerminalRow(
                session: session,
                onTap: () => unawaited(_openTerminal(session)),
                onRename: () => unawaited(_renameTerminal(session)),
                onCopyId: () => unawaited(_copyTerminalId(session)),
                onRestart: () => unawaited(_restartTerminal(session)),
                onDelete: () => unawaited(_deleteTerminal(session)),
              ),
        ],
      ),
    );
  }

  /// 「新建终端」：和 chat 走**同一个**配置对话框（[CreateSessionDialog]，kind 只是
  /// 换成 terminal）—— CLI、Provider、模型、推理强度都在那一层挑。
  ///
  /// 用户明确要求终端要能像 chat 一样选线路，所以这里不再自己长一套只列 CLI 的表：
  /// 默认值、可选集合、Provider→模型联动都由那一份实现给，两个入口不会各长一套。
  /// 建好直接开终端页；下一次 4s 轮询里它就出现在这份列表上。
  Future<void> _createTerminal(String dirId) async {
    final initialCli =
        tryParseCli(_data?.clis.firstOrNull) ?? SessionCli.claude;

    // 弹窗先出来，Provider 池和各车道的安装情况由对话框自己补（`selfLoad`）：两样
    // 都是网络请求，按下去到弹窗出现之间不该隔着它们 —— 换 CLI 时它本来也会自己
    // 按新 CLI 的 appType 重拉一趟。原来「整机一个可用 CLI 都没有」那句兜底是拿到
    // 安装情况之后才判的，这一步也跟着搬进了对话框（见 CreateSessionDialog）。
    final result = await showDialog<CreateSessionResult>(
      context: context,
      builder: (_) => CreateSessionDialog(
        kind: SessionKind.terminal,
        defaultCli: initialCli,
        providers: const [],
        settings: widget.settings,
        selfLoad: true,
        httpClient: widget.httpClient,
        // 终端**始终**给完整那张表（CLI / Provider / 模型 / 推理强度）：chat 在基础
        // 模式下会用「推荐」替你选一条线路，而终端要挑的正是「跑哪个 CLI、哪条
        // 线路」——没有等价的可推荐项，选不了等于没得选。Web 那边也没有基础模式，
        // 两端就此对齐。
        basicMode: false,
      ),
    );
    if (result == null || !mounted) return;

    final mgr = context.read<SessionManager>();
    final dirPath = _data?.directoryOf(dirId)?.path ?? '';
    final placeholder = Session(
      id: 'pending-terminal',
      kind: SessionKind.terminal,
      cli: result.cli,
      dirId: dirId,
      cwd: dirPath,
      label: result.label?.isNotEmpty == true ? result.label : t('terminalCreating'),
      createdAt: DateTime.now(),
    );
    await Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) => TerminalScreen.creating(
          settings: widget.settings,
          placeholderSession: placeholder,
          createSession: () async {
            final created = await mgr.createSessionInDir(
              dirId: dirId,
              cli: result.cli,
              kind: SessionKind.terminal,
              label: result.label,
              model: result.model,
              provider: result.provider,
              effort: result.effort,
              claudeWorkflow: result.claudeWorkflow,
              preferSubtasks: result.preferSubtasks,
              agent: result.agent,
              rolePrompt: result.rolePrompt,
              cliAccounts: result.cliAccounts,
            );
            unawaited(_refresh());
            return created;
          },
        ),
      ),
    );
  }

  /// 目录首页（Chat 模式）只保留一层滚动：统计卡、真实任务表头、当前页和代码卡
  /// 连续排列，反向手势可直接回到页首。
  ///
  /// 分页（超过一页）时表头**钉住**：抬头 + 筛选是同一个 sliver（
  /// [AirDirectoryTaskPanelHead]），滚到滚动口顶就停在那一行，行继续从它下面过，
  /// 面板走完它自己撒手 —— 同 Web 的 `position: sticky`，没有第二个滚动容器，也就
  /// 没有「现在该谁滚」这份要维护的接力状态。不分页时整张卡按内容自然高度。
  Widget _buildTasks(
    AirSnapshot? data,
    AirDirectory? directory,
    List<AirTask> tasks,
  ) {
    if (data == null && _error.isEmpty) {
      return const Center(child: CircularProgressIndicator());
    }
    // 抬头上的「N 个任务」和统计卡读的是同一份**未截断**的目录任务表：数字说的是
    // 这个目录一共有多少条，不是这一页摆得下多少条。
    final all = data?.tasksOf(_directoryId) ?? const <AirTask>[];
    // 工作区卡（代码状态 + worktree 生命周期）：只有本机目录、服务端确实给了拆解、
    // 而且这个目录真的有 worktree 时才摆 —— 远端工作区没有本机 worktree，空目录
    // 那块也只是噪声。
    final worktrees = directory == null || directory.external
        ? null
        : directory.visibleWorktreeLifecycle;
    final remote = data?.indexed == true ? _directoryPage : null;
    final pageCount = remote?.pages ?? _pageCountFor(tasks.length);
    final page = remote?.page ?? _tasksPage.clamp(1, pageCount);
    return RefreshIndicator(
      onRefresh: _refresh,
      child: CustomScrollView(
        key: const ValueKey('air-directory-page-scroll'),
        controller: _taskPageScroll,
        physics: const AlwaysScrollableScrollPhysics(),
        keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
        slivers: [
          SliverPadding(
            padding: const EdgeInsets.fromLTRB(20, 16, 20, 0),
            sliver: SliverToBoxAdapter(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  AirDirectoryStats(
                    tasks: all,
                    counts: data?.taskStats[_directoryId],
                    worktreeCount: directory?.worktreeCount ?? 0,
                    // 统计卡就是一颗快速筛选键：点它 = 按这个状态筛清单。点完回到
                    // 第 1 页 —— 换了筛选条件还停在旧页码，看到的往往是空的。
                    onFilter: (filter) => setState(() {
                      _directorySearch.reset();
                      _tasksPage = 1;
                      _taskStatus = filter;
                      _taskQuery = '';
                      _taskSearch.clear();
                    }),
                  ),
                  const SizedBox(height: 18),
                  if (worktrees != null)
                    AirWorkspaceCard(
                      lifecycle: worktrees,
                      pushState: _directoryPushState,
                      idleMs: data?.worktreePolicy.idleMs ?? 0,
                      busy: _reclaiming,
                      onReclaim: () => _reclaimWorktrees(directory!),
                      pushing: _pushing,
                      committing: _committing,
                      onPush: () => _pushMainCheckout(directory!),
                      onCommit: () => _commitMainCheckout(directory!),
                      onShowDirty: () => _showDirtyFiles(directory!),
                    ),
                  if (directory != null)
                    Padding(
                      padding: const EdgeInsets.only(bottom: 12),
                      child: Text(
                        directory.path,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          color: AppColors.faint,
                          fontSize: 11.5,
                        ),
                      ),
                    ),
                  const SizedBox(height: 12),
                ],
              ),
            ),
          ),
          SliverPadding(
            padding: const EdgeInsets.fromLTRB(20, 0, 20, 12),
            sliver: _buildTaskPanelSliver(
              tasks: tasks,
              all: all,
              pageCount: pageCount,
              page: page,
            ),
          ),
        ],
      ),
    );
  }

  /// 任务卡那一段。返回的是 **sliver**（不是 widget）：分页时表头要单独作为一个
  /// 被钉住的 sliver 摆出去，和不分页时的整张卡不是同一种盒子。
  Widget _buildTaskPanelSliver({
    required List<AirTask> tasks,
    required List<AirTask> all,
    required int pageCount,
    required int page,
  }) {
    final head = AirDirectoryTaskPanelHead(
      key: const ValueKey('air-directory-task-panel-head'),
      filteredCount: _directoryPage?.total ?? tasks.length,
      totalCount: _data?.count('total', _directoryId) ?? all.length,
      sort: _taskSort,
      searchController: _taskSearch,
      status: _taskStatus,
      fullText: _fullText,
      searching: _directorySearch.loading,
      searchFailed: _directorySearch.failed,
      onSort: (value) {
        // 换排序和换筛选是一回事：顺序变了还停在旧页码，看到的还是「中间那一截」，
        // 回第 1 页才说得清从头看起看的是哪一份顺序。
        setState(() {
          _tasksPage = 1;
          _taskSort = value;
        });
        unawaited(_store?.setTaskSort(value.name));
      },
      onSearch: _searchDirectory,
      onStatus: (value) => setState(() {
        _tasksPage = 1;
        _taskStatus = value;
      }),
      onScope: (value) {
        _fullText = value;
        _searchDirectory(_taskQuery);
      },
    );

    // 一页装得下：整张卡按内容自然高度，表头不钉（同 Web，`.is-paged` 不生效）。
    if (pageCount <= 1) {
      return SliverToBoxAdapter(
        child: Container(
          key: const ValueKey('air-directory-task-card'),
          decoration: BoxDecoration(
            color: AppColors.panel,
            borderRadius: BorderRadius.circular(AppColors.radiusCard),
            border: Border.all(color: AppColors.line),
          ),
          clipBehavior: Clip.antiAlias,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              head,
              AirDirectoryTaskPanelBody(
                loading: _data?.indexed == true && _directoryPage == null,
                rows: _pageRows(tasks),
                page: page,
                pageCount: pageCount,
                onPage: _changeTaskPage,
                rowBuilder: _directoryTaskTile,
              ),
            ],
          ),
        ),
      );
    }

    // 分页：表头钉住，主体至少铺满一屏（一个滚动口高 − 表头高），圆角跟着拆到
    // 头/尾两块上（卡片不再整体裁剪 —— 钉住时表头已经跑出卡片的裁剪范围）。
    return _PinnedTaskPanelSliver(
      head: head,
      headKey: _taskHeadKey,
      bodyBuilder: (fillHeight) => AirDirectoryTaskPanelBody(
        loading: _data?.indexed == true && _directoryPage == null,
        rows: _pageRows(tasks),
        page: page,
        pageCount: pageCount,
        onPage: _changeTaskPage,
        rowBuilder: _directoryTaskTile,
        minHeight: fillHeight,
      ),
    );
  }

  Widget _directoryTaskTile(AirTask task) {
    final pinned = _data?.isPinned(task.id) ?? false;
    return AirTaskTile(
      key: ValueKey('air-directory-task-${task.id}'),
      task: task,
      showTime: MediaQuery.sizeOf(context).width > 380,
      timeAt: _taskSortAt(task),
      onTap: () => unawaited(_open(task)),
      // 手动待办不占行尾一颗按钮（390px 屏上标题会被挤到一半以下）：长按这一行
      // 就地执行当前状态的唯一动作，ⓘ 详情里也有同一个动作；标记后徽标旁边会出
      // 一面 🚩，被忽略的任务会带「已忽略」小标。
      onLongPress: () => _runTaskAction(task),
      trailing: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          // Pin 的开关在 App 里落在这一处（Web 是页头那颗 📌）：打开任务在 App 里
          // 是把聊天页整张升起来盖住 Air 首页的，页头那排工具那时点不到 —— 这一行
          // 是任务在「列表里的样子」，钉住/取消钉住正好属于它。
          AirTaskRowAction(
            key: ValueKey('air-task-pin-${task.id}'),
            onPressed: () => unawaited(_togglePin(task)),
            tooltip: pinned ? '取消 Pin' : 'Pin 到任务列表顶部',
            icon: Icon(
              pinned ? Icons.push_pin_rounded : Icons.push_pin_outlined,
              color: pinned ? AppColors.accent : AppColors.faint,
            ),
          ),
          AirTaskRowAction(
            key: ValueKey('air-task-details-${task.id}'),
            onPressed: () => unawaited(_openDetails(task)),
            tooltip: '任务详情',
            icon: const Icon(
              Icons.info_outline_rounded,
              color: AppColors.faint,
            ),
          ),
          AirTaskRowAction(
            key: ValueKey('air-task-delete-${task.id}'),
            onPressed: () => unawaited(_deleteTaskFromList(task)),
            tooltip: '删除任务',
            icon: const Icon(
              Icons.delete_outline_rounded,
              color: AppColors.danger,
            ),
          ),
        ],
      ),
    );
  }

  /// 钉住 / 取消钉住一个任务，清单落在服务端（`air-pins.json`）—— 和 Web 读的
  /// 是同一份，所以手机上钉住的任务在电脑的页头顶上也会出现。
  ///
  /// 页头标签超出可见宽度时由 Web 的单行横向滚动承接；App 侧仍把同一批
  /// Pin 放在任务列表最前面，不再设置「最多 5 个」的交互限制。
  Future<void> _togglePin(AirTask task) async {
    final wasPinned = _data?.isPinned(task.id) ?? false;
    try {
      await _service.toggleTaskPin(task.id);
      if (!mounted) return;
      await _refresh();
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            wasPinned ? '已取消 Pin「${task.title}」' : '已 Pin 住「${task.title}」',
          ),
          duration: const Duration(seconds: 2),
        ),
      );
    } catch (error) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(error.toString().replaceFirst('Exception: ', '')),
        ),
      );
    }
  }

  Future<void> _deleteTaskFromList(AirTask task) async {
    final deleted = await deleteAirTaskWithConfirmation(
      context: context,
      service: _service,
      taskId: task.id,
      title: task.title,
      keyPrefix: 'air-directory-${task.id}',
    );
    if (deleted && mounted) await _refresh();
  }
}

/// 分页的任务卡：表头被钉住，主体至少铺满一屏。
///
/// 和 Web 是同一套形状（`.directory-task-panel.is-paged` + `position: sticky`）：
/// 只有一个滚动口（外层 CustomScrollView），表头的包含块是这一组 sliver
/// （[SliverMainAxisGroup]）—— 所以面板走完它自己撒手，不需要谁去「接力」，
/// 也不存在「现在该谁滚」这份状态。
///
/// 表头高度必须是个确定值（[SliverPersistentHeaderDelegate] 的要求），而抬头 +
/// 筛选是两行会随字体缩放长高的真实控件，估一个数迟早在大字号下溢出。所以这里
/// **量**：先按未钉住的普通 sliver 摆一帧（同一棵树里的探针把那帧的高度读出来），
/// 拿到确切高度之后再换成钉住的 [SliverPersistentHeader]。换字体大小（
/// didChangeDependencies 里的 textScaler）和换宽度都会让量测作废重来。
class _PinnedTaskPanelSliver extends StatefulWidget {
  const _PinnedTaskPanelSliver({
    required this.head,
    required this.headKey,
    required this.bodyBuilder,
  });

  /// 表头（抬头 + 筛选，一个整体）。
  final Widget head;

  /// 宿主换页后用它把表头带回视野。
  final GlobalKey headKey;

  /// 主体。参数是算出来的 `minHeight`（一个滚动口高 − 表头高；表头还没量出来时
  /// 为 null）。
  final Widget Function(double? minHeight) bodyBuilder;

  @override
  State<_PinnedTaskPanelSliver> createState() => _PinnedTaskPanelSliverState();
}

class _PinnedTaskPanelSliverState extends State<_PinnedTaskPanelSliver> {
  /// 表头的自然高度；null = 还没量出来。
  double? _extent;

  /// 上一次量测所用的宽度。换宽度（旋转、分屏）要按新宽度重量一遍。
  double? _probedWidth;

  final _probeKey = GlobalKey();

  TextScaler? _scaler;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final scaler = MediaQuery.textScalerOf(context);
    if (_scaler != scaler) {
      _scaler = scaler;
      // 重建中写字段是安全的；表头高度会随字号变，旧的那个数必须作废。
      _extent = null;
    }
  }

  void _scheduleMeasure(double width) {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      if (_probedWidth != width) {
        setState(() {
          _probedWidth = width;
          _extent = null;
        });
        return;
      }
      final box = _probeKey.currentContext?.findRenderObject() as RenderBox?;
      if (box == null || !box.hasSize) return;
      final measured = box.size.height;
      if (_extent == null || (measured - _extent!).abs() > 0.5) {
        setState(() => _extent = measured);
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    return SliverLayoutBuilder(
      builder: (context, constraints) {
        final width = constraints.crossAxisExtent;
        _probedWidth ??= width;
        if (_probedWidth != width || _extent == null) _scheduleMeasure(width);
        final extent = _extent;
        final viewport = constraints.viewportMainAxisExtent;
        return SliverMainAxisGroup(
          slivers: [
            if (extent == null)
              // 量测帧：同一个表头先当普通 sliver 摆着（这一帧不钉住，肉眼看不出
              // 差别 —— 页面刚建出来还没人滚），探针把它的高度读走。
              SliverToBoxAdapter(
                child: SizedBox(
                  key: _probeKey,
                  width: width,
                  child: _PinnedCardTop(child: widget.head),
                ),
              )
            else
              SliverPersistentHeader(
                pinned: true,
                delegate: _TaskPanelHeadDelegate(
                  extent: extent,
                  child: KeyedSubtree(
                    key: widget.headKey,
                    child: _PinnedCardTop(child: widget.head),
                  ),
                ),
              ),
            SliverToBoxAdapter(
              child: _PinnedCardBottom(
                child: widget.bodyBuilder(
                  extent == null || viewport <= extent
                      ? null
                      : viewport - extent,
                ),
              ),
            ),
          ],
        );
      },
    );
  }
}

/// 钉住那段滚动时卡片被拆成两半：表头那半领上边框 + 上圆角，主体那半领下边框 +
/// 下圆角。表头那半必须自带**不透明**底色 —— 行会从它下面穿过去，而它已经不在
/// 卡片的裁剪范围里了。
class _PinnedCardTop extends StatelessWidget {
  const _PinnedCardTop({required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    // 用 Container 而不是 DecoratedBox：`Container` 会把边框那 1px 让给内边距，
    // 孩子不会被画在边框底下（和上面那张整卡的做法一致）。
    return Container(
      decoration: const BoxDecoration(
        color: AppColors.panel,
        borderRadius: AirDirectoryTaskPanel.topRadius,
        border: Border(
          top: BorderSide(color: AppColors.line),
          left: BorderSide(color: AppColors.line),
          right: BorderSide(color: AppColors.line),
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: child,
    );
  }
}

/// 主体那半：下边框 + 下圆角（同 Web 给 `#directory-task-list` / 分页条补的那两个
/// 圆角）。
class _PinnedCardBottom extends StatelessWidget {
  const _PinnedCardBottom({required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    return Container(
      decoration: const BoxDecoration(
        color: AppColors.panel,
        borderRadius: AirDirectoryTaskPanel.bottomRadius,
        border: Border(
          bottom: BorderSide(color: AppColors.line),
          left: BorderSide(color: AppColors.line),
          right: BorderSide(color: AppColors.line),
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: child,
    );
  }
}

/// 高度量出来之后交给它的钉住表头。
class _TaskPanelHeadDelegate extends SliverPersistentHeaderDelegate {
  _TaskPanelHeadDelegate({required this.extent, required this.child});

  final double extent;
  final Widget child;

  @override
  double get minExtent => extent;

  @override
  double get maxExtent => extent;

  @override
  Widget build(
    BuildContext context,
    double shrinkOffset,
    bool overlapsContent,
  ) => child;

  @override
  bool shouldRebuild(covariant _TaskPanelHeadDelegate oldDelegate) =>
      oldDelegate.extent != extent || oldDelegate.child != child;
}

/// 任务头部工具条上的一枚图标按钮（Web `.task-tools button` 的图标形态）。
///
/// 名字只在 tooltip 里 —— 手机上页头是横向最紧的一行，塞不下「图标 + 名字」；
/// 桌面那一版平时也把名字收在 `.air-tool-name` 里，只有窄屏浮层才把两列铺开。
/// `keyName` 走 [ValueKey]，测试和无障碍都靠它定位。
class _AirToolButton extends StatelessWidget {
  const _AirToolButton({
    required this.keyName,
    required this.icon,
    required this.tooltip,
    required this.onTap,
  });

  final String keyName;
  final IconData icon;
  final String tooltip;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return IconButton(
      key: ValueKey(keyName),
      onPressed: onTap,
      iconSize: 19,
      visualDensity: VisualDensity.compact,
      tooltip: tooltip,
      // `aria-label` 在 Web 上就是这颗按钮的可读名字（浮层里图标要站第一列，
      // 名字平时不显示），App 这边由 tooltip 一起承担。
      icon: Icon(icon, color: AppColors.muted),
    );
  }
}

/// 目录首页顶部那道 Chat / Terminal 切换（Web `public/air.html` 的 `#directory-mode`）。
///
/// 排在整个目录页的最前面 —— 切哪一类都不用先去侧栏里找一遍。默认 Chat：模式由
/// 宿主持有，换目录 / 重进首页都回到 Chat（见 `_AirTasksViewState._dirMode`）。
class _DirectoryModeSwitch extends StatelessWidget {
  const _DirectoryModeSwitch({required this.mode, required this.onChanged});

  final _DirectoryMode mode;
  final ValueChanged<_DirectoryMode> onChanged;

  @override
  Widget build(BuildContext context) {
    return Container(
      key: const ValueKey('air-directory-mode'),
      child: Container(
        padding: const EdgeInsets.all(3),
        decoration: BoxDecoration(
          color: AppColors.bg,
          border: Border.all(color: AppColors.line),
          borderRadius: BorderRadius.circular(10),
        ),
        child: Row(
          children: [
            _DirectoryModeButton(
              keyName: 'air-directory-mode-chat',
              icon: Icons.chat_bubble_outline_rounded,
              label: 'Chat',
              selected: mode == _DirectoryMode.chat,
              onTap: () => onChanged(_DirectoryMode.chat),
            ),
            const SizedBox(width: 3),
            _DirectoryModeButton(
              keyName: 'air-directory-mode-terminal',
              icon: Icons.terminal_rounded,
              label: 'Terminal',
              selected: mode == _DirectoryMode.terminal,
              onTap: () => onChanged(_DirectoryMode.terminal),
            ),
          ],
        ),
      ),
    );
  }
}

class _DirectoryModeButton extends StatelessWidget {
  const _DirectoryModeButton({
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
              if (MediaQuery.sizeOf(context).width >= 400) ...[
                Icon(icon, size: 14, color: color),
                const SizedBox(width: 6),
              ],
              Flexible(
                child: Text(
                  label,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    color: color,
                    fontSize: 12.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
