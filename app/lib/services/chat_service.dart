import 'dart:async';
import 'dart:convert';
import 'package:web_socket_channel/web_socket_channel.dart';
import 'package:http/http.dart' as http;

import '../models/message.dart';
import '../providers/admission_notes.dart';
import 'chat_debug_log.dart';
import 'provider_route_gate.dart';
import 'chat_shell_view.dart';
import 'settings_service.dart';
import 'ws_ticket_service.dart';

enum ChatConnectionState { disconnected, connecting, connected }

class ChatEvent {
  final String type;
  final dynamic payload;
  ChatEvent(this.type, this.payload);
}

class QueueActionException implements Exception {
  final int statusCode;
  final String code;

  /// 服务端随 queued_entry_text_too_long 回传的长度上限（字符数），
  /// 老服务端没有这个字段时为 null，调用方用默认值兜底。
  final int? limit;
  const QueueActionException(this.statusCode, this.code, {this.limit});

  @override
  String toString() => code;
}

class ChatService {
  final SettingsService settings;
  final String sessionName;
  final String sessionCwd;
  bool historyArchive;
  final WsTicketConnectionGate _wsAuth;
  final WebSocketChannel Function(Uri) _connectChannel;
  final http.Client _httpClient;
  final bool _ownsHttpClient;

  WebSocketChannel? _channel;
  StreamSubscription? _sub;
  final _controller = StreamController<ChatEvent>.broadcast();
  final ProviderRouteGate _providerRouteGate = ProviderRouteGate();

  ChatConnectionState _state = ChatConnectionState.disconnected;
  ChatConnectionState get state => _state;

  String? _sessionId;
  String? get sessionId => _sessionId;

  int _reconnectAttempt = 0;
  Timer? _reconnectTimer;
  bool _disposed = false;
  // The source session was deleted (its task removed from the board). Retrying
  // can never succeed, so every reconnect path stops here instead of spinning
  // on "Connecting…" forever; the screen shows a "task deleted" notice.
  bool _gone = false;
  bool get sessionGone => _gone;
  bool isStreaming = false;
  // Cancel requested while WS was disconnected — resend on reconnect, matching
  // the web client's _pendingCancel. Without this, a cancel tapped during a
  // brief disconnect is silently dropped and the user is stuck streaming.
  bool _pendingCancel = false;
  // User tapped cancel (connected case). Set so that late stream_event frames
  // from the dying CLI process can't flip isStreaming back on. Cleared when a
  // new turn begins (send) or the stream truly ends (stream_end/result/error).
  bool _cancelRequested = false;
  String? _cancelledTurnId;
  String? _pendingUserInputRequestId;
  String? _pendingUserInputTurnId;
  String? _executionSessionName;
  bool _usesTaskShell = false;
  String? _controlTurnId;
  // Live running turn identity eligible for cancel controls. Distinct from
  // `_controlTurnId` / `_pendingUserInputTurnId`, which may carry a finished
  // turn's id for answering a pending question while `isStreaming == false`.
  String? _activeTurnId;
  Map<String, dynamic>? _pendingShellInput;
  // Dedicated in-flight slot for task-shell cancel so a queued user message
  // never blocks cancelling the running turn, and a duplicate cancel tap
  // deduplicates cleanly instead of emitting a false error.
  Map<String, dynamic>? _pendingCancelMessage;
  // 投递确认（task_shell_routed）丢失时 _pendingShellInput 会永远非空，之后每次
  // send() 都在下面直接 return null —— socket 明明是通的，用户却只看到「连接中断，
  // 请重试」，且重试多少次都发不出去（服务端一条 queued 都没有）。确认帧正常几秒
  // 就到，等不到就当上一条丢了，不能让本地状态把发送通道永久锁死。
  DateTime? _pendingShellInputAt;
  /// 上一条「已发出、等投递确认」的消息最多等这么久，超过即认定确认帧丢了
  /// 并允许新消息照发。测试注入 [Duration.zero] 覆盖这条自愈路径。
  final Duration shellInputConfirmTimeout;
  bool get shellInputAwaitingConfirm => _pendingShellInput != null;
  final Map<String, String> _shellClientIds = {};
  final List<Map<String, dynamic>> _shellAdmissionEvents = [];
  String get executionSessionName => _executionSessionName ?? sessionName;
  int _messageSequence = 0;
  int _connectGeneration = 0;
  late final ChatShellView _shellView = ChatShellView(sessionName);
  bool get hasShellHistory => _shellView.shellId != null;

  /// 本会话所属的任务壳（Open 之后才有）。产物边栏拿它当 scope
  /// （`GET /api/task-shells/:shellId/artifacts`）。
  String? get shellId => _shellView.shellId;

  // ── Heartbeat: detect "half-open" sockets ──
  // When the phone sleeps / network switches, the OS can freeze the socket
  // without ever firing onDone/onError, leaving a dead connection that still
  // looks `connected`. We ping periodically and, if no traffic arrives for a
  // while, treat the socket as dead and reconnect — instead of the user being
  // stuck with a frozen chat that only an app restart could fix.
  Timer? _heartbeatTimer;
  DateTime _lastActivity = DateTime.now();
  static const _pingInterval = Duration(seconds: 15);
  static const _staleThreshold = Duration(seconds: 35);
  // Foreground-return probe: after ensureAlive() pings, give the socket a short
  // window to answer. A frozen (half-open) socket yields no pong, and waiting
  // for the 15s heartbeat cycle makes a post-background return feel broken —
  // so if no frame arrives within the window we reconnect immediately.
  Timer? _probeTimer;
  static const _probeWindow = Duration(seconds: 4);

  Stream<ChatEvent> get events => _controller.stream;

  String? initialSessionId;

