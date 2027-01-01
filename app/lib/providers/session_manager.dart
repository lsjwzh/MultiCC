import 'dart:async';
import 'package:flutter/widgets.dart';
import 'package:http/http.dart' as http;

import '../models/message.dart';
import '../services/auto_commit.dart';
import '../services/background_service.dart';
import '../services/notification_service.dart';
import '../services/session_service.dart';
import '../services/settings_service.dart';
import '../services/fcm_service.dart';
import '../services/ui_layout_service.dart';
import '../services/workspace_service.dart';
import '../utils/session_status_helpers.dart';
import '../utils/status_presentation.dart';
import 'chat_provider.dart';

class PendingChatResolution {
  const PendingChatResolution(
    this.session, {
    this.seedInitialUserText = true,
    this.initialUserClientMsgId,
  });

  final Session session;
  final bool seedInitialUserText;
  final String? initialUserClientMsgId;
}

class PendingChatOpen {
  PendingChatOpen({
    required this.title,
    required this.load,
    this.dirName = '',
    this.initialUserText,
    this.initialUserClientMsgId,
    this.initialStatus,
    this.focusMessageId,
    this.isCapacityError,
    this.onOpenCapacityCleanup,
    this.onEditDraft,
  }) : statusText = initialStatus;

  final String title;
  final String dirName;
  final String? initialUserText;
  final String? initialUserClientMsgId;
  final String? initialStatus;
  final Future<PendingChatResolution> Function(
    void Function(String status) updateStatus,
  )
  load;
  final String? focusMessageId;
  final bool Function(Object error)? isCapacityError;
  final VoidCallback? onOpenCapacityCleanup;
  final VoidCallback? onEditDraft;
  String? statusText;
  String? error;
  bool capacityExceeded = false;

  String get titleLabel => dirName.isNotEmpty ? '$dirName / $title' : title;
}

class SessionManager extends ChangeNotifier with WidgetsBindingObserver {
  final SettingsService settings;
  late final SessionService _sessionService;
  SessionService get service => _sessionService;

  /// 用户拖出来的排布（首页目录顺序 + 每个 fleet 的会话顺序），存在服务端。
  /// 挂在 SessionManager 上，是因为决定顺序的两处——首页目录列表与
  /// [sessionsByKind]——都已经在 watch 它；再引一个 provider 只会多一个需要保持
  /// 同步的生命周期。
  late final UiLayoutService uiLayout = UiLayoutService(settings: settings);

  /// Active ChatProviders keyed by session id (chat sessions only).
  final Map<String, ChatProvider> _providers = {};
  Map<String, ChatProvider> get allProviders => Map.unmodifiable(_providers);

  /// Task-bound hidden sessions opened in this run (absent from `/api/sessions`),
  /// kept so dashboard refreshes can backfill their directory display name.
  final Map<String, Session> _taskBoundSessionsById = {};

  /// Auto-commit switch for sessions that the fleet list never carries.
  /// Task-bound hidden sessions are 1:1-owned by a board task and deliberately
  /// absent from `/api/sessions`, so a lookup there always missed and the
  /// header fell back to the "on" default — the switch looked stuck. The value
  /// arrives with the session when it is opened (`/api/air/tasks/:id/open`)
  /// and every PATCH is remembered here.
  final Map<String, bool> _autoCommitById = {};
  final Map<String, bool> _autoSyncById = {};

  /// Session-level auto-commit value for [id]. Fleet sessions win (their list
  /// row is refreshed every few seconds); hidden task-bound sessions resolve
  /// from the cache above and default to on — same rule as the server's
  /// `autoCommit !== false`.
  bool autoCommitFor(String id) =>
      sessionAutoCommitOf(_sessions, id, cached: _autoCommitById);

  /// Session-level auto-sync value for [id]. Defaults to `true` like the
  /// server's `autoSync !== false`.
  bool autoSyncFor(String id) =>
      sessionAutoSyncOf(_sessions, id, cached: _autoSyncById);

  /// Currently viewed session (null = show session list).
  String? _activeSessionId;
  String? get activeSessionId => _activeSessionId;
  ChatProvider? get activeProvider =>
      _activeSessionId != null ? _providers[_activeSessionId] : null;

  PendingChatOpen? _pendingChatOpen;
  PendingChatOpen? get pendingChatOpen => _pendingChatOpen;

  bool _skipNextChatSheetEntrance = false;
  String? _pendingInitialUserSessionId;
  String? _pendingInitialUserText;
  String? _pendingInitialUserClientMsgId;

  /// When handing off directly from a full-screen [PendingChatOpen] shell into
  /// `_ChatSheet`, skip the slide-up entrance so the dashboard never flashes
  /// underneath between the two views.
  bool consumeSkipChatSheetEntrance() {
    final skip = _skipNextChatSheetEntrance;
    _skipNextChatSheetEntrance = false;
    return skip;
  }

