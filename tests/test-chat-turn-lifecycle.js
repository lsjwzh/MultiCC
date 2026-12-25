'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const ROOT = path.resolve(__dirname, '..');
const { PHASES, createTurnLifecycle } = require('../public/chat-turn-lifecycle');

test('新任务刚启动即进入：system/init(is_streaming=true) 后接无 streamingTail 的 chat_history 必须保持运行态', () => {
  const lc = createTurnLifecycle();
  assert.equal(lc.phase(), PHASES.IDLE);
  assert.equal(lc.isStreaming(), false);

  const init = lc.reconcileInit({ isStreaming: true, turnId: 'turn-new-1' });
  assert.equal(init.state.phase, PHASES.RUNNING_WAITING);
  assert.equal(init.state.isStreaming, true);
  assert.equal(init.state.turnId, 'turn-new-1');
  assert.equal(init.effects.thinking, 'show');
  assert.equal(init.effects.thinkingLabel, 'processing');
  assert.equal(init.effects.title, 'start');
  assert.equal(init.effects.updateUI, true);

  // 首条用户消息已落库，但模型尚未吐出正文/工具/进度 -> chat_history 无 streamingTail。
  const history = lc.reconcileHistory({ hasStreamingTail: false });
  assert.equal(history.state.phase, PHASES.RUNNING_WAITING);
  assert.equal(history.state.isStreaming, true);
  assert.equal(history.state.turnId, 'turn-new-1');
  assert.equal(history.effects.bubble, 'clear');
  assert.equal(history.effects.thinking, 'show');
  assert.equal(history.effects.title, 'start');
  assert.equal(history.effects.updateUI, true);

  // 首个实时输出帧到达（如 agy 的 turn_progress / content_block_delta）-> 转入 running_streaming。
  const live = lc.onLiveOutput({ source: 'live_stream', turnId: 'turn-new-1' });
  assert.equal(live.state.phase, PHASES.RUNNING_STREAMING);
  assert.equal(live.state.isStreaming, true);
  assert.equal(live.effects.thinking, 'hide');

  // 轮次结束 -> 回到 idle。
  const done = lc.completeTurn({ source: 'result', turnId: 'turn-new-1' });
  assert.equal(done.state.phase, PHASES.IDLE);
  assert.equal(done.state.isStreaming, false);
  assert.equal(done.effects.wasStreaming, true);
  assert.equal(done.effects.bubble, 'finish');
  assert.equal(done.effects.title, 'stop');
  assert.equal(done.effects.updateUI, true);
});

test('新任务进入时已有部分输出：chat_history 带 streamingTail 直接领养气泡进入 running_streaming', () => {
  const lc = createTurnLifecycle();
  lc.reconcileInit({ isStreaming: true, turnId: 'turn-2' });

  const history = lc.reconcileHistory({ hasStreamingTail: true, turnId: 'turn-2' });
  assert.equal(history.state.phase, PHASES.RUNNING_STREAMING);
  assert.equal(history.state.isStreaming, true);
  assert.equal(history.effects.bubble, 'adopt_tail');
  assert.equal(history.effects.thinking, 'hide');
  assert.equal(history.effects.title, 'start');
  assert.equal(history.effects.updateUI, true);
});