  ChatService({
    required this.settings,
    required this.sessionName,
    required this.sessionCwd,
    this.initialSessionId,
    String? initialExecutionSessionName,
    this.historyArchive = false,
    this.shellInputConfirmTimeout = const Duration(seconds: 12),
    WsTicketClient? wsTicketClient,
    WebSocketChannel Function(Uri)? channelFactory,
    http.Client? httpClient,
  }) : _executionSessionName = initialExecutionSessionName,
       _wsAuth = WsTicketConnectionGate(wsTicketClient ?? WsTicketClient()),
       _connectChannel = channelFactory ?? WebSocketChannel.connect,
       _httpClient = httpClient ?? http.Client(),
       _ownsHttpClient = httpClient == null;

  Uri _buildChatUri({String? resumeId}) {
    final params = <String, String>{};
    if (sessionCwd.isNotEmpty) params['cwd'] = sessionCwd;
    if (executionSessionName.isNotEmpty) {
      params['session'] = executionSessionName;
    }
    if (_shellView.shellId != null) params['shell'] = _shellView.shellId!;
    if (historyArchive) params['historyScope'] = 'archive';
    if (resumeId != null && resumeId.isNotEmpty) params['resume'] = resumeId;
    return buildMulticcWebSocketUri(
      host: settings.host,
      path: MulticcWsPath.chat,
      query: params,
    );
  }

  void connect() {
    if (_disposed || _gone) return;
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    _heartbeatTimer?.cancel();
    _heartbeatTimer = null;
    _probeTimer?.cancel();
    _probeTimer = null;

    _state = ChatConnectionState.connecting;
    _emit('state_change', _state);

    _wsAuth.invalidate();
    unawaited(_prepareConnection(++_connectGeneration));
  }

  Future<void> _prepareConnection(int generation) async {
    late WsTicketAttempt attempt;
    try {
      final active = await _shellView.prepare((path, body) {
        final uri = Uri.parse(_url(path));
        return (body == null ? _httpClient.get(uri, headers: _headers)
            : _httpClient.post(uri, headers: _headers, body: body))
            .timeout(const Duration(seconds: 15));
      });
      if (_disposed || generation != _connectGeneration) return;
      if (hasShellHistory && active != executionSessionName) {
        _executionSessionName = active;
        _sessionId = null;
        initialSessionId = null;
      }
      final socketUri = _buildChatUri(resumeId: _sessionId ?? initialSessionId);
      // 调试面板：Web 的 `dbg('ws', 'connect() → ' + debugUrl)`。token/ticket
      // 都不在 socketUri 里（走票据交换），所以整条打印出来是安全的。
      dbg('ws', 'connect() → $socketUri');
      attempt = _wsAuth.begin(
        socketUri: socketUri,
        ticketEndpoint: Uri.parse(settings.buildHttpUrl('/api/auth/ws-ticket')),
        accessToken: settings.token,
      );
    } on ChatSessionGoneException catch (e) {
      if (!_disposed && generation == _connectGeneration) _markGone(e.code);
      return;
    } catch (e) {
      // Web 的 `ticket exchange failed — retry scheduled`。
      dbg('ws', 'ticket exchange failed ($e) — retry scheduled');
      if (!_disposed && generation == _connectGeneration) _scheduleReconnect();
      return;
    }
    await _connectAuthorized(attempt);
  }

  Future<void> _connectAuthorized(WsTicketAttempt attempt) async {
    Uri url;
    try {
      url = await attempt.authorizedUri;
      if (_disposed || !attempt.isCurrent) return;
      final channel = _connectChannel(url);
      if (_disposed || !attempt.isCurrent) {
        await channel.sink.close();
        return;
      }
      _channel = channel;
      _sub?.cancel();
      _providerRouteGate.resetConnection();
      _sub = channel.stream.listen(
        (raw) {
          if (attempt.isCurrent && _channel == channel) _onMessage(raw);
        },
        onError: (Object e) {
          if (attempt.isCurrent && _channel == channel) {
            dbg('ws', 'socket error ($e)');
            _scheduleReconnect();
          }
        },
        onDone: () {
          if (attempt.isCurrent && _channel == channel) {
            dbg('ws', 'onclose — (isStreaming=$isStreaming)');
            _scheduleReconnect();
          }
        },
      );
      // Don't claim "connected" until the WebSocket handshake actually
      // completes — connect() returns immediately and a failed handshake only
      // surfaces asynchronously. Marking connected early would leave a dead
      // socket showing a green dot with no way to manually reconnect.
      channel.ready
          .then((_) {
            if (_disposed || !attempt.isCurrent || _channel != channel) return;
            _state = ChatConnectionState.connected;
            _reconnectAttempt = 0;
            _lastActivity = DateTime.now();
            _startHeartbeat();
            // Web 的 `dbg('ws', 'onopen — 连接已建立')`。
            dbg('ws', 'onopen — 连接已建立');
            final pendingShellInput = _pendingShellInput;
            if (pendingShellInput != null) {
              // 重连后重发一次：投递确认很可能就是在断线窗口里丢的。时间戳跟着
              // 刷新，否则刚重发出去就会被 send() 判成「等了很久」而立刻丢弃。
              _pendingShellInputAt = DateTime.now();
              channel.sink.add(jsonEncode(pendingShellInput));
            }
            final pendingCancelMessage = _pendingCancelMessage;
            if (pendingCancelMessage != null) {
              channel.sink.add(jsonEncode(pendingCancelMessage));
            }
            // Flush a cancel that was requested while disconnected — the server
            // never saw it, so the CLI process is still running.
            if (_pendingCancel) {
              _pendingCancel = false;
              try {
                channel.sink.add(jsonEncode({'type': 'cancel'}));
              } catch (_) {}
            }
            _emit('state_change', _state);
          })
          .catchError((Object e) {
            if (_disposed || !attempt.isCurrent || _channel != channel) return;
            dbg('ws', 'handshake failed ($e)');
            _scheduleReconnect();
          });
    } catch (e) {
      dbg('ws', 'socket error — (握手/建连失败: $e)');
      if (!_disposed && attempt.isCurrent) _scheduleReconnect();
    }
  }

