part of 'remote_screen_screen.dart';

/// 键盘条的功能键/快捷键：[label, spec]。spec 里 `+` 分段，修饰键映射成
/// RFB keysym，其余段按单字符或命名键解析 —— 与 Web 版 KEYS 表一致。
/// ⌘ 只是 Mac 的写法：本机是 Linux 时按能力画像换成 Ctrl（见 [_remapLabel]）。
const List<List<String>> _keyBarSpecs = [
  ['⏎', 'return'],
  ['Esc', 'escape'],
  ['Tab', 'tab'],
  ['⌫', 'backspace'],
  ['Space', 'space'],
  ['←', 'left'],
  ['↑', 'up'],
  ['↓', 'down'],
  ['→', 'right'],
  ['⌘A', 'cmd+a'],
  ['⌘C', 'cmd+c'],
  ['⌘V', 'cmd+v'],
  ['⌘Z', 'cmd+z'],
  ['⌘Tab', 'cmd+tab'],
  ['⌘W', 'cmd+w'],
];

/// 「更多」面板：F1–F12、Home/End/PgUp/PgDn、前向 Delete、常用 ⌘ 快捷键。
const List<List<String>> _moreKeySpecs = [
  ['F1', 'f1'],
  ['F2', 'f2'],
  ['F3', 'f3'],
  ['F4', 'f4'],
  ['F5', 'f5'],
  ['F6', 'f6'],
  ['F7', 'f7'],
  ['F8', 'f8'],
  ['F9', 'f9'],
  ['F10', 'f10'],
  ['F11', 'f11'],
  ['F12', 'f12'],
  ['Home', 'home'],
  ['End', 'end'],
  ['PgUp', 'pageup'],
  ['PgDn', 'pagedown'],
  ['⌦', 'delete'],
  ['⌘Space', 'cmd+space'],
  ['⌘Q', 'cmd+q'],
  ['⌘S', 'cmd+s'],
  ['⌘F', 'cmd+f'],
  ['⌘T', 'cmd+t'],
  ['⌘N', 'cmd+n'],
  ['⇧Tab', 'shift+tab'],
  ['⌃C', 'ctrl+c'],
];

/// 按住会连发的键：初始 400ms 后每 70ms 一次（退格、前向 Delete、方向键）。
const Set<String> _repeatSpecs = {
  'backspace',
  'delete',
  'left',
  'up',
  'down',
  'right',
};

const Map<String, int> _namedKeysyms = {
  'return': RfbKeysyms.enter,
  'enter': RfbKeysyms.enter,
  'escape': RfbKeysyms.escape,
  'esc': RfbKeysyms.escape,
  'tab': RfbKeysyms.tab,
  'backspace': RfbKeysyms.backspace,
  'delete': RfbKeysyms.delete,
  'space': 0x20,
  'left': RfbKeysyms.left,
  'up': RfbKeysyms.up,
  'down': RfbKeysyms.down,
  'right': RfbKeysyms.right,
  'home': RfbKeysyms.home,
  'end': RfbKeysyms.end,
  'pageup': RfbKeysyms.pageUp,
  'pgup': RfbKeysyms.pageUp,
  'pagedown': RfbKeysyms.pageDown,
  'pgdn': RfbKeysyms.pageDown,
  'f1': RfbKeysyms.f1,
  'f2': RfbKeysyms.f1 + 1,
  'f3': RfbKeysyms.f1 + 2,
  'f4': RfbKeysyms.f1 + 3,
  'f5': RfbKeysyms.f1 + 4,
  'f6': RfbKeysyms.f1 + 5,
  'f7': RfbKeysyms.f1 + 6,
  'f8': RfbKeysyms.f1 + 7,
  'f9': RfbKeysyms.f1 + 8,
  'f10': RfbKeysyms.f1 + 9,
  'f11': RfbKeysyms.f1 + 10,
  'f12': RfbKeysyms.f1 + 11,
};

const Map<String, int> _modifierKeysyms = {
  'shift': RfbKeysyms.shiftL,
  'ctrl': RfbKeysyms.ctrlL,
  'control': RfbKeysyms.ctrlL,
  'alt': RfbKeysyms.altL,
  'option': RfbKeysyms.altL,
  'cmd': RfbKeysyms.cmdL,
  'command': RfbKeysyms.cmdL,
  'meta': RfbKeysyms.cmdL,
};
