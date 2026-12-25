(function attachMultiCCChatTurnLifecycle(global) {
  'use strict';

  // Single source of truth for a chat session's turn execution and connect/reconnect
  // recovery state. Deliberately owns no DOM nodes, sockets, timers, or host
  // callbacks: every transition mutates one explicit phase machine and returns
  // a frozen `{ state, effects }` plan that the host projects onto the UI.
  //
  // Phases:
  //   - 'idle'              : no turn is running (isStreaming = false)
  //   - 'running_waiting'   : server turn is running, no live assistant bubble
  //                           is materialized in the DOM yet (thinking visible)
  //   - 'running_streaming' : server turn is running and a live assistant bubble
  //                           is materialized in the DOM (thinking hidden)
  //   - 'cancelling'        : user requested cancel on an active turn; locally
  //                           idle while waiting for server terminal confirmation
  //                           so late dying-CLI frames cannot resurrect Stop
  //
  // Core structural invariant:
  //   History hydration (`reconcileHistory`) NEVER decides whether a turn is
  //   running — only execution lifecycle events (`reconcileInit`, `beginTurn`,
  //   `completeTurn`, `requestCancel`, `resetForRouteSwitch`) own execution
  //   state. History only reconciles whether a materialized streaming bubble
  //   exists in the DOM (`running_waiting` <-> `running_streaming`).

  const PHASES = Object.freeze({
    IDLE: 'idle',
    RUNNING_WAITING: 'running_waiting',
    RUNNING_STREAMING: 'running_streaming',
    CANCELLING: 'cancelling',
  });

  function cleanId(value) {
    if (typeof value !== 'string') return null;
    const trimmed = value.trim();
    return trimmed ? trimmed : null;
  }

  function isStreamingPhase(phase) {
    return phase === PHASES.RUNNING_WAITING || phase === PHASES.RUNNING_STREAMING;
  }

  function createTurnLifecycle(initial = {}) {
    let phase = initial.isStreaming === true ? PHASES.RUNNING_WAITING : PHASES.IDLE;
    let turnId = cleanId(initial.turnId);
    let pendingCancel = initial.pendingCancel === true;
    let cancelledTurnId = null;
    let lastEndedTurnId = null;

    function snapshot() {
      const streaming = isStreamingPhase(phase);
      return Object.freeze({
        phase,
        isStreaming: streaming,
        turnId,
        pendingCancel,
        cancelledTurnId,
        lastEndedTurnId,
        hasBubble: phase === PHASES.RUNNING_STREAMING,
        thinkingVisible: phase === PHASES.RUNNING_WAITING,
        titleAnimating: streaming,
      });
    }

    function plan(effects = {}) {
      return Object.freeze({
        state: snapshot(),
        effects: Object.freeze({
          sendCancel: effects.sendCancel === true,
          bubble: effects.bubble || 'keep',
          thinking: effects.thinking || 'keep',
          thinkingLabel: effects.thinkingLabel || null,
          title: effects.title || 'keep',
          completedWhileDisconnected: effects.completedWhileDisconnected === true,
          finishTurnProgress: effects.finishTurnProgress || null,
          updateUI: effects.updateUI === true,
          wasStreaming: effects.wasStreaming === true,
          wasPendingCancel: effects.wasPendingCancel === true,
          wasCancelling: effects.wasCancelling === true,
        }),
      });
    }

    // Reconcile against the server's authoritative `system/init` frame on every
    // connect or reconnect.
    function reconcileInit(input = {}) {
      const serverStreaming = input.isStreaming === true;
      const incomingTurnId = cleanId(input.turnId);
      const wasStreaming = isStreamingPhase(phase);
      const wasPendingCancel = pendingCancel;

      if (serverStreaming && pendingCancel) {
        pendingCancel = false;
        phase = PHASES.CANCELLING;
        cancelledTurnId = incomingTurnId || turnId || cancelledTurnId;
        turnId = incomingTurnId || turnId;
        return plan({
          sendCancel: true,
          thinking: 'hide',
          title: 'stop',
          updateUI: true,
          wasStreaming,
          wasPendingCancel,
          wasCancelling: true,
        });
      }

      if (serverStreaming) {
        const sameCancelledTurn = phase === PHASES.CANCELLING
          && (!incomingTurnId || !cancelledTurnId || incomingTurnId === cancelledTurnId);
        if (sameCancelledTurn) {
          turnId = incomingTurnId || turnId;
          return plan({
            thinking: 'hide',
            title: 'stop',
            updateUI: false,
            wasStreaming,
            wasCancelling: true,
          });
        }
        const turnChanged = !!(incomingTurnId && turnId && incomingTurnId !== turnId);
        cancelledTurnId = null;
        turnId = incomingTurnId || turnId;
        if (!wasStreaming || turnChanged || phase !== PHASES.RUNNING_STREAMING) {
          phase = PHASES.RUNNING_WAITING;
          return plan({
            bubble: turnChanged ? 'clear' : 'keep',
            thinking: 'show',
            thinkingLabel: 'processing',
            title: 'start',
            updateUI: true,
            wasStreaming,
          });
        }
        return plan({
          title: 'start',
          updateUI: true,
          wasStreaming,
        });
      }

      // Server says no turn is active right now.
      phase = PHASES.IDLE;
      turnId = null;
      pendingCancel = false;
      cancelledTurnId = null;
      if (wasStreaming) {
        return plan({
          bubble: 'finish',
          thinking: 'hide',
          title: 'stop',
          completedWhileDisconnected: true,
          finishTurnProgress: 'done',
          updateUI: true,
          wasStreaming: true,
          wasPendingCancel,
        });
      }
      return plan({
        wasStreaming: false,
        wasPendingCancel,
      });
    }

    // Reconcile transcript history hydration (`chat_history`, `chat_history_reset`,
    // `refreshShellHistoryOnce`, or read-only/share snapshots).
    // Never clears an active execution state merely because no assistant bubble
    // has materialized yet.
    function reconcileHistory(input = {}) {
      const hasStreamingTail = input.hasStreamingTail === true;
      const incomingTurnId = cleanId(input.turnId);
      const wasStreaming = isStreamingPhase(phase);

      if (hasStreamingTail) {
        const isCancelledTail = phase === PHASES.CANCELLING
          && (!incomingTurnId || !cancelledTurnId || incomingTurnId === cancelledTurnId);
        if (isCancelledTail) {
          return plan({
            bubble: 'clear',
            thinking: 'hide',
            title: 'stop',
            updateUI: true,
            wasStreaming,
            wasCancelling: true,
          });
        }
        phase = PHASES.RUNNING_STREAMING;
        turnId = incomingTurnId || turnId;
        cancelledTurnId = null;
        return plan({
          bubble: 'adopt_tail',
          thinking: 'hide',
          title: 'start',
          updateUI: true,
          wasStreaming,
        });
      }

      if (wasStreaming) {
        // Execution is active (established by system/init or stream_start),
        // but this history page has no materialized streaming assistant bubble
        // yet (new task entered before first output, turn 2 just started, or
        // mid-turn shell history refresh). Stay running in waiting phase.
        phase = PHASES.RUNNING_WAITING;
        return plan({
          bubble: 'clear',
          thinking: 'show',
          title: 'start',
          updateUI: true,
          wasStreaming: true,
        });
      }

      return plan({
        bubble: 'clear',
        thinking: 'hide',
        title: 'stop',
        updateUI: true,
        wasStreaming: false,
        wasCancelling: phase === PHASES.CANCELLING,
      });
    }

    // Explicit turn start (`stream_start` from server, or local `user_send`).
    function beginTurn(input = {}) {
      const source = input.source || 'stream_start';
      const incomingTurnId = cleanId(input.turnId);
      const wasStreaming = isStreamingPhase(phase);

      if (source === 'stream_start'
          && phase === PHASES.CANCELLING
          && incomingTurnId && cancelledTurnId && incomingTurnId === cancelledTurnId) {
        return plan({ wasStreaming, wasCancelling: true });
      }

      phase = PHASES.RUNNING_WAITING;
      turnId = incomingTurnId || (source === 'user_send' ? null : turnId);
      pendingCancel = false;
      cancelledTurnId = null;
      return plan({
        thinking: 'show',
        thinkingLabel: source === 'stream_start' ? 'processing' : null,
        title: 'start',
        updateUI: true,
        wasStreaming,
      });
    }

    // Live output frame arrived for an in-progress turn (`message_start`,
    // `live_stream` for content_block_start/delta, turn_progress, reasoning,
    // part_delta; or `assistant_snapshot`).
    function onLiveOutput(input = {}) {
      const source = input.source || 'live_stream';
      const incomingTurnId = cleanId(input.turnId);
      const wasStreaming = isStreamingPhase(phase);

      if (phase === PHASES.CANCELLING) {
        // A genuinely new turnId supersedes a prior cancel; dying-CLI frames
        // for the cancelled turn (or unkeyed frames while cancelling) must not
        // resurrect the Stop button.
        if (!incomingTurnId || !cancelledTurnId || incomingTurnId === cancelledTurnId) {
          return plan({ wasStreaming: false, wasCancelling: true });
        }
        cancelledTurnId = null;
      }

      if (wasStreaming) {
        const wasWaiting = phase === PHASES.RUNNING_WAITING;
        phase = PHASES.RUNNING_STREAMING;
        turnId = incomingTurnId || turnId;
        return plan({
          thinking: 'hide',
          title: source === 'message_start' ? 'start' : 'keep',
          updateUI: source === 'message_start' || wasWaiting,
          wasStreaming: true,
        });
      }

      // Currently idle:
      if (source === 'message_start') {
        phase = PHASES.RUNNING_STREAMING;
        turnId = incomingTurnId || turnId;
        return plan({
          thinking: 'hide',
          title: 'start',
          updateUI: true,
          wasStreaming: false,
        });
      }

      // Defense-in-depth recovery for non-Claude CLIs: if a live stream frame
      // (turn_progress, content_block_start/delta, reasoning, part_delta) arrives
      // carrying a fresh active turnId that has not ended or been cancelled,
      // recover into running_streaming instead of staying stuck idle.
      if (source === 'live_stream' && incomingTurnId && incomingTurnId !== lastEndedTurnId) {
        phase = PHASES.RUNNING_STREAMING;
        turnId = incomingTurnId;
        return plan({
          thinking: 'hide',
          title: 'start',
          updateUI: true,
          wasStreaming: false,
        });
      }

      return plan({
        thinking: source === 'assistant_snapshot' ? 'hide' : 'keep',
        wasStreaming: false,
      });
    }

    // Terminal turn completion (`result`, `stream_end`, `error`, `force_finish`).
    function completeTurn(input = {}) {
      const source = input.source || 'result';
      const incomingTurnId = cleanId(input.turnId);
      const wasStreaming = isStreamingPhase(phase);
      const wasCancelling = phase === PHASES.CANCELLING;
      const wasPendingCancel = pendingCancel;
      const endedId = incomingTurnId || turnId;
      if (endedId) lastEndedTurnId = endedId;

      phase = PHASES.IDLE;
      turnId = null;
      cancelledTurnId = null;
      if (source === 'stream_end' || source === 'result' || source === 'error') {
        pendingCancel = false;
      }

      const shouldFinish = source === 'result'
        || source === 'error'
        || source === 'force_finish'
        || wasStreaming;

      return plan({
        bubble: shouldFinish ? 'finish' : 'keep',
        thinking: shouldFinish ? 'hide' : 'keep',
        title: shouldFinish ? 'stop' : 'keep',
        finishTurnProgress: source === 'error' ? 'fail'
          : (source === 'result' || source === 'stream_end') ? 'done' : null,
        updateUI: shouldFinish || wasCancelling,
        wasStreaming,
        wasPendingCancel,
        wasCancelling,
      });
    }

    // User clicked Cancel / Stop or typed `cancel`.
    function requestCancel(input = {}) {
      const connected = input.connected === true;
      const wasStreaming = isStreamingPhase(phase);
      pendingCancel = !connected;
      if (wasStreaming) {
        cancelledTurnId = turnId || cancelledTurnId;
        phase = PHASES.CANCELLING;
      }
      return plan({
        sendCancel: connected,
        bubble: wasStreaming ? 'finish' : 'keep',
        thinking: wasStreaming ? 'hide' : 'keep',
        title: wasStreaming ? 'stop' : 'keep',
        updateUI: wasStreaming,
        wasStreaming,
        wasCancelling: phase === PHASES.CANCELLING,
      });
    }

    // Switching the execution transport to a different session id: tear down
    // the old session's turn state cleanly so the next socket's init starts
    // from an unambiguous idle baseline.
    function resetForRouteSwitch() {
      const wasStreaming = isStreamingPhase(phase);
      phase = PHASES.IDLE;
      turnId = null;
      pendingCancel = false;
      cancelledTurnId = null;
      lastEndedTurnId = null;
      return plan({
        bubble: 'finish',
        thinking: 'hide',
        title: 'stop',
        updateUI: true,
        wasStreaming,
      });
    }

    // WebSocket opened (initial or reconnect) before server's system/init lands.
    function onSocketOpen() {
      const streaming = isStreamingPhase(phase);
      return plan({
        thinking: streaming ? 'show' : 'keep',
        updateUI: true,
        wasStreaming: streaming,
      });
    }

    function setPendingCancel(value) {
      pendingCancel = value === true;
      return snapshot();
    }

    // Compatibility bridge for standalone tests or external debug callers that
    // directly toggle `state.isStreaming` / `state.pendingCancel`.
    function syncExternal(patch = {}) {
      if (typeof patch.pendingCancel === 'boolean') {
        pendingCancel = patch.pendingCancel;
      }
      if (typeof patch.isStreaming === 'boolean') {
        const currentlyStreaming = isStreamingPhase(phase);
        if (patch.isStreaming && !currentlyStreaming) {
          phase = PHASES.RUNNING_WAITING;
          cancelledTurnId = null;
        } else if (!patch.isStreaming && currentlyStreaming) {
          phase = PHASES.IDLE;
        }
      }
      return snapshot();
    }

    return Object.freeze({
      snapshot,
      phase: () => phase,
      isStreaming: () => isStreamingPhase(phase),
      turnId: () => turnId,
      pendingCancel: () => pendingCancel,
      reconcileInit,
      reconcileHistory,
      beginTurn,
      onLiveOutput,
      completeTurn,
      requestCancel,
      resetForRouteSwitch,
      onSocketOpen,
      setPendingCancel,
      syncExternal,
    });
  }

  const api = Object.freeze({
    PHASES,
    createTurnLifecycle,
  });
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  global.MultiCCChatTurnLifecycle = api;
})(typeof window !== 'undefined' ? window : globalThis);