  void _onMessage(dynamic raw) {
    // Any inbound frame (including `pong`) proves the socket is alive.
    _lastActivity = DateTime.now();
    try {
      final msg = jsonDecode(raw as String) as Map<String, dynamic>;
      if (msg['type'] == 'pong') return;
      if (!_providerRouteGate.accept(msg)) return;
      _handleMessage(_shellView.event(msg, executionSessionName));
    } catch (_) {}
  }

  void _startHeartbeat() {
    _heartbeatTimer?.cancel();
    _heartbeatTimer = Timer.periodic(_pingInterval, (_) {
      if (_disposed || _state != ChatConnectionState.connected) return;
      // No traffic since the last ping cycle → the socket is half-open/dead.
      if (DateTime.now().difference(_lastActivity) > _staleThreshold) {
        _scheduleReconnect();
        return;
      }
      try {
        _channel?.sink.add(jsonEncode({'type': 'ping'}));
      } catch (_) {
        _scheduleReconnect();
      }
    });
  }

  /// Lightweight "is this socket still good?" probe, used when the app comes
  /// back from a SHORT background (lock-screen glance, app switch). Unlike
  /// [connect]/reconnect it does NOT tear down a healthy socket — so the user
  /// sees no "Connecting…" flash or history reload on every unlock.
  ///
  ///  • Not connected (already dropped / mid-backoff) → reconnect immediately,
  ///    skipping the backoff wait.
  ///  • Connected but silent past the stale window (socket likely frozen across
  ///    the background) → treat as dead and reconnect now.
  ///  • Connected and recently active → just ping and restart the heartbeat
  ///    cadence. A truly-dead socket yields no pong and the heartbeat reconnects
  ///    within one cycle; a live one keeps serving with zero interruption.
  void ensureAlive() {
    if (_disposed || _gone) return;
    // Already mid-handshake — let it finish rather than restarting it.
    if (_state == ChatConnectionState.connecting) return;
    if (_state == ChatConnectionState.disconnected) {
      _reconnectAttempt = 0;
      _reconnectTimer?.cancel();
      _reconnectTimer = null;
      connect();
      return;
    }
    if (DateTime.now().difference(_lastActivity) > _staleThreshold) {
      _scheduleReconnect();
      return;
    }
    try {
      _channel?.sink.add(jsonEncode({'type': 'ping'}));
      _startHeartbeat();
      _armProbe();
    } catch (_) {
      _scheduleReconnect();
    }
  }

  /// Arms a short "did the probe ping get a pong?" window after a foreground
  /// return. Any inbound frame (pong included) updates [_lastActivity]; if none
  /// arrives within [_probeWindow] the socket is half-open and we reconnect
  /// immediately instead of waiting for the next heartbeat cycle.
  void _armProbe() {
    _probeTimer?.cancel();
    final lastActivityAt = _lastActivity;
    _probeTimer = Timer(_probeWindow, () {
      _probeTimer = null;
      if (_disposed || _state != ChatConnectionState.connected) return;
      if (_lastActivity == lastActivityAt) _scheduleReconnect();
    });
  }

  Map<String, dynamic> _remapRecordClientId(Map<String, dynamic> record) {
    final id = record['clientMsgId']?.toString();
    if (id != null && _shellClientIds.containsKey(id)) {
      return {...record, 'clientMsgId': _shellClientIds[id]};
    }
    return record;
  }

  Map<String, dynamic> _remapShellEvent(Map<String, dynamic> msg) {
    var mapped = _remapRecordClientId(msg);
    final type = mapped['type'] as String? ?? '';
    if (type == 'chat_msg_meta' && mapped['message'] is Map) {
      mapped = {
        ...mapped,
        'message': _remapRecordClientId(
          Map<String, dynamic>.from(mapped['message'] as Map),
        ),
      };
    } else if (type == 'chat_history' && mapped['messages'] is List) {
      mapped = {
        ...mapped,
        'messages': [
          for (final item in mapped['messages'] as List)
            if (item is Map)
              _remapRecordClientId(Map<String, dynamic>.from(item))
            else
              item,
        ],
      };
    } else if (type == 'session_queue') {
      final next = Map<String, dynamic>.from(mapped);
      if (next['items'] is List) {
        next['items'] = [
          for (final item in next['items'] as List)
            if (item is Map)
              _remapRecordClientId(Map<String, dynamic>.from(item))
            else
              item,
        ];
      }
      if (next['active'] is Map) {
        next['active'] = _remapRecordClientId(
          Map<String, dynamic>.from(next['active'] as Map),
        );
      }
      mapped = next;
    }
    return mapped;
  }

  bool _shouldBufferUnmappedShellReceipt(Map<String, dynamic> msg) {
    final pending = _pendingShellInput;
    if (pending == null || pending['type'] != 'user_message') return false;
    final type = msg['type'] as String? ?? '';
    if (type == 'chat_history') return false;
    final receipt = msg['clientMsgId']?.toString();
    if (receipt == null ||
        !receipt.startsWith('sr_') ||
        _shellClientIds.containsKey(receipt)) {
      return false;
    }
    final pendingText = pending['text']?.toString();
    final msgText = (msg['message'] is Map
            ? (msg['message'] as Map)['content']
            : msg['message'])
        ?.toString();
    if (pendingText != null &&
        msgText != null &&
        msgText.isNotEmpty &&
        msgText != pendingText) {
      return false;
    }
    return true;
  }

  static String? _nonEmptyString(dynamic value) {
    if (value is! String) return null;
    final trimmed = value.trim();
    return trimmed.isEmpty ? null : trimmed;
  }

