'use strict';

// Mobile-safe scroll ownership for the classic Web chat. DOM producers call
// maybeFollow() after content changes; this controller alone decides whether
// to follow the tail or preserve a user's history position.
(function attachChatScrollController(root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.MultiCCChatScrollController = api;
})(typeof window !== 'undefined' ? window : globalThis, function createApi() {
  function createScrollController(options = {}) {
    const win = options.window || globalThis;
    const doc = options.document || win.document;
    const messagesEl = options.messagesEl;
    if (!doc || !messagesEl) throw new TypeError('document and messagesEl are required');

    const translate = options.translate || (key => key);
    const threshold = Number.isFinite(options.threshold) ? options.threshold : 48;
    const now = options.now || Date.now;
    const setTimer = options.setTimeout || win.setTimeout.bind(win);
    const clearTimer = options.clearTimeout || win.clearTimeout.bind(win);
    const requestFrame = options.requestAnimationFrame
      || (typeof win.requestAnimationFrame === 'function'
        ? win.requestAnimationFrame.bind(win)
        : callback => setTimer(callback, 0));
    const cancelFrame = options.cancelAnimationFrame
      || (typeof win.cancelAnimationFrame === 'function'
        ? win.cancelAnimationFrame.bind(win)
        : clearTimer);

    let userPinnedAway = false;
    let unreadCount = 0;
    let unreadArmed = true;
    let active = options.active !== false;
    let parkedPosition = null;
    let intent = null;
    let lastOwnedTop = messagesEl.scrollTop;
    let draggingScrollbar = false;
    let touchY = null;
    let pill = null;
    let pillText = null;
    let followFrame = null;
    let retryTimers = [];

    function distanceFromBottom() {
      return Math.max(0, messagesEl.scrollHeight - messagesEl.scrollTop - messagesEl.clientHeight);
    }

    function isAtBottom() {
      return distanceFromBottom() <= threshold;
    }

    function isVisible() {
      return active && messagesEl.clientHeight > 0 && !win.frameElement?.hidden;
    }

    function writeBottom() {
      if (!isVisible()) return;
      const bottom = Math.max(0, messagesEl.scrollHeight - messagesEl.clientHeight);
      if (messagesEl.scrollTop !== bottom) messagesEl.scrollTop = bottom;
      lastOwnedTop = messagesEl.scrollTop;
      if (intent) intent.top = lastOwnedTop;
    }

    function scheduleFrameFollow() {
      if (followFrame !== null) return;
      followFrame = requestFrame(() => {
        followFrame = null;
        handleScroll();
        if (!userPinnedAway) writeBottom();
      });
    }

    // Write synchronously first. Mobile WebViews can delay animation frames
    // during navigation/visibility transitions, so rAF is only a layout retry.
    function scrollToBottom() {
      if (!isVisible()) return;
      handleScroll();
      if (userPinnedAway) return;
      writeBottom();
      scheduleFrameFollow();
    }

    function positionPill() {
      if (!pill || typeof messagesEl.getBoundingClientRect !== 'function') return;
      const rect = messagesEl.getBoundingClientRect();
      if (!rect || !Number.isFinite(rect.left) || !Number.isFinite(rect.bottom)) return;
      const height = pill.offsetHeight || 34;
      pill.style.left = `${Math.round(rect.left + rect.width / 2)}px`;
      pill.style.top = `${Math.round(Math.max(rect.top + 8, rect.bottom - height - 12))}px`;
    }

    function updatePillText() {
      if (!pillText) return;
      pillText.textContent = unreadCount > 0
        ? translate('newMessagesCount', { n: String(unreadCount) })
        : translate('backToBottom');
    }

    function ensurePill() {
      if (pill) return pill;
      pill = doc.createElement('button');
      pill.type = 'button';
      pill.id = 'new-msg-pill';
      pill.className = 'new-msg-pill';
      pill.setAttribute?.('aria-live', 'polite');
      const icon = doc.createElement('span');
      icon.className = 'new-msg-pill-icon';
      icon.textContent = '↓';
      pillText = doc.createElement('span');
      pillText.className = 'new-msg-pill-text';
      pill.appendChild(icon);
      pill.appendChild(pillText);
      pill.addEventListener?.('click', forceToBottom);
      if (!pill.addEventListener) pill.onclick = forceToBottom;
      (doc.body || messagesEl).appendChild(pill);
      return pill;
    }

    function showPill() {
      ensurePill();
      updatePillText();
      pill.classList.add('show');
      positionPill();
    }

    function hidePill() {
      pill?.classList.remove('show');
    }

    function clearRetries() {
      for (const timer of retryTimers) clearTimer(timer);
      retryTimers = [];
    }

    function forceToBottom() {
      if (!isVisible()) return;
      intent = null;
      userPinnedAway = false;
      unreadCount = 0;
      unreadArmed = true;
      hidePill();
      clearRetries();
      scrollToBottom();
      // Re-run after layout, font and mobile viewport settling. Every retry
      // checks pinned state so an intentional touch/wheel immediately wins.
      retryTimers = [0, 80, 320].map(delay => setTimer(scrollToBottom, delay));
    }

    function bumpUnread() {
      if (!userPinnedAway || !unreadArmed) return;
      unreadArmed = false;
      unreadCount += 1;
      showPill();
    }

    // This is called after a DOM mutation. _userPinnedAway is the source of
    // truth; checking geometry here would mistake newly-added height for a
    // user scroll, which is the mobile bug this module prevents.
    function maybeFollow() {
      if (!userPinnedAway) scrollToBottom();
      else bumpUnread();
    }

    function handleLayoutChange() {
      if (!isVisible()) return;
      if (parkedPosition) restorePosition();
      if (!userPinnedAway) scrollToBottom();
      else showPill();
    }

    function rearmUnread() {
      unreadArmed = true;
    }

    function markUserIntent(direction = 0) {
      if (!isVisible()) return;
      handleScroll();
      // A passive wheel/touch event can arrive after the compositor already
      // moved the viewport. Compare with the last owned position first.
      intent = { top: lastOwnedTop, direction, until: now() + 1000 };
      handleScroll();
    }

    function handleScroll({ userInitiated = false } = {}) {
      if (!isVisible()) return;
      if (!userInitiated) {
        if (!intent || (!draggingScrollbar && now() > intent.until)) return;
        const movement = Math.sign(messagesEl.scrollTop - intent.top);
        if (!movement || (intent.direction && movement !== intent.direction)) return;
        intent.top = messagesEl.scrollTop;
      }
      lastOwnedTop = messagesEl.scrollTop;
      if (isAtBottom()) {
        userPinnedAway = false;
        unreadCount = 0;
        unreadArmed = true;
        hidePill();
        return;
      }
      userPinnedAway = true;
      showPill();
    }

    function preserveMessagePosition() {
      // A message permalink or an explicit index selection owns the scroll
      // just like a gesture, including while scrollIntoView is animating.
      userPinnedAway = true;
      intent = null;
      if (isVisible()) showPill();
    }

    function savePosition() {
      const top = messagesEl.scrollTop;
      const viewport = messagesEl.getBoundingClientRect();
      for (const node of messagesEl.children) {
        const box = node.getBoundingClientRect();
        if (box.bottom > viewport.top && box.top < viewport.bottom) {
          return { top, node, id: node.dataset?.msgId, offset: box.top - viewport.top };
        }
      }
      return { top };
    }

    function restorePosition() {
      const saved = parkedPosition;
      parkedPosition = null;
      messagesEl.scrollTop = saved.top;
      let node = saved.node;
      if (node?.parentNode !== messagesEl && saved.id) {
        node = Array.from(messagesEl.children).find(child => child.dataset?.msgId === saved.id);
      }
      if (node?.parentNode === messagesEl) {
        const offset = node.getBoundingClientRect().top - messagesEl.getBoundingClientRect().top;
        messagesEl.scrollTop += offset - saved.offset;
      }
      lastOwnedTop = messagesEl.scrollTop;
    }

    function setActive(next) {
      if (active === next) return;
      if (!next) {
        handleScroll();
        if (isVisible() && userPinnedAway) parkedPosition = savePosition();
        intent = null;
        draggingScrollbar = false;
        touchY = null;
        clearRetries();
      }
      active = next;
      if (active) handleLayoutChange();
    }

    const onScroll = () => handleScroll();
    const onScrollEnd = () => { if (!draggingScrollbar) intent = null; };
    const onWheel = event => { if (event.deltaY) markUserIntent(Math.sign(event.deltaY)); };
    const onTouchStart = event => { touchY = event.touches[0]?.clientY; };
    const onTouchMove = event => {
      const next = event.touches[0]?.clientY;
      if (Number.isFinite(touchY) && Number.isFinite(next) && next !== touchY) markUserIntent(Math.sign(touchY - next));
      touchY = next;
    };
    const onPointerDown = event => {
      if (event.target !== messagesEl || event.button !== 0) return;
      const box = messagesEl.getBoundingClientRect();
      const gutter = Math.max(8, messagesEl.offsetWidth - messagesEl.clientWidth);
      if (event.clientX < box.right - gutter && event.clientX > box.left + gutter) return;
      draggingScrollbar = true;
      markUserIntent();
    };
    const onPointerUp = () => { if (draggingScrollbar) { handleScroll(); draggingScrollbar = false; } };
    const onKey = event => {
      if (event.defaultPrevented || event.altKey || event.metaKey || event.ctrlKey ||
          event.target?.closest?.('input, textarea, select, button, [contenteditable="true"]')) return;
      if (event.target && event.target !== doc.body && event.target !== doc.documentElement &&
          !messagesEl.contains?.(event.target)) return;
      const key = event.key;
      if (['ArrowUp', 'PageUp', 'Home'].includes(key) || (key === ' ' && event.shiftKey)) markUserIntent(-1);
      else if (['ArrowDown', 'PageDown', 'End', ' '].includes(key)) markUserIntent(1);
    };
    const onViewportChange = handleLayoutChange;
    messagesEl.addEventListener?.('scroll', onScroll, { passive: true });
    messagesEl.addEventListener?.('scrollend', onScrollEnd);
    messagesEl.addEventListener?.('wheel', onWheel, { passive: true });
    messagesEl.addEventListener?.('touchstart', onTouchStart, { passive: true });
    messagesEl.addEventListener?.('touchmove', onTouchMove, { passive: true });
    messagesEl.addEventListener?.('pointerdown', onPointerDown, { passive: true });
    win.addEventListener?.('pointerup', onPointerUp);
    win.addEventListener?.('pointercancel', onPointerUp);
    win.addEventListener?.('keydown', onKey);
    win.addEventListener?.('resize', onViewportChange, { passive: true });
    win.visualViewport?.addEventListener?.('resize', onViewportChange, { passive: true });

    // Flex siblings resize the viewport. Message children resize independently
    // as images, streaming markdown, annotations and usage details arrive.
    const sizes = win.ResizeObserver && new win.ResizeObserver(handleLayoutChange);
    sizes?.observe(messagesEl);
    for (const child of messagesEl.children) sizes?.observe(child);
    const children = win.MutationObserver && new win.MutationObserver(records => {
      for (const record of records) {
        for (const node of record.removedNodes) if (node.nodeType === 1) sizes?.unobserve(node);
        for (const node of record.addedNodes) if (node.nodeType === 1) sizes?.observe(node);
      }
      handleLayoutChange();
    });
    children?.observe(messagesEl, { childList: true });

    function snapshot() {
      return Object.freeze({
        atBottom: isAtBottom(),
        distanceFromBottom: distanceFromBottom(),
        userPinnedAway,
        unreadCount,
        pillVisible: !!pill?.classList.contains('show'),
      });
    }

    function destroy() {
      clearRetries();
      if (followFrame !== null) cancelFrame(followFrame);
      messagesEl.removeEventListener?.('scroll', onScroll);
      messagesEl.removeEventListener?.('scrollend', onScrollEnd);
      sizes?.disconnect();
      children?.disconnect();
      messagesEl.removeEventListener?.('wheel', onWheel);
      messagesEl.removeEventListener?.('touchstart', onTouchStart);
      messagesEl.removeEventListener?.('touchmove', onTouchMove);
      messagesEl.removeEventListener?.('pointerdown', onPointerDown);
      win.removeEventListener?.('pointerup', onPointerUp);
      win.removeEventListener?.('pointercancel', onPointerUp);
      win.removeEventListener?.('keydown', onKey);
      win.removeEventListener?.('resize', onViewportChange);
      win.visualViewport?.removeEventListener?.('resize', onViewportChange);
      pill?.remove?.();
    }

    return Object.freeze({
      bumpUnread,
      destroy,
      forceToBottom,
      handleLayoutChange,
      handleScroll,
      isAtBottom,
      isVisible,
      isPinnedAway: () => userPinnedAway,
      markUserIntent,
      maybeFollow,
      preserveMessagePosition,
      positionPill,
      rearmUnread,
      scrollToBottom,
      setActive,
      snapshot,
    });
  }

  return Object.freeze({ createScrollController });
});
