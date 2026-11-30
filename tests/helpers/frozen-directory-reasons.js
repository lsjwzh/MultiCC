'use strict';
// Directory-route oracle at 869c365b, independent of the live Rust reason mapping.
const { isDeveloperToolsMissingGitError } = require('../../src/native/binding').gitService;
const APP_TRANSLOCATION_RE = /\/AppTranslocation\//;

function macPermissionTargets({ execPath = process.execPath, env = process.env } = {}) {
  const app = /^(.*\.app)\/Contents\//.exec(execPath);
  return {
    execPath,
    appBundle: app ? app[1] : null,
    desktop: env.MULTICC_DESKTOP === '1',
    service: env.MULTICC_SERVICE === '1',
    translocated: APP_TRANSLOCATION_RE.test(execPath),
  };
}

function macPermissionGuidance(targets = macPermissionTargets()) {
  const lines = [
    'MultiCC 访问或写入该目录时被拒绝：可能是 macOS 隐私保护，也可能是目录或父目录的文件权限、属主或 ACL 限制。',
    '如果目录位于「桌面 / 文档 / 下载 / iCloud 云盘 / 外接磁盘」，请检查 macOS 隐私授权：',
  ];
  if (targets.translocated) {
    lines.push(
      '另外：MultiCC 现在运行在 macOS 的随机只读副本里（AppTranslocation，通常是从「下载」里直接双击运行的后果），'
      + '这种状态下任何授权都记不住。先把整个目录移出下载目录，并执行：'
      + 'xattr -dr com.apple.quarantine "<安装目录>"，然后重新启动。');
  }
  lines.push('要授权的对象取决于你现在的启动方式：');
  if (targets.service) {
    lines.push(`· 开机自启（launchd）不会弹窗，只能手动添加这一个二进制：${targets.execPath}`);
  } else if (targets.appBundle) {
    lines.push(`· 双击 MultiCC.app 启动：给这个 App 授权 —— ${targets.appBundle}`);
  } else if (targets.desktop) {
    lines.push(`· 桌面版：给 MultiCC.app 授权（当前进程 ${targets.execPath}）`);
  } else {
    lines.push(`· 从终端启动：给你的终端 App（Terminal / iTerm）授权，或直接添加这个二进制：${targets.execPath}`);
  }
  lines.push(
    '打开「系统设置 → 隐私与安全性 → 完全磁盘访问权限」，点 + 后按 Cmd+Shift+G 粘贴上面的路径；'
    + '也可以在终端执行：open "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"');
  lines.push('如果升级前已经授权：macOS 还会校验程序的签名身份和启动来源，路径或版本号相同不代表授权一定适用。'
    + '若列表中的旧条目已开启却仍被拒绝，请移除对应的旧条目，再按上面的当前路径重新添加；'
    + '终端启动、双击 App 和开机自启的授权对象可能不同。');
  lines.push('授权后请完全退出并重新启动 MultiCC，让后台服务重新使用更新后的授权。'
    + '最省事的替代方案：把工作目录放在不受保护的位置，例如 ~/working。');
  return lines.join('\n');
}

// macOS installs /usr/bin/git as a Command Line Tools shim rather than as git.
// Without the tools every git call pops an install dialog and exits non-zero,
// so the raw fatal a user sees ('xcode-select: note: No developer tools were
// found...') reads like a MultiCC bug. It is not, and it is not fixable by
// rewriting this in another language either — the shim is in front of every
// process. Name the one command that fixes it.
function developerToolsGuidance() {
  return [
    'macOS 缺少命令行开发者工具（Command Line Tools），系统里的 git 只是个占位程序，所以任何 git 操作都会失败。',
    '在终端执行这一句即可（会弹窗，点“安装”等它装完，约几百 MB）：',
    '    xcode-select --install',
    '装完后用 git --version 验证：能打印版本号就好了，然后回 MultiCC 重新添加这个目录（不用重启服务）。',
    '如果你已经装了 Xcode，那只是没选中它：sudo xcode-select --switch /Applications/Xcode.app',
    '不想装命令行工具也行：MultiCC 要的只是一个能用的 git。点「免 CLT 安装 Git」，或在终端执行'
      + '（约 65 MB，不弹窗、不要 sudo，装到 ~/.multicc/git，MultiCC 自动使用）：',
    '    curl -fsSL https://raw.githubusercontent.com/lsjwzh/MultiCC/main/install-git.sh | sh',
  ].join('\n');
}