test('用户点击中止后进入 cancelling，垂死 CLI 的迟到 message_start / live_stream / stream_start 不得复活中止按钮', () => {
  const lc = createTurnLifecycle();
  lc.beginTurn({ source: 'stream_start', turnId: 'turn-cancel-1' });
  lc.onLiveOutput({ source: 'message_start', turnId: 'turn-cancel-1' });
  assert.equal(lc.phase(), PHASES.RUNNING_STREAMING);

  const cancelled = lc.requestCancel({ connected: true });
  assert.equal(cancelled.state.phase, PHASES.CANCELLING);
  assert.equal(cancelled.state.isStreaming, false);
  assert.equal(cancelled.state.cancelledTurnId, 'turn-cancel-1');
  assert.equal(cancelled.effects.sendCancel, true);
  assert.equal(cancelled.effects.bubble, 'finish');
  assert.equal(cancelled.effects.title, 'stop');

  // 垂死进程吐出的迟到帧不得把 isStreaming 翻回 true。
  const lateMsgStart = lc.onLiveOutput({ source: 'message_start', turnId: 'turn-cancel-1' });
  assert.equal(lateMsgStart.state.isStreaming, false);
  assert.equal(lateMsgStart.effects.wasCancelling, true);

  const lateDelta = lc.onLiveOutput({ source: 'live_stream', turnId: 'turn-cancel-1' });
  assert.equal(lateDelta.state.isStreaming, false);
  assert.equal(lateDelta.effects.wasCancelling, true);

  const dupStart = lc.beginTurn({ source: 'stream_start', turnId: 'turn-cancel-1' });
  assert.equal(dupStart.state.isStreaming, false);
  assert.equal(dupStart.effects.wasCancelling, true);

  // stream_end 确认取消完成 -> 回到 idle，并上报 wasCancelling 以便跳过配额刷新。
  const ended = lc.completeTurn({ source: 'stream_end', turnId: 'turn-cancel-1' });
  assert.equal(ended.state.phase, PHASES.IDLE);
  assert.equal(ended.effects.wasCancelling, true);
  assert.equal(ended.effects.wasStreaming, false);
});

test('断线期间点击中止 -> 重连 system/init 自动补发 cancel 且 chat_history 不得复活流式态', () => {
  const lc = createTurnLifecycle();
  lc.beginTurn({ source: 'stream_start', turnId: 'turn-offline-1' });

  const offlineCancel = lc.requestCancel({ connected: false });
  assert.equal(offlineCancel.state.phase, PHASES.CANCELLING);
  assert.equal(offlineCancel.state.pendingCancel, true);
  assert.equal(offlineCancel.effects.sendCancel, false);

  const init = lc.reconcileInit({ isStreaming: true, turnId: 'turn-offline-1' });
  assert.equal(init.state.phase, PHASES.CANCELLING);
  assert.equal(init.state.pendingCancel, false);
  assert.equal(init.state.isStreaming, false);
  assert.equal(init.effects.sendCancel, true);

  // 重连紧跟的 chat_history 即使还挂着被取消轮次的 streamingTail，也不复活 isStreaming。
  const history = lc.reconcileHistory({ hasStreamingTail: true, turnId: 'turn-offline-1' });
  assert.equal(history.state.phase, PHASES.CANCELLING);
  assert.equal(history.state.isStreaming, false);
  assert.equal(history.effects.wasCancelling, true);
});

test('断线期间服务端已完成 -> 重连 system/init(is_streaming=false) 通知离线完成并回到 idle', () => {
  const lc = createTurnLifecycle();
  lc.beginTurn({ source: 'stream_start', turnId: 'turn-done-offline' });
  lc.onLiveOutput({ source: 'live_stream', turnId: 'turn-done-offline' });

  const open = lc.onSocketOpen();
  assert.equal(open.effects.thinking, 'show');
  assert.equal(open.effects.updateUI, true);

  const init = lc.reconcileInit({ isStreaming: false });
  assert.equal(init.state.phase, PHASES.IDLE);
  assert.equal(init.state.isStreaming, false);
  assert.equal(init.effects.completedWhileDisconnected, true);
  assert.equal(init.effects.bubble, 'finish');
  assert.equal(init.effects.title, 'stop');
  assert.equal(init.effects.finishTurnProgress, 'done');

  const history = lc.reconcileHistory({ hasStreamingTail: false });
  assert.equal(history.state.phase, PHASES.IDLE);
  assert.equal(history.state.isStreaming, false);
});

test('断线期间轮次切换（turn-1 结束且 turn-2 刚起）-> system/init 清旧气泡并进入新轮等待态', () => {
  const lc = createTurnLifecycle();
  lc.beginTurn({ source: 'stream_start', turnId: 'turn-1' });
  lc.onLiveOutput({ source: 'live_stream', turnId: 'turn-1' });

  const init = lc.reconcileInit({ isStreaming: true, turnId: 'turn-2' });
  assert.equal(init.state.phase, PHASES.RUNNING_WAITING);
  assert.equal(init.state.turnId, 'turn-2');
  assert.equal(init.effects.bubble, 'clear');
  assert.equal(init.effects.thinking, 'show');
  assert.equal(init.effects.title, 'start');

  const history = lc.reconcileHistory({ hasStreamingTail: false });
  assert.equal(history.state.phase, PHASES.RUNNING_WAITING);
  assert.equal(history.state.isStreaming, true);
});