  void _handleMessage(Map<String, dynamic> msg) {
    final type = msg['type'] as String? ?? '';
    final incomingTurnId = _nonEmptyString(msg['turnId']);
    if (incomingTurnId != null) _controlTurnId = incomingTurnId;
    if (_shouldBufferUnmappedShellReceipt(msg)) {
      _shellAdmissionEvents.add(msg);
      return;
    }
    msg = _remapShellEvent(msg);
    if (type == 'error' && _pendingCancelMessage != null) {
      final errClientId = msg['clientMsgId']?.toString();
      final cancelClientId = _pendingCancelMessage?['clientMsgId']?.toString();
      if (errClientId != null &&
          errClientId.isNotEmpty &&
          errClientId == cancelClientId) {
        _pendingCancelMessage = null;
        if (msg['code']?.toString() == 'stale_control') {
          // The cancelled turn already finished or advanced on the server;
          // suppress raw stale_control error spam and let live turn/task_state
          // frames own the current UI state.
          _cancelRequested = false;
          _cancelledTurnId = null;
          return;
        }
      }
    }
    if (type == 'error' && _pendingShellInput != null) {
      final errClientId = msg['clientMsgId']?.toString();
      final pendingClientId = _pendingShellInput?['clientMsgId']?.toString();
      if (errClientId != null &&
          errClientId.isNotEmpty &&
          errClientId == pendingClientId) {
        _setPendingShellInput(null);
        final buffered = List<Map<String, dynamic>>.from(_shellAdmissionEvents);
        _shellAdmissionEvents.clear();
        for (final event in buffered) {
          _handleMessage(event);
        }
      }
    }
    switch (type) {
      case 'task_shell_routed':
        final clientId = msg['clientMsgId']?.toString();
        final receiptId = msg['receiptId']?.toString();
        if (clientId != null && receiptId != null) {
          _shellClientIds[receiptId] = clientId;
        }
        final matchesPendingCancel =
            clientId != null &&
            clientId.isNotEmpty &&
            clientId == _pendingCancelMessage?['clientMsgId']?.toString();
        if (matchesPendingCancel) {
          _pendingCancelMessage = null;
        }
        if (clientId == null ||
            clientId.isEmpty ||
            clientId == _pendingShellInput?['clientMsgId']?.toString()) {
          _setPendingShellInput(null);
        }
        final next = msg['sessionId']?.toString();
        final buffered = List<Map<String, dynamic>>.from(_shellAdmissionEvents);
        _shellAdmissionEvents.clear();
        if (next != null && next != executionSessionName) {
          _executionSessionName = next;
          _sessionId = null;
          initialSessionId = null;
          _controlTurnId = null;
          _activeTurnId = null;
          _pendingUserInputTurnId = null;
          _pendingCancelMessage = null;
          _cancelledTurnId = null;
          _setPendingShellInput(null);
          isStreaming = false;
          _emit('task_shell_routed', msg);
          _wsAuth.invalidate();
          unawaited(_sub?.cancel());
          unawaited(_channel?.sink.close());
          connect();
        } else {
          for (final event in buffered) {
            _handleMessage(event);
          }
        }
        break;
      case 'system':
        if (msg['subtype'] == 'init') {
          // Only the server's own init carries `is_streaming`. Claude CLI's
          // stream-json emits a `system/init` event too, but without this
          // field — it must not be treated as a (re)connect init, otherwise
          // it fires the "completed while disconnected" warning every turn.
          if (!msg.containsKey('is_streaming')) break;
          _usesTaskShell = msg['taskShell'] == true;

          _sessionId = (msg['session_id'] ?? msg['session'] ?? _sessionId)
              ?.toString();
          final serverStreaming = msg['is_streaming'] == true;
          if (msg.containsKey('activeTurnId')) {
            _activeTurnId = _nonEmptyString(msg['activeTurnId']);
          } else {
            _activeTurnId = serverStreaming ? incomingTurnId : null;
          }
          if (!serverStreaming) {
            _cancelledTurnId = null;
          }
          if (serverStreaming != isStreaming) {
            isStreaming = serverStreaming;
          }
          _emit('system_init', msg);
        } else if (msg['message'] != null) {
          _emit('system_msg', msg['message'].toString());
        }
        break;

      case 'session_id':
        if (msg['id'] != null) _sessionId = msg['id'].toString();
        break;

      case 'cli_switched':
        _emit('cli_switched', msg);
        break;

      // Deferred ("applies next turn") configuration: staged by a busy session
      // so the switch/PATCH cannot take effect immediately. Forwarded so the
      // header can show what the user picked instead of the old CLI/provider
      // until the next turn applies it.
      case 'session_configuration_pending':
        _emit('session_configuration_pending', msg);
        break;

      case 'session_configuration_applied':
        _emit('session_configuration_applied', msg);
        break;

      case 'provider_route_event':
        if (!_cancelRequested && incomingTurnId != null) {
          _activeTurnId = incomingTurnId;
        }
        _emit('provider_route_event', msg);
        break;

      case 'provider_auto_route':
        _emit('provider_auto_route', msg);
        break;

      case 'chat_history':
        final messages = msg['messages'];
        if (messages is List) {
          // Carry hasMore so the provider knows whether older history can be
          // fetched on scroll-up (paginated /history endpoint).
          _emit('chat_history', {
            'messages': messages,
            'hasMore': msg['hasMore'] == true,
          });
        }
        break;

      case 'stream_event':
        if (!_cancelRequested && incomingTurnId != null) {
          _activeTurnId = incomingTurnId;
        }
        final evt = msg['event'];
        if (evt is Map<String, dynamic>) {
          _handleStreamEvent(evt);
        }
        break;

      case 'assistant':
        final assistant = msg['message'];
        if (assistant is Map) {
          _emit('assistant', Map<String, dynamic>.from(assistant));
        }
        break;

      case 'part_delta':
        _emit('part_delta', msg);
        break;

      case 'turn_progress':
        _emit('part_delta', {
          'delta': {'type': 'turn_progress', 'progress': msg},
        });
        break;

      case 'reasoning':
        _emit('part_delta', {
          'delta': {
            'type': 'cli_reasoning',
            'id': msg['id'],
            'text': msg['text'],
            'snapshot': msg['snapshot'] == true,
          },
        });
        break;

      case 'user':
        _emit('user', msg);
        break;

      case 'held_query_boundary':
        _emit('held_query_boundary', msg);
        break;

      case 'result':
        isStreaming = false;
        _cancelRequested = false;
        if (incomingTurnId == null ||
            _activeTurnId == null ||
            incomingTurnId == _activeTurnId) {
          _activeTurnId = null;
          _pendingCancelMessage = null;
          _cancelledTurnId = null;
        }
        _emit('result', msg);
        break;

      case 'stream_start':
        if (_cancelRequested &&
            incomingTurnId != null &&
            _cancelledTurnId != null &&
            incomingTurnId != _cancelledTurnId) {
          // A genuinely new turn superseded the previous cancel.
          _cancelRequested = false;
          _cancelledTurnId = null;
          _pendingCancelMessage = null;
        }
        if (!_cancelRequested) {
          isStreaming = true;
          if (incomingTurnId != null) _activeTurnId = incomingTurnId;
        }
        _emit('stream_start', msg);
        break;

      case 'error':
        if (_isSessionMissingError(msg)) {
          _markGone(msg['code']?.toString() ?? 'session_not_found');
          break;
        }
        if (msg['notDelivered'] == true &&
            msg['clientMsgId'] == _pendingShellInput?['clientMsgId']) {
          _setPendingShellInput(null);
          _shellAdmissionEvents.clear();
        }
        isStreaming = false;
        _cancelRequested = false;
        _activeTurnId = null;
        _cancelledTurnId = null;
        _emit('error', msg['error']?.toString() ?? 'Unknown error');
        break;

      case 'notify':
        // Server-side aux-AI verdict that a turn finished / is waiting. The
        // client never judges this itself — it just renders the verdict.
        _emit('notify', {
          'state': (msg['state'] ?? 'completed').toString(),
          'message': (msg['message'] ?? '').toString(),
          'classifyState': msg['classifyState']?.toString(),
        });
        break;

      case 'stream_end':
        // Safety net: server confirms process exited — ensure isStreaming is
        // cleared. Without this, a cancel followed by a late-arriving
        // message_start (emitted by the CLI before it actually dies) can
        // re-set isStreaming=true, leaving the app stuck showing the stop
        // button + thinking bubble while the web client has already ended.
        isStreaming = false;
        _cancelRequested = false;
        if (incomingTurnId == null ||
            _activeTurnId == null ||
            incomingTurnId == _activeTurnId) {
          _activeTurnId = null;
          _pendingCancelMessage = null;
          _cancelledTurnId = null;
        }
        _emit('stream_end', msg);
        break;

      case 'chat_msg_meta':
        // Server saved a message and assigned its history id. The provider
        // tags the newest still-un-id'd bubble of that role so its delete
        // button goes live without waiting for a reload.
        _emit('chat_msg_meta', msg);
        break;

      case 'shell_history_update':
        _emit('shell_history_update', msg);
        break;

      case 'chat_history_reset':
        // A shell-wide clear carries this shell's own merged page, so it is
        // applied as is; any other reset in a shell waits for the replay.
        final ownPage = hasShellHistory && msg['shellId'] == shellId;
        _emit('chat_history_reset', {
          ...msg,
          'shellHistory': hasShellHistory && !ownPage,
        });
        if (hasShellHistory && !ownPage) _scheduleReconnect();
        break;

      case 'chat_history_annotation':
        // Task attribution is decided server-side when the turn *ends*, so it
        // arrives after the bubbles are already drawn. Forwarded as its own
        // event: the provider patches the messages in place, it must not
        // rebuild the list (that would drop a streaming tail mid-flight).
        _emit('chat_history_annotation', msg);
        break;

      case 'chat_msg_deleted':
        // Broadcast after a successful delete from any client; drop the
        // matching bubble. Idempotent — the initiator already removed it.
        _emit('chat_msg_deleted', msg);
        break;

      case 'task_separation_updated':
        _emit('task_separation_updated', msg);
        break;

      // 任务归集裁决的广播：recorded/applied detail 在有目录建议时携带
      // `directoryHint`。目录建议卡据此重读裁决清单；归属变更本身不在这里
      // 应用（服务端已经落了），客户端只刷新提示。
      case 'task_attribution_updated':
        _emit('task_attribution_updated', msg);
        break;

      case 'task_state':
        // aux classify result: what the assistant thinks this session's
        // goal/phase is. Carries {goal, phase, classifyState}. Rendered into the
        // classify bar at the top of the chat (mirrors web renderAuxClassify).
        _emit('task_state', msg);
        break;

      case 'unattended_state':
        // 无人值守监督器状态：广播在每次变化后到达，连接时服务端会重放一次。
        // payload 就是 `unattended` 本身（null = 从未启用）。
        _emit('unattended_state', msg['unattended']);
        break;

      case 'unattended_trace':
        // v2 的 UI-only 判定轨迹实时广播：`entry` 是持久化记录（role=system,
        // kind=unattended_trace），`entry.id` 是重连后历史重放的去重键。
        _emit('unattended_trace', msg);
        break;

      case 'aux_verdict_staleness':
        // The classifier behind the bar just changed health. A frozen
        // classifier produces no further `task_state`, so this frame is the only
        // way an open chat learns its verdict stopped moving — and the same
        // frame with the flag cleared takes the marker back down.
        _emit('aux_verdict_staleness', msg);
        break;

      case 'user_input_required':
        _pendingUserInputRequestId = msg['requestId']?.toString();
        _pendingUserInputTurnId = incomingTurnId ?? _controlTurnId;
        _emit('user_input_required', msg);
        break;

      case 'user_input_resolved':
        // 另一个窗口消费了 wait_user；清掉本地待决状态，让所有窗口同步关框。
        // 幂等：requestId 不匹配（本窗口已先消费）则 _emit 仍转发但 provider 侧 no-op。
        if (msg['requestId']?.toString() == _pendingUserInputRequestId) {
          _pendingUserInputRequestId = null;
          _pendingUserInputTurnId = null;
        }
        _emit('user_input_resolved', msg);
        break;

      case 'session_queue':
        _emit('session_queue', msg);
        break;

      case 'message_admission_progress':
        _emit('message_admission_progress', msg);
        break;

      case 'api_error_policy':
        _emit('api_error_policy', msg);
        break;

      case 'provider_limit_updated':
        _emit('provider_limit_updated', msg);
        break;

      case 'rate_limit_event':
        final info = msg['rate_limit_info'];
        if (info is Map) {
          // The server renders the bar once and ships it alongside the raw
          // rate_limit_info as a sibling `bar` field (web controller forwards
          // it as the 3rd arg to consumeRateLimitEvent). Carry it through so
          // the provider can display the server-rendered text verbatim instead
          // of re-formatting the info locally.
          final payload = Map<String, dynamic>.from(info);
          final bar = msg['bar'];
          if (bar is Map) payload['bar'] = Map<String, dynamic>.from(bar);
          _emit('rate_limit_event', payload);
        }
        break;

      case 'usage_balance_event':
        final info = msg['balance_info'];
        if (info is Map) {
          final payload = Map<String, dynamic>.from(info);
          final bar = msg['bar'];
          if (bar is Map) payload['bar'] = Map<String, dynamic>.from(bar);
          _emit('usage_balance_event', payload);
        }
        break;

      // Per-role token accounting (main vs sub agents, per-provider split) —
      // consumed by the usage detail sheet and the 省主 badge. Without this
      // passthrough the provider handler never fired, so savedMainTokens was
      // silently never computed on the app.
      case 'role_token_stats':
        _emit('role_token_stats', msg);
        break;

      case 'provider_token_stats':
        _emit('provider_token_stats', msg);
        break;

      // Background-task / turn-progress broadcast channel (same payloads the
      // web danmaku consumes): monitor lifecycle, phase heartbeat, and the
      // authoritative background_tasks snapshot for reconnect reconciliation.
      case 'monitor_started':
      case 'monitor_progress':
      case 'monitor_done':
      case 'progress_heartbeat':
      case 'background_tasks':
        _emit(msg['type']?.toString() ?? 'monitor_event', msg);
        break;

      default:
        break;
    }
  }