// Machine-readable counterpart to friendlyDirReason: names a fix the UI can
// offer as a button instead of asking the user to retype a command into a
// terminal they may not have open. Only failures with a one-command remedy get
// a code; everything else stays null and the prose alone is shown.
function dirReasonFix(reason) {
  if (!reason) return null;
  // Order mirrors friendlyDirReason: when a message carries both shapes, the
  // missing toolchain is the cause and the denial is downstream noise.
  if (isDeveloperToolsMissingGitError(reason)) return 'install-developer-tools';
  if (reason.startsWith('permission-denied: ')
    || /Operation not permitted|EPERM|unable to get current working directory/i.test(reason)) {
    // Not a fix that can be applied for the user — only macOS can grant this —
    // but the pane is two clicks deep and the binary to add is not obvious, so
    // the button opens the former and the UI names the latter.
    return 'open-disk-access';
  }
  // Cross-platform, not just macOS: a bare cloud VM ships without git, and a
  // fresh service account has no commit identity — both fail the very first
  // directory, when there is not yet a session terminal to repair from. The
  // button opens the ops terminal panel (public/air-ops-terminal.js) with the
  // matching command pre-filled instead of a one-shot endpoint, because the
  // install command depends on the host's package manager.
  if (reason.includes('spawn git ENOENT')) return 'fix-git-missing';
  // Continue to recognize identity errors reported by older installations.
  if (reason.includes('请设置 user.name 和 user.email') || reason.includes('Git 提交身份配置无效')) {
    return 'fix-git-identity';
  }
  if (reason.includes('无法读取 Git 提交身份配置')) return 'fix-git-missing';
  return null;
}

// Which verdicts can heal on their own. A directory that is refused for its
// size, its file count or a TCC denial is refused for a fact about what the user
// chose or what macOS granted; no amount of retrying changes it, and every
// attempt costs a walk over the very directory that got too big (a 623-file /
// 5 GB directory spent the outbox's whole retry budget and dead-lettered the
// user's message with the reason visible only in lastError). `path-missing` and
// `git-error:` stay retryable on purpose: an unmounted volume or a transient git
// failure can be gone by the next tick.
function isPermanentDirReason(reason) {
  if (!reason) return false;
  return reason === 'home-or-above'
    || reason.startsWith('unsuitable: ')
    || reason.startsWith('permission-denied: ');
}

// Turn an ensureDirGitReady reason code into a user-facing message.
function friendlyDirReason(reason) {
  if (!reason) return '目录初始化失败';
  if (reason.startsWith('unsuitable: ')) return reason.slice('unsuitable: '.length);
  if (reason === 'home-or-above') return '不允许选择 $HOME 或更高层目录';
  if (reason === 'path-missing') return '目录不存在';
  // Checked before the denial branch: when both shapes appear in one message,
  // a missing toolchain is the cause and the denial is downstream noise.
  if (isDeveloperToolsMissingGitError(reason)) {
    return developerToolsGuidance() + '\n原始错误: ' + reason;
  }
  // macOS TCC denies git (getcwd → EPERM) inside Desktop/Documents/Downloads
  // for processes without Full Disk Access; the bare git fatal is unreadable.
  // The text is written for macOS and is also what a Linux EPERM gets — that
  // predates this branch (the old message had the same shape), and a plain
  // "Permission denied" is at least still named correctly in 原始错误.
  if (reason.startsWith('permission-denied: ')
    || /Operation not permitted|EPERM|unable to get current working directory/i.test(reason)) {
    return macPermissionGuidance() + '\n原始错误: ' + reason;
  }
  return '无法将目录初始化为 git 仓库: ' + reason;
}

module.exports = { friendlyDirReason, dirReasonFix };