  /// Paint the destination immediately. Network latency belongs in that page;
  /// a cancelled or superseded request must never reopen a chat when it finishes.
  Future<bool> openChatAfterLoad({
    required String title,
    Future<Session> Function()? load,
    Future<PendingChatResolution> Function(
      void Function(String status) updateStatus,
    )?
    loadTask,
    String dirName = '',
    String? initialUserText,
    String? initialUserClientMsgId,
    String? initialStatus,
    String? focusMessageId,
    bool Function(Object error)? isCapacityError,
    VoidCallback? onOpenCapacityCleanup,
    VoidCallback? onEditDraft,
  }) async {
    assert(
      load != null || loadTask != null,
      'Either load or loadTask must be provided',
    );
    _cancelPendingNotificationOpen();
    final loader =
        loadTask ??
        ((void Function(String status) _) async =>
            PendingChatResolution(await load!()));
    final request = PendingChatOpen(
      title: title,
      dirName: dirName,
      initialUserText: initialUserText,
      initialUserClientMsgId: initialUserClientMsgId,
      initialStatus: initialStatus,
      load: loader,
      focusMessageId: focusMessageId,
      isCapacityError: isCapacityError,
      onOpenCapacityCleanup: onOpenCapacityCleanup,
      onEditDraft: onEditDraft,
    );
    _pendingChatOpen = request;
    notifyListeners();
    try {
      final resolution = await loader((status) {
        if (!identical(_pendingChatOpen, request) ||
            request.statusText == status) {
          return;
        }
        request.statusText = status;
        notifyListeners();
      });
      if (!identical(_pendingChatOpen, request)) return false;
      _skipNextChatSheetEntrance = _activeSessionId != resolution.session.id;
      final seedText = resolution.seedInitialUserText
          ? request.initialUserText
          : null;
      final seedClientMsgId = resolution.seedInitialUserText
          ? (resolution.initialUserClientMsgId ??
                request.initialUserClientMsgId)
          : null;
      if (seedText != null && seedText.isNotEmpty) {
        _pendingInitialUserSessionId = resolution.session.id;
        _pendingInitialUserText = seedText;
        _pendingInitialUserClientMsgId = seedClientMsgId;
      } else {
        _pendingInitialUserSessionId = null;
        _pendingInitialUserText = null;
        _pendingInitialUserClientMsgId = null;
      }
      openSessionWithFocus(
        resolution.session,
        focusMessageId: focusMessageId,
        historyArchive: true,
      );
      if (identical(_pendingChatOpen, request)) {
        _pendingChatOpen = null;
        notifyListeners();
      }
      return true;
    } catch (error) {
      if (!identical(_pendingChatOpen, request)) return false;
      request.error = error.toString();
      request.capacityExceeded = isCapacityError?.call(error) ?? false;
      notifyListeners();
      return false;
    }
  }

  void cancelPendingChatOpen() {
    _pendingChatOpen = null;
    _skipNextChatSheetEntrance = false;
    notifyListeners();
  }

  void retryPendingChatOpen() {
    final request = _pendingChatOpen;
    if (request == null) return;
    unawaited(
      openChatAfterLoad(
        title: request.title,
        dirName: request.dirName,
        initialUserText: request.initialUserText,
        initialUserClientMsgId: request.initialUserClientMsgId,
        initialStatus: request.initialStatus,
        loadTask: request.load,
        focusMessageId: request.focusMessageId,
        isCapacityError: request.isCapacityError,
        onOpenCapacityCleanup: request.onOpenCapacityCleanup,
        onEditDraft: request.onEditDraft,
      ),
    );
  }

  /// 对话浮层（`_ChatSheet`）注册的收起入口：除了 Android 返回键，Air 侧栏的 ☰
  /// 也走它 —— 抽屉挂在内层 Scaffold 上，而浮层挂在它上面，不先让浮层滑落，
  /// 抽屉会拉在浮层底下（屏幕上什么也看不到）。
  /// Not display state, so setting it deliberately does not notify.
  VoidCallback? chatCollapseHandler;

  /// 正在等「浮层滑落完了」的那个人。滑落什么时候结束只有浮层自己知道，所以它
  /// AnimationController 一落地就回头叫 [notifyLayerCollapsed]。
  Completer<void>? _layerCollapse;

  /// 收起对话浮层：面板在树上时滑落动画走完才算完成，不在就直接关。
  Future<void> requestCloseChat() =>
      _collapseLayer(chatCollapseHandler, goToSessionList);

  Future<void> _collapseLayer(VoidCallback? animateOut, VoidCallback hardClose) {
    // 上一跳还没落地就来了新的一跳（连着点两下 ☰）：先把等着的那个叫醒，
    // 不然它会一直吊着，后面那件事就再也不会发生。
    final pending = _layerCollapse;
    if (pending != null && !pending.isCompleted) pending.complete();
    if (animateOut == null) {
      hardClose();
      return Future<void>.value();
    }
    final done = Completer<void>();
    _layerCollapse = done;
    animateOut();
    return done.future;
  }

  /// 浮层滑落动画结束时由浮层调用（见 [_layerCollapse]）。
  void notifyLayerCollapsed() {
    final done = _layerCollapse;
    _layerCollapse = null;
    if (done != null && !done.isCompleted) done.complete();
  }

  // ── Deep-link focus (task-board "jump to message") ─────────────────────────
  // A pending focus is stashed when a chat is opened from a task-board message
  // tap and consumed once by the freshly-mounted _ChatSheet, so the focus
  // applies only to that open and never leaks to a later, unrelated one. The
  // session-id guard prevents a stale focus (set for session A) from firing
  // when session B's sheet mounts next.
  String? _pendingFocusSessionId;
  String? _pendingFocusMessageId;

  /// Session list from REST API.
  List<Session> _sessions = [];
  List<Session> get sessions => List.unmodifiable(_sessions);

  /// Directory list from REST API.
  List<Directory> _directories = [];
  List<Directory> get directories => List.unmodifiable(_directories);

  // ── Global "waiting for input" aggregation ────────────────────────────────
  // DashboardWorkspaceStore owns one WorkspaceService per directory and reports
  // its currently-waiting session ids here so the dashboard KPI can show a
  // directory-spanning view without cards owning transport lifecycles.
  final Map<String, Set<String>> _waitingByDir = {};
  Set<String> get waitingSessionIds =>
      _waitingByDir.values.expand((s) => s).toSet();