  void _handleStreamEvent(Map<String, dynamic> evt) {
    final evtType = evt['type'] as String? ?? '';
    switch (evtType) {
      case 'message_start':
        // Guard: if the user already tapped cancel, a late message_start from
        // the dying CLI must not flip isStreaming back on — otherwise the
        // stop button and thinking bubble reappear for a turn the user aborted.
        if (!_cancelRequested) {
          isStreaming = true;
        }
        _emit('message_start', evt);
        break;
      case 'content_block_start':
        _emit('content_block_start', evt);
        break;
      case 'content_block_delta':
        _emit('content_block_delta', evt);
        break;
      case 'content_block_stop':
        _emit('content_block_stop', evt);
        break;
      case 'message_delta':
        _emit('message_delta', evt);
        break;
      case 'message_stop':
        break;
    }
  }

  /// Returns the generated correlation id, or null if the socket isn't healthy.
  /// The caller must not show a message as sent on null. The id is persisted
  /// through the server FIFO and echoed by chat_msg_meta for exact reconciliation.
  ///
  /// [clientMsgId] pins the correlation id instead of generating one. The server
  /// dedupes on it, so a caller that re-sends the same logical message after a
  /// lost response (the chat page's 强制同步 button) passes the same value twice
  /// and the second one is dropped instead of starting a second turn.
  ///
  /// [voiceRaw] marks the message as dictated: the unedited ASR transcript. The
  /// server then tells the model to expect recognition errors and includes the
  /// raw text (see src/message-composer.js's normalizeVoiceInput). Omit it for
  /// typed messages — the two extra frame fields are only added when it is set.
  /// [answerPendingInput] is false for ordinary FIFO input while unattended
  /// answers the pending question; its correlation remains available afterward.
  String? send(
    String text, {
    String? clientMsgId,
    String? voiceRaw,
    bool answerPendingInput = true,
  }) {
    if (_channel == null || _state != ChatConnectionState.connected) {
      connect();
      return null;
    }
    try {
      final pinned = (clientMsgId ?? '').trim();
      final id = pinned.isNotEmpty
          ? pinned
          : 'app-${DateTime.now().microsecondsSinceEpoch}-${_messageSequence++}';
      final payload = <String, dynamic>{
        'type': 'user_message',
        if (_usesTaskShell) 'taskShell': true,
        'text': text,
        'clientMsgId': id,
      };
      final voice = (voiceRaw ?? '').trim();
      if (voice.isNotEmpty) {
        payload['inputSource'] = 'voice';
        payload['voiceRaw'] = voice;
      }
      final pendingRequestId = answerPendingInput
          ? _pendingUserInputRequestId
          : null;
      if (pendingRequestId != null && pendingRequestId.isNotEmpty) {
        payload['userInputRequestId'] = pendingRequestId;
        payload['turnId'] = _pendingUserInputTurnId ?? _controlTurnId;
      }
      if (_pendingShellInput != null) {
        final waiting = DateTime.now().difference(
          _pendingShellInputAt ?? DateTime.now(),
        );
        if (waiting < shellInputConfirmTimeout) return null;
        _setPendingShellInput(null);
        _shellAdmissionEvents.clear();
        dbg('ws', 'stale shell delivery dropped — sending again');
      }
      if (_usesTaskShell) _setPendingShellInput(payload);
      _channel!.sink.add(jsonEncode(payload));
      if (pendingRequestId != null) {
        _pendingUserInputRequestId = null;
        _pendingUserInputTurnId = null;
      }
      _cancelRequested = false; // New turn — clear any stale cancel guard
      _cancelledTurnId = null;
      return id;
    } catch (_) {
      _scheduleReconnect();
      return null;
    }
  }

