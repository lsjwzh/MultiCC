/* Lightweight task-open request for the Air shell. */
(function installAirTaskEntry(root) {
  async function open({ taskId, api, notice, visit = false }) {
    if (!taskId) return false;
    try {
      const suffix = visit ? '' : '?visit=0';
      const entry = await api(`/api/air/tasks/${encodeURIComponent(taskId)}/open${suffix}`);
      root.__multiccAirTaskOpen = entry;
      root.dispatchEvent(new CustomEvent('multicc-air-task-open', { detail: entry }));
      return true;
    } catch (error) {
      // Old hosts have no lightweight route; their chat-shell bootstrap still
      // resolves the task, so only surface real failures.
      if (error?.status !== 404 && error?.status !== 405) notice?.(error.message);
      return false;
    }
  }
  root.MultiCCAirTaskEntry = { open };
})(window);
