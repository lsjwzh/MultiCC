(function (root) {
  'use strict';

  const BLOCKED_PREFIX = '⚠️ 自动提交未合并：主仓库';
  const DIRTY_BASE_PATTERN = /^⚠️ 自动提交未合并：主仓库（[^）]+）工作区有未提交改动/;

  function isBlockedMessage(text) {
    return typeof text === 'string' && DIRTY_BASE_PATTERN.test(text.trim());
  }

  function buildPrompt(message) {
    const report = String(message || '').trim();
    return [
      '请处理 MultiCC 自动提交被主仓库工作区阻塞的问题。',
      '',
      `系统报告：${report}`,
      '',
      '请先检查主仓库的 git status --short、必要的 git diff，以及仓库中的 AGENTS.md、.gitignore 和项目约定。',
      '逐个检查所有未提交文件，判断它属于下面哪一种处理方式，并说明依据：',
      '1. 纳入本次改动并提交。',
      '2. 加入合适的 .gitignore 规则，并保留已经存在的用户改动。',
      '3. 移动到仓库约定的固定目录。',
      '无法确定时保留文件并向我提问，不要删除、覆盖或用 git reset 清理用户内容。',
      '请执行你能安全完成的处理。若判断文件应纳入本次改动，请按仓库规则提交它们，但不要执行合并。完成后再次运行 git status --short，报告每个文件的决定、执行的命令和仍需我确认的事项。',
    ].join('\n');
  }

  function decorate(element, message, onReview) {
    if (!element || !isBlockedMessage(message) || typeof onReview !== 'function') return false;
    if (element.querySelector && element.querySelector('.auto-commit-help-btn')) return true;

    const button = (element.ownerDocument || root.document).createElement('button');
    button.type = 'button';
    button.className = 'auto-commit-help-btn';
    button.textContent = '让 AI 处理这些改动';
    button.title = '让 AI 判断这些文件应提交、忽略或移动到固定目录';
    button.style.cssText = [
      'margin-left:8px', 'padding:3px 8px', 'border:1px solid var(--chat-warning,#d29922)',
      'border-radius:5px', 'background:transparent', 'color:inherit', 'cursor:pointer',
      'font:inherit', 'font-size:12px',
    ].join(';');
    button.addEventListener('click', () => onReview(buildPrompt(message), button));
    element.appendChild(button);
    return true;
  }

  const api = { BLOCKED_PREFIX, isBlockedMessage, buildPrompt, decorate };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  root.MultiCCAutoCommitHelp = api;
})(typeof window !== 'undefined' ? window : globalThis);