  // ── Global "running / active" aggregation ─────────────────────────────────
  // Same pattern as _waitingByDir, but for sessions that are actively executing
  // (running / thinking / editing) — drives the 「活跃会话」KPI.
  final Map<String, Set<String>> _runningByDir = {};
  Set<String> get runningSessionIds =>
      _runningByDir.values.expand((s) => s).toSet();

  // ── Central live workspace status ─────────────────────────────────────────
  // DashboardWorkspaceStore reports each directory's full session → status map
  // here so dashboard popups can show live status / summary / run-time.
  final Map<String, Map<String, SessionStatus>> _statusByDir = {};

  /// Applies one immutable workspace projection as a single manager update.
  ///
  /// The dashboard store owns the transport and calls this once per directory
  /// snapshot. Keeping all three aggregates in one commit avoids three
  /// synchronous notifications during a manager attachment or socket event.
  void applyWorkspaceSnapshot(
    String dirId,
    Map<String, SessionStatus> statuses,
  ) {
    final waiting = statuses.entries
        .where((entry) => entry.value.status == 'waiting')
        .map((entry) => entry.key)
        .toSet();
    // 「忙」只有一处定义（registry 的 isBusyStatus，镜像服务端
    // state-transition.js isRunningStatus）：thinking / editing 是 running 的别名，
    // 而 background（等后台任务）刻意不算 —— 本进程并没有在推进这一轮。
    final running = statuses.entries
        .where((entry) => isBusyStatus(entry.value.status))
        .map((entry) => entry.key)
        .toSet();

    if (waiting.isEmpty) {
      _waitingByDir.remove(dirId);
    } else {
      _waitingByDir[dirId] = waiting;
    }
    if (running.isEmpty) {
      _runningByDir.remove(dirId);
    } else {
      _runningByDir[dirId] = running;
    }
    if (statuses.isEmpty) {
      _statusByDir.remove(dirId);
    } else {
      _statusByDir[dirId] = Map.of(statuses);
    }
    notifyListeners();
  }

  /// Live status for a session across all directories (null if none yet).
  SessionStatus? liveStatus(String sessionId) {
    for (final m in _statusByDir.values) {
      final st = m[sessionId];
      if (st != null) return st;
    }
    return null;
  }

  /// Last-interaction time for a session, newest of: live workspace activity,
  /// REST lastActivity, createdAt. Mirrors web's sessionLastInteractionMs.
  DateTime _lastInteractionAt(Session s) {
    var best = s.createdAt;
    final saved = s.lastActivity;
    if (saved != null && saved.isAfter(best)) best = saved;
    final liveMs = liveStatus(s.id)?.lastActivity ?? 0;
    if (liveMs > 0) {
      final liveAt = DateTime.fromMillisecondsSinceEpoch(liveMs);
      if (liveAt.isAfter(best)) best = liveAt;
    }
    return best;
  }

  /// 「活跃会话」口径，对齐 web：最近 12 小时内使用过的会话（按最近交互倒序），
  /// 而非"此刻进程还连着"(s.active)。
  static const _recentUseWindow = Duration(hours: 12);
  List<Session> get activeSessions {
    final now = DateTime.now();
    final list = _sessions
        .where(
          (s) =>
              !s.isAux &&
              now.difference(_lastInteractionAt(s)) <= _recentUseWindow,
        )
        .toList();
    list.sort((a, b) => _lastInteractionAt(b).compareTo(_lastInteractionAt(a)));
    return pinCommanderFirst(list);
  }

  /// Sessions currently waiting on user input (resolved from the aggregate).
  List<Session> get waitingSessions {
    final ids = waitingSessionIds;
    return _sessions.where((s) => ids.contains(s.id) && !s.isAux).toList();
  }

  bool _loadingSessions = true;
  bool get loadingSessions => _loadingSessions;
  String? _sessionsError;
  String? get sessionsError => _sessionsError;

  Timer? _refreshTimer;
  bool _isInBackground = false;

  /// When the app last went to the background, used to decide on resume whether
  /// the live sockets are worth keeping (short absence) or should be rebuilt
  /// (long absence — the OS has very likely frozen them).
  DateTime? _backgroundedAt;

  /// A notification tap arrived for a session not yet in [_sessions] (e.g. cold
  /// start or task-bound hidden session).
  String? _pendingNotificationSessionId;
  int _notificationOpenGeneration = 0;
  bool _resolvingPendingNotification = false;

  /// Monotonically increments on every notification tap so [MainShell] (and
  /// [ComputerSpacesShell] via [onNotificationReveal]) can dismiss pushed
  /// routes / overview mode and reveal the destination task.
  int _notificationRevealSeq = 0;
  int get notificationRevealSeq => _notificationRevealSeq;

  /// Optional host hook invoked on notification tap (e.g. [ComputerSpacesShell]
  /// switching back from overview or another computer slot).
  final VoidCallback? onNotificationReveal;

  /// Optional host hook for forwarding a local notification that originated
  /// from a remote computer slot (`machine:<machineId>:<sessionId>`).
  final void Function(String machineId, String sessionId)?
  onRemoteNotificationTap;

  /// A tapped notification resolved to a terminal session — it can't be shown
  /// inline like a chat, so MainShell pushes the TerminalScreen for it.
  Session? _pendingTerminalSession;
  Session? get pendingTerminalSession => _pendingTerminalSession;
  void clearPendingTerminal() => _pendingTerminalSession = null;

  bool _disposed = false;
  late final FcmService fcm;