  /// Cancel the in-flight CLI turn. Mirrors the web client's cancelStreaming():
  ///   • Returns `true` only when a live streaming turn is actually cancelled
  ///     (or queued for cancellation on reconnect); returns `false` as an
  ///     idempotent no-op when idle or already cancelling.
  ///   • In task-shell mode, binds strictly to `_activeTurnId` (never a dead
  ///     historical turn id) and uses a dedicated pending-cancel slot so an
  ///     in-flight queued user message never blocks cancellation.
  ///   • Flips `isStreaming = false` locally so the UI (stop → send button and
  ///     classify bar cancel pill) reacts immediately.
  bool cancel() {
    if (_usesTaskShell) {
      if (_pendingCancelMessage != null) return false;
      final turnId = _activeTurnId;
      if (!isStreaming || turnId == null || turnId.isEmpty) {
        isStreaming = false;
        return false;
      }
      final message = _cancelMessage(turnId);
      _pendingCancelMessage = message;
      if (_channel != null && _state == ChatConnectionState.connected) {
        _channel!.sink.add(jsonEncode(message));
      }
      _cancelRequested = true;
      _cancelledTurnId = turnId;
      isStreaming = false;
      return true;
    }
    final wasStreaming = isStreaming;
    if (_channel != null && _state == ChatConnectionState.connected) {
      try {
        _channel!.sink.add(jsonEncode({'type': 'cancel'}));
      } catch (_) {}
      _pendingCancel = false;
      if (wasStreaming) _cancelRequested = true; // Guard against late events from the dying CLI
    } else if (wasStreaming) {
      _pendingCancel = true;
    }
    isStreaming = false;
    return wasStreaming;
  }