test('中途执行切换 resetForRouteSwitch 彻底归零，避免下一条会话误报离线完成', () => {
  const lc = createTurnLifecycle();
  lc.beginTurn({ source: 'stream_start', turnId: 'turn-old' });
  lc.onLiveOutput({ source: 'live_stream', turnId: 'turn-old' });

  const reset = lc.resetForRouteSwitch();
  assert.equal(reset.state.phase, PHASES.IDLE);
  assert.equal(reset.state.isStreaming, false);
  assert.equal(reset.state.turnId, null);
  assert.equal(reset.effects.bubble, 'finish');
  assert.equal(reset.effects.title, 'stop');

  const nextInit = lc.reconcileInit({ isStreaming: false });
  assert.equal(nextInit.effects.completedWhileDisconnected, false);
});

test('非 Claude 车道兜底自愈：idle 下收到带新 turnId 的实时帧可恢复 running_streaming，但已结束 turnId 和快照帧不会误触发', () => {
  const lc = createTurnLifecycle();

  // 兜底自愈：带新 turnId 的 live_stream（如 turn_progress / content_block_delta）
  const recovered = lc.onLiveOutput({ source: 'live_stream', turnId: 'turn-agy-live' });
  assert.equal(recovered.state.phase, PHASES.RUNNING_STREAMING);
  assert.equal(recovered.state.isStreaming, true);
  assert.equal(recovered.effects.title, 'start');
  assert.equal(recovered.effects.updateUI, true);

  lc.completeTurn({ source: 'result', turnId: 'turn-agy-live' });
  assert.equal(lc.isStreaming(), false);

  // 已结束 turnId 的迟到帧不得复活
  const lateSameTurn = lc.onLiveOutput({ source: 'live_stream', turnId: 'turn-agy-live' });
  assert.equal(lateSameTurn.state.isStreaming, false);

  // assistant 快照在 idle 下不得复活
  const lateSnapshot = lc.onLiveOutput({ source: 'assistant_snapshot', turnId: 'turn-other' });
  assert.equal(lateSnapshot.state.isStreaming, false);
});

test('chat.html 加载顺序与 chat.js 单一真源约束：chat.js 不再散落手写 isStreaming 赋值', () => {
  const html = fs.readFileSync(path.join(ROOT, 'public/chat.html'), 'utf8');
  const chat = fs.readFileSync(path.join(ROOT, 'public/chat.js'), 'utf8');
  const lifecycle = fs.readFileSync(path.join(ROOT, 'public/chat-turn-lifecycle.js'), 'utf8');

  const lifecycleAt = html.indexOf('<script src="chat-turn-lifecycle.js"></script>');
  const eventAt = html.indexOf('<script src="chat-event-controller.js"></script>');
  const chatAt = html.indexOf('<script src="chat.js"></script>');
  assert.ok(lifecycleAt > 0 && lifecycleAt < eventAt && eventAt < chatAt,
    'chat-turn-lifecycle.js must load before chat-event-controller.js and chat.js');

  assert.match(chat, /MultiCCChatTurnLifecycle\.createTurnLifecycle/);
  assert.match(chat, /turnLifecycle\.reconcileHistory/);
  assert.match(chat, /turnLifecycle\.resetForRouteSwitch/);
  // 除了声明 `let isStreaming = false;` 和 `syncTurnMirror()` 的单一投影赋值，
  // chat.js 内不允许再直接对 `isStreaming = ...` 赋值。
  const writes = chat.split(/\r?\n/).filter(line => /(?:^|[^\w(])isStreaming\s*=(?!=)/.test(line));
  assert.equal(writes.length, 2, `expected only declaration + syncTurnMirror projection in chat.js, got ${writes.length}: ${writes.join(' | ')}`);

  // 纯状态机约束：零 DOM、零网络、零凭证。
  assert.doesNotMatch(lifecycle, /\.innerHTML\s*=/);
  assert.doesNotMatch(lifecycle, /\bfetch\s*\(/);
  assert.doesNotMatch(lifecycle, /new\s+WebSocket\s*\(/);
  assert.doesNotMatch(lifecycle, /\bdocument\b/);
});