  SessionManager({
    required this.settings,
    http.Client? httpClient,
    this.onNotificationReveal,
    this.onRemoteNotificationTap,
  }) {
    fcm = FcmService(settings: settings, onTap: openSessionFromNotification);
    if (!settings.isMachineScoped) fcm.start();
    _sessionService = SessionService(
      settings: settings,
      httpClient: httpClient,
    );
    WidgetsBinding.instance.addObserver(this);
    loadDashboard();
    _refreshTimer = Timer.periodic(
      const Duration(seconds: 5),
      (_) => loadDashboard(),
    );
    // Route notification taps to the matching session (chat opens inline,
    // terminal gets pushed by MainShell). Flushes any cold-start payload now.
    if (!settings.isMachineScoped) {
      NotificationService.setSelectHandler(openSessionFromNotification);
    }
  }

  // ── Notification tap routing ───────────────────────────────────────────────

  void _cancelPendingNotificationOpen() {
    if (_pendingNotificationSessionId != null || _resolvingPendingNotification) {
      _pendingNotificationSessionId = null;
      _notificationOpenGeneration++;
    }
  }

  void _requestNotificationReveal() {
    _notificationRevealSeq++;
    onNotificationReveal?.call();
    notifyListeners();
  }

  /// Open the session (fleet or task-bound hidden) a tapped notification points
  /// at. Task-bound sessions are deliberately excluded from `/api/sessions`, so
  /// a fleet miss resolves directly via `GET /api/sessions/:id` in parallel
  /// with refreshing the dashboard.
  void openSessionFromNotification(String rawPayload) {
    if (_disposed || rawPayload.isEmpty) return;
    final parsed = NotificationService.parsePayload(rawPayload);
    if (parsed.machineId != null && parsed.machineId != settings.machineId) {
      onRemoteNotificationTap?.call(parsed.machineId!, parsed.sessionId);
      return;
    }
    final sessionId = parsed.sessionId;
    if (sessionId.isEmpty) return;

    final generation = ++_notificationOpenGeneration;
    _pendingNotificationSessionId = null;
    _pendingChatOpen = null;
    _skipNextChatSheetEntrance = false;
    _requestNotificationReveal();

    // 1. Already-opened chat provider (covers previously opened task-bound
    //    hidden sessions as well as fleet chats) — switch immediately.
    final existing = _providers[sessionId];
    if (existing != null) {
      switchToSession(sessionId);
      final taskId = existing.taskBoundTaskId;
      if (taskId != null && taskId.isNotEmpty) {
        unawaited(_sessionService.markTaskVisited(taskId));
      }
      return;
    }

    // 2. Loaded fleet session (chat or terminal).
    for (final s in _sessions) {
      if (s.id == sessionId) {
        _activateSession(s);
        return;
      }
    }

    // 3. Not in _providers and not in _sessions: either a task-bound hidden
    //    session (absent from /api/sessions) or a fleet session on cold start
    //    before loadDashboard() completes.
    _pendingNotificationSessionId = sessionId;
    unawaited(_resolveNotificationSession(sessionId, generation));
  }

  Future<void> _resolveNotificationSession(
    String sessionId,
    int generation,
  ) async {
    _resolvingPendingNotification = true;
    try {
      final dashboardFuture = loadDashboard();
      final bound = await _sessionService.fetchTaskBoundSession(sessionId);
      if (_disposed || generation != _notificationOpenGeneration) return;
      if (_pendingNotificationSessionId != sessionId) return;
      if (bound != null) {
        _pendingNotificationSessionId = null;
        _activateTaskBoundSession(bound);
        return;
      }

      await dashboardFuture;
      if (_disposed || generation != _notificationOpenGeneration) return;
      if (_pendingNotificationSessionId != sessionId) return;

      for (final s in _sessions) {
        if (s.id == sessionId) {
          _pendingNotificationSessionId = null;
          _activateSession(s);
          return;
        }
      }

      // If the server is reachable, retry task-bound lookup once in case the
      // first request hit a wake-from-background network hiccup.
      if (_sessionsError == null) {
        final retryBound = await _sessionService.fetchTaskBoundSession(
          sessionId,
        );
        if (_disposed || generation != _notificationOpenGeneration) return;
        if (_pendingNotificationSessionId != sessionId) return;
        _pendingNotificationSessionId = null;
        if (retryBound != null) {
          _activateTaskBoundSession(retryBound);
        }
      }
    } finally {
      if (generation == _notificationOpenGeneration) {
        _resolvingPendingNotification = false;
      }
    }
  }

  Future<void> _resolvePendingTaskBoundAfterDashboard(
    String sessionId,
    int generation,
  ) async {
    _resolvingPendingNotification = true;
    try {
      final bound = await _sessionService.fetchTaskBoundSession(sessionId);
      if (_disposed || generation != _notificationOpenGeneration) return;
      if (_pendingNotificationSessionId != sessionId) return;
      _pendingNotificationSessionId = null;
      if (bound != null) {
        _activateTaskBoundSession(bound);
      }
    } finally {
      if (generation == _notificationOpenGeneration) {
        _resolvingPendingNotification = false;
      }
    }
  }

  void _activateTaskBoundSession(Session session) {
    openSession(session, historyArchive: true);
    switchToSession(session.id);
    final taskId = session.taskBoundTaskId;
    if (taskId != null && taskId.isNotEmpty) {
      unawaited(_sessionService.markTaskVisited(taskId));
    }
  }

  void _activateSession(Session session) {
    if (session.isChat) {
      openSession(
        session,
        historyArchive: session.taskBoundTaskId?.isNotEmpty == true,
      );
      switchToSession(session.id);
    } else {
      // Terminals live in a pushed route; hand it to MainShell to navigate.
      _pendingTerminalSession = session;
      notifyListeners();
    }
  }