  Map<String, dynamic> _cancelMessage(String turnId) => {
    'type': 'cancel',
    'taskShell': true,
    'turnId': turnId,
    'clientMsgId':
        'app-cancel-${DateTime.now().microsecondsSinceEpoch}-${_messageSequence++}',
  };

  /// Request native CLI context rotation (compact/restart native session).
  /// This triggers a handoff where the native CLI session is rotated
  /// while preserving the multicc chat transcript.
  void rotateNativeContext() {
    try {
      _channel?.sink.add(
        jsonEncode({"type": "clear_history", "preserveHistory": true}),
      );
    } catch (_) {}
  }

  bool clearHistory({int keep = 0}) {
    if (_channel == null || _state != ChatConnectionState.connected) return false;
    try {
      _channel!.sink.add(jsonEncode({'type': 'clear_history', 'keep': keep}));
      return true;
    } catch (_) {
      return false;
    }
  }

  // 服务端在会话已删时的 WS 回答：新版带 code，旧版只有这句英文提示。
  static final _missingSessionText = RegExp(r'^Chat session ".*" does not exist');
  static bool _isSessionMissingError(Map<String, dynamic> msg) =>
      msg['code'] == 'session_not_found' ||
      _missingSessionText.hasMatch(msg['error']?.toString() ?? '');

  void _markGone(String code) {
    if (_disposed || _gone) return;
    _gone = true;
    dbg('ws', 'session gone ($code) — reconnect stopped');
    _connectGeneration++;
    _wsAuth.invalidate();
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    _heartbeatTimer?.cancel();
    _heartbeatTimer = null;
    _probeTimer?.cancel();
    _probeTimer = null;
    _sub?.cancel();
    _sub = null;
    final channel = _channel;
    _channel = null;
    if (channel != null) unawaited(channel.sink.close());
    isStreaming = false;
    _state = ChatConnectionState.disconnected;
    _emit('state_change', _state);
    _emit('session_gone', code);
  }

  void _scheduleReconnect() {
    if (_disposed || _gone) return;
    _wsAuth.invalidate();
    _connectGeneration++;
    _heartbeatTimer?.cancel();
    _heartbeatTimer = null;
    _probeTimer?.cancel();
    _probeTimer = null;
    // Dedup: onError + onDone (or ready failure) can fire for the same dead
    // socket — don't stack timers or double-bump the backoff counter.
    if (_reconnectTimer?.isActive ?? false) return;
    _state = ChatConnectionState.disconnected;
    // Any user_input_resolved broadcast sent while we were dying was lost;
    // drop the stale pending id — the connect-time replay re-delivers the
    // authoritative card state (required if still open, resolved otherwise).
    _pendingUserInputRequestId = null;
    _emit('state_change', _state);

    final delay = Duration(
      milliseconds: (_reconnectAttempt < 5)
          ? (1000 * (1 << _reconnectAttempt)).clamp(0, 15000)
          : 15000,
    );
    _reconnectAttempt++;
    _emit('reconnecting', _reconnectAttempt);
    // App 特有的重连来源：心跳发现「半开」socket 时也会走到这里，而那条路上
    // onclose/onError 一次都不会触发。不记一笔的话，「聊着聊着突然重连」在
    // 面板里完全看不出来。
    dbg('ws', 'reconnect scheduled — attempt=$_reconnectAttempt');

    _reconnectTimer = Timer(delay, () {
      if (!_disposed) connect();
    });
  }