  // ── App lifecycle ──────────────────────────────────────────────────────────

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      if (!settings.isMachineScoped) fcm.refresh();
      // Back in the foreground — the keep-alive foreground service (if it was
      // running) is no longer needed; drop its ongoing notification + wake lock.
      if (!settings.isMachineScoped) BackgroundKeepAlive.stop();
      _backgroundedAt = null;
      _isInBackground = false;
      // Return to the foreground: we don't guess whether the OS froze the
      // socket — ensureAlive probes the actual connection instead.
      //  • Healthy socket (short glance, Android keep-alive) → stays up, zero
      //    interruption, no "Connecting…" flash or history reload.
      //  • Half-open (iOS froze it in the background) → ChatService's probe
      //    window detects the missing pong within ~4s and reconnects; if it
      //    already fell past the stale threshold it reconnects immediately.
      //  • Already dropped → reconnect right away, skipping the backoff wait.
      // Previously a background >30s unconditionally tore the socket down and
      // reloaded history (p.reconnect), even when the OS had kept it alive —
      // the "switch away and it re-initializes" jank this removes.
      for (final p in _providers.values) {
        p.isInBackground = false;
        p.ensureAlive();
      }
    } else if (state == AppLifecycleState.paused ||
        state == AppLifecycleState.hidden) {
      _backgroundedAt ??= DateTime.now();
      _isInBackground = true;
      // Going to the background with an open chat: keep the process (and its
      // live sockets) alive via the Android foreground service, so streaming
      // continues instead of freezing. Opt-in + Android-only (see
      // BackgroundKeepAlive); a no-op otherwise.
      if (!settings.isMachineScoped && settings.keepAliveEnabled && _providers.isNotEmpty) {
        BackgroundKeepAlive.start();
      }
      for (final p in _providers.values) {
        p.isInBackground = true;
      }
    }
  }

  // ── Dashboard load (directories + sessions in parallel) ───────────────────

  Future<void> loadDashboard() async {
    if (_disposed) return;
    try {
      // 排布与目录/会话一起取：晚一步到就意味着列表先按创建顺序画一遍、再跳到
      // 用户排好的顺序。它自己吞掉失败（拿不到 = 默认顺序），不会拖垮这次加载。
      final results = await Future.wait([
        _sessionService.fetchDirectories(),
        _sessionService.fetchSessions(),
        uiLayout.ensureLoaded(),
      ]);
      if (_disposed) return;
      _directories = results[0] as List<Directory>;
      _sessions = results[1] as List<Session>;
      for (final s in _sessions) {
        _providers[s.id]?.setDisplayName(
          s.label?.isNotEmpty == true ? s.label! : s.id,
          // Directory names load with this same dashboard fetch — a provider
          // opened before that (e.g. from a notification tap) was constructed
          // with an empty dirName and never got one.
          dirName: _dirNameFor(s.dirId),
        );
      }
      for (final s in _taskBoundSessionsById.values) {
        final provider = _providers[s.id];
        if (provider == null) continue;
        final dir = _dirNameFor(s.dirId);
        if (dir.isNotEmpty) {
          provider.setDisplayName(
            provider.displayName,
            dirName: dir,
          );
        }
      }
      _loadingSessions = false;
      _sessionsError = null;
      notifyListeners();
      // A notification tap may have arrived before the list was ready — open
      // its session now that it (hopefully) exists.
      final pendingId = _pendingNotificationSessionId;
      if (pendingId != null) {
        var matched = false;
        for (final s in _sessions) {
          if (s.id == pendingId) {
            _pendingNotificationSessionId = null;
            _activateSession(s);
            matched = true;
            break;
          }
        }
        if (!matched && !_resolvingPendingNotification) {
          unawaited(
            _resolvePendingTaskBoundAfterDashboard(
              pendingId,
              _notificationOpenGeneration,
            ),
          );
        }
      }
    } catch (e) {
      if (_disposed) return;
      _loadingSessions = false;
      _sessionsError = e.toString();
      notifyListeners();
    }
  }

  /// Back-compat for any call sites still using the old name.
  Future<void> loadSessions() => loadDashboard();

  // ── Grouping helpers ──────────────────────────────────────────────────────

  /// Returns sessions scoped to a directory, split by (cli, kind).
  /// Superseded by [sessionsByKind] when the fleet moved to kind-only grouping;
  /// kept for callers that still want the cli split, and ordered the same way.
  Map<String, List<Session>> sessionsByCliKind(String dirId) {
    final groups = <String, List<Session>>{
      'claude_terminal': [],
      'claude_chat': [],
      'codex_terminal': [],
      'codex_chat': [],
      'opencode_terminal': [],
      'opencode_chat': [],
      'zcode_terminal': [],
      'zcode_chat': [],
      'qoder_terminal': [],
      'qoder_chat': [],
    };
    for (final s in _sessions) {
      if (s.dirId != dirId) continue;
      final key = '${s.cli.name}_${s.kind.name}';
      groups.putIfAbsent(key, () => []).add(s);
    }
    return groups.map((key, ss) => MapEntry(key, orderFleetSessions(ss)));
  }

  /// Returns sessions scoped to a directory, split by kind only
  /// (`{chat: [...], terminal: [...]}`) - aligned to the web fleet's new
  /// kind-only grouping. `kind` defaults to terminal when absent. Each group is
  /// in creation order via [compareSessionsByCreation], mirroring web's
  /// sortSessionsByCreation: a fleet list that reorders itself whenever a
  /// session streams is unreadable, so activity deliberately does not move
  /// cards.
  /// 用户在这个 fleet 里拖过的顺序会盖在创建顺序之上；没拖过的会话（含拖拽之后
  /// 新建的）仍按创建时间落位。
  Map<String, List<Session>> sessionsByKind(String dirId) =>
      groupFleetSessionsByKind(
        _sessions,
        dirId,
        manualOrder: uiLayout.sessionOrderOf(dirId),
      );

  /// 把某个 fleet 里的会话顺序写回服务端并刷新列表。[orderedIds] 是拖拽后该组
  /// 屏幕上的完整顺序（见 utils/manual_order.dart 的 reorderAround）。
  Future<void> saveFleetSessionOrder(
    String dirId,
    List<String> orderedIds,
  ) async {
    final write = uiLayout.saveSessionOrder(dirId, orderedIds);
    // 乐观写已经改过内存里的排布，先重绘再等请求落地，卡片才跟手。
    notifyListeners();
    await write;
    notifyListeners();
  }

  /// The special `__aux__` session (voice refine / intent classifier), if loaded.
  Session? get auxSession {
    for (final s in _sessions) {
      if (s.isAux) return s;
    }
    return null;
  }

  // ── Notifications ──────────────────────────────────────────────────────────

  /// Raise a local notification for a workspace-level aux-AI verdict. This is
  /// how sessions the user never opened (no chat socket) still ping the
  /// dashboard. On iOS even the currently visible session can alert.
  /// The same verdict can also
  /// arrive over an open session's chat socket; NotificationService de-dups the
  /// two by id, so this and ChatProvider._maybeNotify never double-fire.
  void handleWorkspaceNotify(String sessionId, String state, String message) {
    // Running = in-progress status update. Don't fire a push notification —
    // it's a status update, not an alert. Only succeeded/waiting warrant
    // interrupting the user.
    if (state == 'running') return;
    if (!NotificationService.shouldNotifySession(
      sessionId: sessionId,
      isActive: sessionId == _activeSessionId,
      isInBackground: _isInBackground,
    )) {
      return;
    }
    final who = _displayTitleFor(sessionId);
    // This workspace channel only carries the coarse state, but
    // workspace_service._handle already wrote the exact classify letter onto
    // the session status (and notified listeners) just before calling us, so
    // the wording matches what chat/voice call would say for the same verdict.
    final outcome = classifyNotificationWord(
      liveStatus(sessionId)?.classifyState ?? state,
    );
    final payload = NotificationService.encodePayload(
      sessionId,
      machineId: settings.machineId,
    );
    NotificationService.show(
      title: 'MultiCC · $who: $outcome',
      body: message.isNotEmpty ? message : who,
      id: payload.hashCode,
      payload: payload,
    );
  }

  /// Apply a live label change (server `session_updated` push) to every place
  /// a title is rendered: the immutable [Session] entry in the fleet lists and
  /// any open chat provider's header. A null/empty label falls back to the
  /// session id — never keeps the stale previous title.
  void applySessionLabel(String sessionId, String? label) {
    final clean = label?.trim();
    final alias = (clean != null && clean.isNotEmpty) ? clean : null;
    var touched = false;
    for (var i = 0; i < _sessions.length; i++) {
      final s = _sessions[i];
      if (s.id != sessionId) continue;
      if (s.label == alias) {
        touched = true; // already current — still refresh the provider below
      } else {
        _sessions[i] = s.copyWith(label: alias);
        touched = true;
      }
      break;
    }
    _providers[sessionId]?.setDisplayName(alias ?? sessionId);
    if (touched || _providers.containsKey(sessionId)) notifyListeners();
  }

  /// 用户可读会话名（label 优先，回退 id）。给派发队列这类跨会话 UI 解析
  /// 对端会话用；未加载的会话（比如别的目录里的）就显示原始 id。
  String sessionDisplayName(String id) {
    for (final s in _sessions) {
      if (s.id == id) return s.label?.isNotEmpty == true ? s.label! : s.id;
    }
    return id;
  }

  /// Resolve a directory id to its display name (empty if unknown / not loaded).
  String _dirNameFor(String? dirId) {
    if (dirId == null || dirId.isEmpty) return '';
    for (final d in _directories) {
      if (d.id == dirId) return d.name;
    }
    return '';
  }

  /// Human-facing session identity in the form `directory / alias` (alias falls
  /// back to the id; directory is omitted when unknown).
  String _displayTitleFor(String id) {
    for (final s in _sessions) {
      if (s.id == id) {
        final label = (s.label?.isNotEmpty == true) ? s.label! : s.id;
        final dir = _dirNameFor(s.dirId);
        return dir.isNotEmpty ? '$dir / $label' : label;
      }
    }
    return id;
  }

  // ── Multi-session management ───────────────────────────────────────────────

  /// Open (or reuse) a chat connection for a session. Only meaningful for
  /// `kind == chat` sessions; terminals run in a separate TerminalService.
  ChatProvider openSession(Session session, {bool historyArchive = false}) {
    // Ops payloads (`/api/air/tasks/:id/open`) carry the real switch value for
    // task-bound sessions that the fleet list never returns — remember it
    // before the header asks. Fleet rows keep the list as the source of truth.
    _autoCommitById[session.id] = session.autoCommit;
    _autoSyncById[session.id] = session.autoSync;
    if (session.taskBoundTaskId?.isNotEmpty == true) {
      _taskBoundSessionsById[session.id] = session;
    }
    final initialUserText = _pendingInitialUserSessionId == session.id
        ? _pendingInitialUserText
        : null;
    final initialUserClientMsgId = _pendingInitialUserSessionId == session.id
        ? _pendingInitialUserClientMsgId
        : null;
    if (_pendingInitialUserSessionId == session.id) {
      _pendingInitialUserSessionId = null;
      _pendingInitialUserText = null;
      _pendingInitialUserClientMsgId = null;
    }
    if (_providers.containsKey(session.id)) {
      final provider = _providers[session.id]!;
      provider.setHistoryArchive(historyArchive);
      if (initialUserText != null && initialUserText.isNotEmpty) {
        provider.seedInitialUserMessage(
          initialUserText,
          clientMsgId: initialUserClientMsgId,
        );
      }
      return provider;
    }
    final provider =
        ChatProvider(
            settings: settings,
            sessionName: session.id,
            displayName: session.label?.isNotEmpty == true
                ? session.label!
                : session.id,
            dirName: _dirNameFor(session.dirId),
            sessionCwd: session.cwd,
            initialCli: session.cli,
            historyArchive: historyArchive,
            taskBoundTaskId: session.taskBoundTaskId,
            initialUserText: initialUserText,
            initialUserClientMsgId: initialUserClientMsgId,
            onSessionConfigChanged: loadDashboard,
          )
          ..isActive = false
          ..isInBackground = _isInBackground;
    _providers[session.id] = provider;
    return provider;
  }

  /// Switch the visible chat session.
  void switchToSession(String id) {
    if (_pendingNotificationSessionId != null &&
        _pendingNotificationSessionId != id) {
      _cancelPendingNotificationOpen();
    }
    _pendingChatOpen = null;
    if (_activeSessionId != null && _providers.containsKey(_activeSessionId!)) {
      _providers[_activeSessionId!]!.isActive = false;
    }
    _activeSessionId = id;
    if (_providers.containsKey(id)) {
      _providers[id]!.isActive = true;
    }
    notifyListeners();
  }

  /// Open [session]'s chat and request a deep-link focus on [focusMessageId]
  /// (the chat scrolls to + highlights that message once its history loads).
  /// A null / empty [focusMessageId] - or a non-chat session - behaves exactly
  /// like a normal open (no focus stashed). Terminals ignore the focus.
  void openSessionWithFocus(
    Session session, {
    String? focusMessageId,
    bool historyArchive = false,
  }) {
    if (focusMessageId != null && focusMessageId.isNotEmpty && session.isChat) {
      _pendingFocusSessionId = session.id;
      _pendingFocusMessageId = focusMessageId;
    } else {
      _pendingFocusSessionId = null;
      _pendingFocusMessageId = null;
    }
    openSession(session, historyArchive: historyArchive);
    switchToSession(session.id);
  }

  /// Consume the pending deep-link focus for [sessionId]. Returns the message
  /// id to focus on, or null if there is no pending focus / it was meant for a
  /// different session (guards against a stale focus leaking to the wrong
  /// chat). Always clears the stash.
  String? consumeFocusMessage(String sessionId) {
    final match =
        _pendingFocusSessionId == sessionId && _pendingFocusMessageId != null;
    final focus = match ? _pendingFocusMessageId : null;
    _pendingFocusSessionId = null;
    _pendingFocusMessageId = null;
    return focus;
  }

  /// Go back to session list (no active session).
  void goToSessionList() {
    _pendingChatOpen = null;
    if (_activeSessionId != null && _providers.containsKey(_activeSessionId!)) {
      _providers[_activeSessionId!]!.isActive = false;
    }
    _activeSessionId = null;
    notifyListeners();
  }

  /// Close a background chat connection.
  void closeSession(String id) {
    final p = _providers.remove(id);
    p?.dispose();
    if (_activeSessionId == id) {
      _activeSessionId = null;
    }
    notifyListeners();
  }

  // ── Session actions (REST) ─────────────────────────────────────────────────

  Future<void> deleteSession(String id, {bool force = false}) async {
    await _sessionService.deleteSession(id, force: force);
    closeSession(id);
    loadDashboard();
  }

  Future<void> restartSession(String id) async {
    await _sessionService.restartSession(id);
    loadDashboard();
  }

  Future<void> renameSession(String id, String? label) async {
    await _sessionService.updateSessionLabel(id, label);
    await loadDashboard();
  }

  Future<SessionCliConfig> fetchSessionCliConfig(String id) =>
      _sessionService.fetchSessionCliConfig(id);

  Future<SessionCliConfig> switchSessionCli(
    String id,
    SessionCli cli, {
    bool fresh = false,
  }) async {
    final config = await _sessionService.switchSessionCli(
      id,
      cli,
      fresh: fresh,
    );
    for (final provider in _providers.values) {
      if (provider.executionSessionName != id) continue;
      if (config.deferred) {
        // Deferred: the server kept the old CLI live and staged the picked one
        // for the next turn. The app must still show what was picked (web does
        // the same — its pills read the staged config), otherwise the header
        // keeps showing the old CLI and the AI chip the old CLI's providers.
        provider.applyPendingConfiguration(config.pending);
      } else {
        provider.applyCliConfig(config);
      }
    }
    // 列表刷新自己吞错，放后台：保存回执一到就算完成，不再多等一趟隧道往返。
    unawaited(loadDashboard());
    return config;
  }

  // ── CLI install (thin forward to SessionService) ──────────────────────────

  Future<Map<String, dynamic>> fetchCliInstallSpecs() =>
      _sessionService.fetchCliInstallSpecs();

  Future<Map<String, dynamic>> installCli(String cli) =>
      _sessionService.installCli(cli);

  Future<Map<String, dynamic>> fetchCliInstallStatus(String jobId) =>
      _sessionService.fetchCliInstallStatus(jobId);

  // ── Directory + session creation ──────────────────────────────────────────

  Future<Directory> createDirectory({
    required String name,
    required String path,
  }) async {
    final d = await _sessionService.createDirectory(name: name, path: path);
    await loadDashboard();
    return d;
  }

  Future<void> renameDirectory(String id, String name) async {
    await _sessionService.updateDirectoryName(id, name);
    await loadDashboard();
  }

  Future<void> deleteDirectory(String id) async {
    await _sessionService.deleteDirectory(id, force: true);
    // Drop any chat providers whose session lived in this directory
    final removed = _sessions
        .where((s) => s.dirId == id)
        .map((s) => s.id)
        .toList();
    for (final sid in removed) {
      final p = _providers.remove(sid);
      p?.dispose();
      if (_activeSessionId == sid) _activeSessionId = null;
    }
    await loadDashboard();
  }

  Future<Session> createSessionInDir({
    required String dirId,
    required SessionCli cli,
    required SessionKind kind,
    String? label,
    String? model,
    String? provider,
    String? effort,
    bool claudeWorkflow = false,
    bool preferSubtasks = false,
    String? agent,
    String? rolePrompt,
    Map<String, String?>? cliAccounts,
  }) async {
    final s = await _sessionService.createSessionInDir(
      dirId: dirId,
      cli: cli,
      kind: kind,
      label: label,
      model: model,
      provider: provider,
      effort: effort,
      claudeWorkflow: claudeWorkflow,
      preferSubtasks: preferSubtasks,
      agent: agent,
      rolePrompt: rolePrompt,
      cliAccounts: cliAccounts,
    );
    await loadDashboard();
    return s;
  }

  Future<void> updateSessionModel(String id, String model) async {
    await _sessionService.updateSessionModel(id, model);
    await loadDashboard();
  }

  Future<void> updateSessionEffort(String id, String effort) async {
    await _sessionService.updateSessionEffort(id, effort);
    await loadDashboard();
  }

  Future<void> updateSessionAIConfig(
    String id, {
    required String provider,
    required String model,
    required String effort,
    bool? claudeWorkflow,
    bool? preferSubtasks,
    SessionProviderSelection? providerSelection,
    SessionSubagent? subagent,
    bool clearSubagent = false,
    String? agent,
    Map<String, String?>? cliAccounts,
  }) async {
    await _sessionService.updateSessionAIConfig(
      id,
      provider: provider,
      providerSelection: providerSelection,
      model: model,
      effort: effort,
      claudeWorkflow: claudeWorkflow,
      preferSubtasks: preferSubtasks,
      subagent: subagent,
      clearSubagent: clearSubagent,
      agent: agent,
      cliAccounts: cliAccounts,
    );
    // 配额条对齐（再读一次会话配置）与列表刷新都自己吞错，放后台并行跑：保存
    // 回执一到就算完成，不再串行多等两趟隧道往返。
    unawaited(
      Future.wait([_syncChatProviderAfterProviderChange(id), loadDashboard()]),
    );
  }

  Future<void> updateSessionProvider(String id, String provider) async {
    await _sessionService.updateSessionProvider(id, provider);
    await _syncChatProviderAfterProviderChange(id);
    // Server auto-fills the session model from the new provider's model list.
    // loadDashboard() refreshes _sessions with the updated model from the server.
    await loadDashboard();
  }

  /// A provider-only change (same CLI) triggers no WS broadcast, so an open
  /// chat screen's quota bars would keep the OLD provider until the next
  /// cli_switched event or reconnect. Re-fetch the session config and hand its
  /// providerBaseUrl to the chat provider - the app mirror of the web's
  /// updateProviderBtn() -> setProviderBaseUrl() right after saveSession.
  Future<void> _syncChatProviderAfterProviderChange(String id) async {
    if (!_providers.values.any((p) => p.executionSessionName == id)) return;
    try {
      final config = await _sessionService.fetchSessionCliConfig(id);
      for (final provider in _providers.values) {
        if (provider.executionSessionName == id) {
          provider.applyProviderSwitch(config);
        }
      }
    } catch (_) {
      // Non-fatal: bars keep the previous provider until the next CLI switch
      // broadcast or reconnect re-learns it.
    }
  }

  Future<void> updateSessionRolePrompt(String id, String rolePrompt) async {
    await _sessionService.updateSessionRolePrompt(id, rolePrompt);
    await loadDashboard();
  }

  Future<String> fetchSessionMemory(String id) =>
      _sessionService.fetchSessionMemory(id);

  Future<void> updateSessionMemory(String id, String memory) async {
    await _sessionService.updateSessionMemory(id, memory);
  }

  /// Flip the session-level auto-commit switch (web's `#auto-commit-btn`).
  ///
  /// The local list is updated optimistically *after* the server accepts it, so
  /// a failed PATCH leaves the header showing the truth instead of a state the
  /// server never stored. Throws on failure — callers surface the message.
  Future<void> updateSessionAutoCommit(String id, bool value) async {
    await _sessionService.updateSessionAutoCommit(id, value);
    _autoCommitById[id] = value;
    for (var i = 0; i < _sessions.length; i++) {
      final s = _sessions[i];
      if (s.id != id) continue;
      _sessions[i] = s.copyWith(autoCommit: value);
      break;
    }
    notifyListeners();
  }

  /// Flip the session-level auto-sync switch (web's `#auto-sync-btn`).
  Future<void> updateSessionAutoSync(String id, bool value) async {
    await _sessionService.updateSessionAutoSync(id, value);
    _autoSyncById[id] = value;
    for (var i = 0; i < _sessions.length; i++) {
      final s = _sessions[i];
      if (s.id != id) continue;
      _sessions[i] = s.copyWith(autoSync: value);
      break;
    }
    notifyListeners();
  }

  // ── Cleanup ────────────────────────────────────────────────────────────────

  @override
  void notifyListeners() {
    if (_disposed) return;
    if (!settings.isMachineScoped) fcm.setActiveSession(_activeSessionId);
    super.notifyListeners();
  }

  @override
  void dispose() {
    _disposed = true;
    if (!settings.isMachineScoped) {
      NotificationService.clearSelectHandler(openSessionFromNotification);
    }
    fcm.dispose();
    _pendingChatOpen = null;
    WidgetsBinding.instance.removeObserver(this);
    _refreshTimer?.cancel();
    for (final p in _providers.values) {
      p.dispose();
    }
    _providers.clear();
    super.dispose();
  }
}