  /// 记住/清掉「已发出、等服务端投递确认」的那一条。时间戳与内容一起走，
  /// 否则 [send] 没法判断这条到底是刚发出的还是在等一个永远不来的确认帧。
  void _setPendingShellInput(Map<String, dynamic>? value) {
    _pendingShellInput = value;
    _pendingShellInputAt = value == null ? null : DateTime.now();
  }

  void _emit(String type, dynamic payload) {
    if (!_controller.isClosed) {
      _controller.add(ChatEvent(type, payload));
    }
  }

  // ── HTTP helpers (paginated history) ──────────────────────────────────────
  Map<String, String> get _headers {
    final h = <String, String>{'Content-Type': 'application/json'};
    if (settings.token.isNotEmpty) {
      h['X-Access-Token'] = settings.token;
    }
    return h;
  }

  String _url(String path) => settings.buildHttpUrl(path);

  /// Execute one explicit scheduler action. The endpoint itself requires
  /// confirm:true because retry/resume/skip/cancel may advance the FIFO.
  /// Nothing here changes local queue state optimistically; the authoritative
  /// REST response/WS snapshot remains the only state source.
  Future<Map<String, dynamic>> queueAction(
    String action, {
    String? entryId,
    String? text,
    int? toIndex,
  }) async {
    final body = <String, dynamic>{
      'action': action,
      'confirm': true,
      if (entryId != null && entryId.isNotEmpty) 'entryId': entryId,
      if (text != null && text.trim().isNotEmpty) 'text': text.trim(),
      // 仅 reorder_queued 用：落点在同一个「列表显示的那份队列」里的下标，
      // 也就是服务端渲染 position 用的那份，所以拖动算出来的下标不必换算。
      if (toIndex != null) 'toIndex': toIndex,
      'reason': 'requested from Flutter app',
    };
    final res = await _httpClient
        .post(
          Uri.parse(
            _url(
              '/api/sessions/${Uri.encodeComponent(executionSessionName)}/queue/action',
            ),
          ),
          headers: _headers,
          body: jsonEncode(body),
        )
        .timeout(const Duration(seconds: 20));
    Map<String, dynamic> data = const {};
    try {
      final decoded = jsonDecode(utf8.decode(res.bodyBytes));
      if (decoded is Map) data = Map<String, dynamic>.from(decoded);
    } catch (_) {}
    if (res.statusCode < 200 || res.statusCode >= 300 || data['ok'] != true) {
      final rawLimit = data['limit'];
      throw QueueActionException(
        res.statusCode,
        (data['code'] ?? data['error'] ?? 'queue_action_failed').toString(),
        limit: rawLimit is num ? rawLimit.toInt() : null,
      );
    }
    return data;
  }

  /// Fetch one page of older history (strictly older than [beforeId]) from
  /// GET /api/sessions/:id/history?before={id}&limit={n}. Returns the parsed
  /// messages and whether even older history exists. Mirrors the web client's
  /// scroll-back pagination.
  Future<({List<ChatMessage> messages, bool hasMore})> fetchHistoryPage({
    required String? beforeId,
    String? aroundId,
    int limit = 30,
  }) async {
    final qs = <String, String>{'limit': limit.toString()};
    if (beforeId != null && beforeId.isNotEmpty) qs['before'] = beforeId;
    if (aroundId != null) qs['around'] = aroundId;
    if (historyArchive) qs['historyScope'] = 'archive';
    final query = qs.entries
        .map(
          (e) =>
              '${Uri.encodeQueryComponent(e.key)}=${Uri.encodeQueryComponent(e.value)}',
        )
        .join('&');
    final res = await _httpClient
        .get(
          Uri.parse(
            _url(
              '${_shellView.historyPath(executionSessionName)}?$query',
            ),
          ),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 15));
    if (res.statusCode != 200) {
      throw Exception('history fetch failed: ${res.statusCode}');
    }
    final data = jsonDecode(res.body) as Map<String, dynamic>;
    final list = data['messages'];
    final parsed = (list is List)
        ? list
              .map((m) {
                try {
                  return historyRecordMessage(m as Map<String, dynamic>);
                } catch (_) {
                  return null;
                }
              })
              .whereType<ChatMessage>()
              .toList()
        : <ChatMessage>[];
    return (messages: parsed, hasMore: data['hasMore'] == true);
  }

  /// Load the exact, bounded messages behind one server-authored context
  /// manifest. The trace id is still scoped to [executionSessionName] by the
  /// server, so knowing an id cannot read another task or work directory.
  Future<Map<String, dynamic>> fetchContextTrace(String traceId, {String? sourceSessionId}) async {
    final query =
        'traceId=${Uri.encodeQueryComponent(traceId)}&include=messages';
    final res = await _httpClient
        .get(
          Uri.parse(
            _url(
              '/api/sessions/${Uri.encodeComponent(sourceSessionId ?? executionSessionName)}/context?$query',
            ),
          ),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 15));
    if (res.statusCode != 200) {
      throw Exception('context trace fetch failed: ${res.statusCode}');
    }
    final decoded = jsonDecode(utf8.decode(res.bodyBytes));
    if (decoded is! Map) throw Exception('context trace response invalid');
    return Map<String, dynamic>.from(decoded);
  }

  void dispose() {
    _disposed = true;
    _wsAuth.invalidate();
    _connectGeneration++;
    _reconnectTimer?.cancel();
    _heartbeatTimer?.cancel();
    _probeTimer?.cancel();
    _sub?.cancel();
    _channel?.sink.close();
    _controller.close();
    if (_ownsHttpClient) _httpClient.close();
  }
}
