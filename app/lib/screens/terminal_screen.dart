import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:provider/provider.dart';
import 'package:xterm/xterm.dart';

import '../i18n.dart';
import '../models/message.dart';
import '../providers/session_manager.dart';
import '../services/session_service.dart';
import '../services/settings_service.dart';
import '../services/terminal_service.dart';
import '../utils/cli_display.dart';
import '../widgets/conflict_diff_dialog.dart';
import '../widgets/terminal_copy_button.dart';
import '../widgets/voice_composer.dart';
import 'memo_screen.dart';

class TerminalScreen extends StatefulWidget {
  final SettingsService settings;
  final Session session;
  final Future<Session> Function()? createSession;

  const TerminalScreen({
    super.key,
    required this.settings,
    required this.session,
  }) : createSession = null;

  /// Open the terminal screen immediately while the server creates the
  /// underlying terminal session; connects automatically once [createSession]
  /// resolves, or shows an inline retry control inside the terminal screen.
  const TerminalScreen.creating({
    super.key,
    required this.settings,
    required Session placeholderSession,
    required Future<Session> Function() this.createSession,
  }) : session = placeholderSession;

  @override
  State<TerminalScreen> createState() => _TerminalScreenState();
}

class _TerminalScreenState extends State<TerminalScreen> {
  late Session _session;
  TerminalService? _svc;
  StreamSubscription<TerminalConnectionState>? _connSub;
  TerminalConnectionState _connState = TerminalConnectionState.disconnected;
  bool _creating = false;
  String? _createError;

  /// 键盘条上的自定义按键（常用命令存成一颗键）。只在本设备持久化。
  List<TerminalMacro> _macros = const [];

  /// 用粘滞 Ctrl 版的 Terminal：键盘条的 Ctrl 键和软键盘的字母输入共享
  /// 同一个 armed 状态（见 StickyCtrlTerminal 的注释）。
  final StickyCtrlTerminal _terminal = StickyCtrlTerminal(maxLines: 5000);

  /// 长按选中的那一段文字归它管（xterm 的 TerminalView 自己建的那份拿不到），
  /// 「复制」按钮要读的就是它的 selection。
  final TerminalController _controller = TerminalController();

  /// 语音输入：整段录音后经 `/api/voice/stt` 转写，终端没有输入框——
  /// 转文字后会落进这个隐形的 [_voiceTarget]，监听器立刻把它打进 pty 并清空。
  /// 和 web 终端一致：只写入文字、不自动回车，让用户确认后自己按 Enter。
  final TextEditingController _voiceTarget = TextEditingController();
  late final VoiceComposerController _voice;

  @override
  void initState() {
    super.initState();
    _session = widget.session;
    _voice = VoiceComposerController(
      settings: widget.settings,
      target: _voiceTarget,
    );
    _voiceTarget.addListener(_flushVoiceToTerminal);
    _macros = widget.settings.readTerminalMacros();
    if (widget.createSession != null) {
      unawaited(_runCreateSession());
    } else {
      _attachService(_session);
    }
  }

  void _attachService(Session session) {
    _connSub?.cancel();
    _svc?.dispose();
    final svc = TerminalService(
      settings: widget.settings,
      sessionId: session.id,
      terminalOverride: _terminal,
    );
    _svc = svc;
    _connSub = svc.onStateChange.listen((s) {
      if (mounted) setState(() => _connState = s);
    });
    svc.connect();
  }

  Future<void> _runCreateSession() async {
    final creator = widget.createSession;
    if (creator == null) return;
    setState(() {
      _creating = true;
      _createError = null;
      _connState = TerminalConnectionState.connecting;
    });
    try {
      final created = await creator();
      if (!mounted) return;
      setState(() {
        _session = created;
        _creating = false;
        _createError = null;
      });
      _attachService(created);
    } catch (error) {
      if (!mounted) return;
      setState(() {
        _creating = false;
        _createError = error.toString();
        _connState = TerminalConnectionState.disconnected;
      });
    }
  }

  void _flushVoiceToTerminal() {
    final text = _voiceTarget.text;
    if (text.isEmpty) return;
    _terminal.ctrlArmed.value = false;
    _terminal.textInput(text);
    // 听写提交还没返回完（它在赋值之后还会改 _pending*），等它收尾再清。
    scheduleMicrotask(() {
      _voiceTarget.clear();
      _voice.clearPendingVoice();
    });
  }

  @override
  void dispose() {
    _voiceTarget.removeListener(_flushVoiceToTerminal);
    _voice.dispose();
    _voiceTarget.dispose();
    _controller.dispose();
    _connSub?.cancel();
    _svc?.dispose();
    _terminal.ctrlArmed.dispose();
    super.dispose();
  }

  /// 点自定义按键：把保存的文本原样打进终端，「发送后回车」时再补一个 CR。
  /// 粘滞 Ctrl 先熄掉 —— 文本宏和修饰键没有合理的组合语义。
  void _sendMacro(TerminalMacro macro) {
    _terminal.ctrlArmed.value = false;
    _terminal.textInput(macro.text);
    if (macro.sendEnter) _terminal.keyInput(TerminalKey.enter);
  }

  /// Paste the local clipboard into the remote PTY without submitting it.
  /// Keeping this on the same textInput path as the IME preserves multi-line
  /// paste behavior and the terminal's normal output callback.
  Future<void> _pasteClipboard() async {
    try {
      final data = await Clipboard.getData(Clipboard.kTextPlain);
      final text = data?.text;
      if (text == null || text.isEmpty) return;
      _terminal.ctrlArmed.value = false;
      _terminal.textInput(text);
    } catch (_) {
      // Clipboard access can be denied by the platform. The terminal remains
      // usable through the regular keyboard in that case.
    }
  }

  Future<void> _manageMacros() async {
    var list = List<TerminalMacro>.from(_macros);
    final labelCtrl = TextEditingController();
    final textCtrl = TextEditingController();
    var sendEnter = true;
    await showDialog<void>(
      context: context,
      builder: (dialogContext) => StatefulBuilder(
        builder: (dialogContext, setDialogState) => AlertDialog(
          backgroundColor: const Color(0xFFffffff),
          title: const Text(
            '自定义按键',
            style: TextStyle(fontSize: 15, color: Color(0xFF20364d)),
          ),
          content: SizedBox(
            width: double.maxFinite,
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                if (list.isEmpty)
                  const Padding(
                    padding: EdgeInsets.only(bottom: 8),
                    child: Text(
                      '把常用命令存成一颗键，点一下就发进终端。',
                      style: TextStyle(color: Color(0xFF6f8096), fontSize: 12),
                    ),
                  ),
                for (final macro in list)
                  Row(
                    children: [
                      Expanded(
                        child: Text(
                          '${macro.label}  →  ${macro.text}',
                          style: const TextStyle(
                            color: Color(0xFF233249),
                            fontSize: 12,
                            fontFamily: 'monospace',
                          ),
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                      GestureDetector(
                        onTap: () => setDialogState(
                          () => list.removeWhere((m) => m == macro),
                        ),
                        child: const Padding(
                          padding: EdgeInsets.symmetric(horizontal: 6),
                          child: Icon(
                            Icons.close,
                            size: 16,
                            color: Color(0xFF8b9cae),
                          ),
                        ),
                      ),
                    ],
                  ),
                const Divider(height: 20),
                TextField(
                  controller: labelCtrl,
                  decoration: const InputDecoration(
                    labelText: '按键名（如 gs）',
                    isDense: true,
                  ),
                ),
                TextField(
                  controller: textCtrl,
                  maxLines: 2,
                  decoration: const InputDecoration(
                    labelText: '发送内容（如 git status）',
                    isDense: true,
                  ),
                ),
                InkWell(
                  onTap: () => setDialogState(() => sendEnter = !sendEnter),
                  child: Row(
                    children: [
                      SizedBox(
                        width: 32,
                        child: Checkbox(
                          value: sendEnter,
                          onChanged: (v) =>
                              setDialogState(() => sendEnter = v ?? false),
                        ),
                      ),
                      const Text(
                        '发送后回车',
                        style: TextStyle(color: Color(0xFF6f8096), fontSize: 12),
                      ),
                    ],
                  ),
                ),
              ],
            ),
          ),
          actions: [
            TextButton(
              onPressed: () {
                final label = labelCtrl.text.trim();
                final text = textCtrl.text;
                if (label.isEmpty ||
                    text.isEmpty ||
                    list.length >= SettingsService.terminalMacroMax) {
                  return;
                }
                setDialogState(() {
                  list.add(TerminalMacro(
                    label: label,
                    text: text,
                    sendEnter: sendEnter,
                  ));
                  labelCtrl.clear();
                  textCtrl.clear();
                });
              },
              child: const Text(
                '添加',
                style: TextStyle(color: Color(0xFF1267b5)),
              ),
            ),
            TextButton(
              onPressed: () => Navigator.pop(dialogContext),
              child: const Text(
                '完成',
                style: TextStyle(
                  color: Color(0xFF1267b5),
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
          ],
        ),
      ),
    );
    labelCtrl.dispose();
    textCtrl.dispose();
    if (list != _macros) {
      await widget.settings.saveTerminalMacros(list);
      if (mounted) setState(() => _macros = list);
    }
  }

  Future<void> _confirmMerge() async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        backgroundColor: const Color(0xFFffffff),
        title: const Text(
          '合并 worktree',
          style: TextStyle(fontSize: 15, color: Color(0xFF20364d)),
        ),
        content: const Text(
          '把此会话 worktree 的改动合并回基分支？\n未提交的改动会先自动提交。',
          style: TextStyle(color: Color(0xFF233249)),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialogContext, false),
            child: const Text('取消', style: TextStyle(color: Color(0xFF6f8096))),
          ),
          TextButton(
            onPressed: () => Navigator.pop(dialogContext, true),
            child: const Text(
              '合并',
              style: TextStyle(
                color: Color(0xFF1267b5),
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
        ],
      ),
    );
    if (ok != true || !mounted || _creating || _createError != null) return;
    final messenger = ScaffoldMessenger.of(context);
    messenger.showSnackBar(const SnackBar(content: Text('正在合并 worktree...')));
    try {
      final result = await SessionService(
        settings: widget.settings,
      ).mergeSession(_session.id);
      final hasConflict =
          result['conflicts'] is List &&
          (result['conflicts'] as List).isNotEmpty;
      String msg;
      if (result['ok'] == true) {
        msg = result['merged'] == true
            ? '✓ 已合并 ${result['commits']} 个提交回基分支'
            : '✓ ${result['message'] ?? '没有新提交需要合并'}';
      } else if (result['conflicts'] != null) {
        msg = '⚠️ 合并冲突，已 abort：${(result['conflicts'] as List).join(', ')}';
      } else {
        msg = '合并失败：${result['error'] ?? ''}';
      }
      messenger.hideCurrentSnackBar();
      messenger.showSnackBar(SnackBar(content: Text(msg)));
      if (hasConflict && mounted) {
        await showConflictDiffDialog(
          context,
          sessionId: _session.id,
          result: result,
        );
      }
    } catch (e) {
      messenger.hideCurrentSnackBar();
      messenger.showSnackBar(SnackBar(content: Text('合并请求失败：$e')));
    }
  }

  @override
  Widget build(BuildContext context) {
    _voice.syncSettings(widget.settings);
    return Scaffold(
      backgroundColor: const Color(0xFFf4f8fd),
      appBar: PreferredSize(
        preferredSize: const Size.fromHeight(48),
        child: _TerminalAppBar(
          session: _session,
          connState: _connState,
          onReconnect: () {
            if (_createError != null) {
              unawaited(_runCreateSession());
            } else {
              _svc?.manualReconnect();
            }
          },
          onMerge: _confirmMerge,
        ),
      ),
      body: SafeArea(
        top: false,
        child: Column(
          children: [
            Expanded(
              // 浮层而不是插进 Column：TerminalView 是 autoResize 的，多一行就
              // 会 resize 远端 pty，把整屏输出重排一次。
              child: Stack(
                children: [
                  Positioned.fill(
                    child: TerminalView(
                      _terminal,
                      controller: _controller,
                      theme: _kTerminalTheme,
                      textStyle: const TerminalStyle(
                        fontSize: 13,
                        fontFamily: 'monospace',
                      ),
                      autofocus: !_creating && _createError == null,
                      backgroundOpacity: 1.0,
                      padding: const EdgeInsets.all(4),
                      // 不开这个，iOS 软键盘的退格键永远敲不到 onDelete（空编辑态
                      // 下 updateEditingValue 根本不来）——手机上就「不能回退删除」。
                      deleteDetection: true,
                    ),
                  ),
                  if (_creating || _createError != null)
                    Positioned.fill(
                      child: ColoredBox(
                        key: const ValueKey('terminal-creating-overlay'),
                        color: const Color(0xFFf4f8fd),
                        child: Center(
                          child: SingleChildScrollView(
                            padding: const EdgeInsets.all(24),
                            child: Column(
                              mainAxisSize: MainAxisSize.min,
                              children: [
                                if (_creating) ...[
                                  const CircularProgressIndicator(),
                                  const SizedBox(height: 16),
                                  Text(
                                    t('terminalCreating'),
                                    textAlign: TextAlign.center,
                                    style: const TextStyle(
                                      color: Color(0xFF20364d),
                                      fontSize: 14,
                                    ),
                                  ),
                                ] else ...[
                                  const Icon(
                                    Icons.error_outline_rounded,
                                    color: Color(0xFFc62828),
                                    size: 28,
                                  ),
                                  const SizedBox(height: 12),
                                  Text(
                                    t('terminalCreateFailed'),
                                    textAlign: TextAlign.center,
                                    style: const TextStyle(
                                      color: Color(0xFF20364d),
                                      fontSize: 14,
                                      fontWeight: FontWeight.w600,
                                    ),
                                  ),
                                  const SizedBox(height: 6),
                                  Text(
                                    _createError!,
                                    textAlign: TextAlign.center,
                                    style: const TextStyle(
                                      color: Color(0xFF6f8096),
                                      fontSize: 12.5,
                                    ),
                                  ),
                                  const SizedBox(height: 14),
                                  TextButton(
                                    key: const ValueKey('terminal-create-retry'),
                                    onPressed: _runCreateSession,
                                    child: Text(t('retry')),
                                  ),
                                ],
                              ],
                            ),
                          ),
                        ),
                      ),
                    ),
                  // 长按选中文字之后才有东西可点（见 TerminalCopyButton）。
                  Positioned(
                    right: 12,
                    bottom: 12,
                    child: TerminalCopyButton(
                      terminal: _terminal,
                      controller: _controller,
                    ),
                  ),
                  // 听写浮层同样盖在终端上、不占布局（理由见上）。
                  Positioned(
                    left: 8,
                    right: 8,
                    bottom: 8,
                    child: ListenableBuilder(
                      listenable: _voice,
                      builder: (_, _) => _voice.showHud
                          ? VoiceDictationHud(controller: _voice)
                          : const SizedBox.shrink(),
                    ),
                  ),
                ],
              ),
            ),
            TerminalKeyBar(
              voice: _voice,
              voiceEnabled: _connState == TerminalConnectionState.connected,
              terminal: _terminal,
              ctrlArmed: _terminal.ctrlArmed,
              onPaste: _pasteClipboard,
              macros: _macros,
              onMacro: _sendMacro,
              onEditMacros: _manageMacros,
            ),
          ],
        ),
      ),
    );
  }
}

class _TerminalAppBar extends StatelessWidget {
  final Session session;
  final TerminalConnectionState connState;
  final VoidCallback onReconnect;
  final VoidCallback onMerge;

  const _TerminalAppBar({
    required this.session,
    required this.connState,
    required this.onReconnect,
    required this.onMerge,
  });

  @override
  Widget build(BuildContext context) {
    Color dotColor;
    String stateLabel;
    switch (connState) {
      case TerminalConnectionState.connected:
        dotColor = const Color(0xFF1e8a55);
        stateLabel = 'Connected';
        break;
      case TerminalConnectionState.connecting:
        dotColor = const Color(0xFFa85a25);
        stateLabel = 'Connecting…';
        break;
      case TerminalConnectionState.disconnected:
        dotColor = const Color(0xFF8a9aab);
        stateLabel = 'Disconnected';
        break;
    }

    return Container(
      decoration: const BoxDecoration(
        color: Color(0xFFffffff),
        border: Border(bottom: BorderSide(color: Color(0xFFdce6f1))),
      ),
      padding: EdgeInsets.fromLTRB(
        12,
        MediaQuery.of(context).padding.top + 4,
        12,
        4,
      ),
      child: Row(
        children: [
          GestureDetector(
            onTap: () => Navigator.of(context).pop(),
            child: const Icon(
              Icons.arrow_back_rounded,
              color: Color(0xFF233249),
              size: 20,
            ),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Row(
                  children: [
                    _cliBadge(session.cli),
                    const SizedBox(width: 6),
                    Flexible(
                      child: Text(
                        session.label?.isNotEmpty == true
                            ? session.label!
                            : session.id,
                        style: const TextStyle(
                          color: Color(0xFF20364d),
                          fontWeight: FontWeight.w600,
                          fontSize: 14,
                          fontFamily: 'monospace',
                        ),
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  ],
                ),
                Row(
                  children: [
                    Container(
                      width: 6,
                      height: 6,
                      decoration: BoxDecoration(
                        color: dotColor,
                        shape: BoxShape.circle,
                      ),
                    ),
                    const SizedBox(width: 5),
                    Text(
                      stateLabel,
                      style: const TextStyle(
                        color: Color(0xFF6f8096),
                        fontSize: 11,
                      ),
                    ),
                    const SizedBox(width: 8),
                    Text(
                      session.shortCwd,
                      style: const TextStyle(
                        color: Color(0xFF8b9cae),
                        fontSize: 11,
                        fontFamily: 'monospace',
                      ),
                      overflow: TextOverflow.ellipsis,
                    ),
                  ],
                ),
              ],
            ),
          ),
          Tooltip(
            message: '项目备忘',
            child: GestureDetector(
              onTap: () => _openMemoFromTerminal(context, session.id),
              child: const Padding(
                padding: EdgeInsets.symmetric(horizontal: 6),
                child: Icon(
                  Icons.sticky_note_2_outlined,
                  color: Color(0xFF233249),
                  size: 20,
                ),
              ),
            ),
          ),
          Tooltip(
            message: '合并 worktree',
            child: GestureDetector(
              onTap: onMerge,
              child: const Padding(
                padding: EdgeInsets.symmetric(horizontal: 6),
                child: Icon(
                  Icons.merge_type,
                  color: Color(0xFF233249),
                  size: 20,
                ),
              ),
            ),
          ),
          if (connState == TerminalConnectionState.disconnected)
            GestureDetector(
              onTap: onReconnect,
              child: const Icon(
                Icons.refresh_rounded,
                color: Color(0xFF1267b5),
                size: 20,
              ),
            ),
        ],
      ),
    );
  }
}

// Open the directory-memo screen for the terminal session's directory.
void _openMemoFromTerminal(BuildContext context, String sessionId) {
  final mgr = Provider.of<SessionManager>(context, listen: false);
  Session? s;
  for (final x in mgr.sessions) {
    if (x.id == sessionId) {
      s = x;
      break;
    }
  }
  if (s == null) {
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(const SnackBar(content: Text('Session 信息未加载')));
    return;
  }
  Directory? d;
  for (final x in mgr.directories) {
    if (x.id == s.dirId) {
      d = x;
      break;
    }
  }
  if (d == null) {
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(const SnackBar(content: Text('找不到对应工作区')));
    return;
  }
  Navigator.push(
    context,
    MaterialPageRoute<void>(
      builder: (_) => MemoScreen(directory: d!, mgr: mgr),
    ),
  );
}

Widget _cliBadge(SessionCli cli) {
  // 品牌色只有一份（utils/cli_display.dart 的家族表）。这里原先手抄了一张 11 个色值的
  // 表，其中 claude-exp 是自造的 0xFFdf7950、codex-exp 用的是 Web 的十六进制值 ——
  // 同一家族的徽标于是有两种橙、两种绿。
  final color = cliDisplayColor(cli.name);
  return Container(
    padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 1),
    decoration: BoxDecoration(
      color: color.withOpacity(0.15),
      border: Border.all(color: color.withOpacity(0.4)),
      borderRadius: BorderRadius.circular(4),
    ),
    child: Text(
      cli.name,
      style: TextStyle(color: color, fontSize: 9, fontWeight: FontWeight.w700),
    ),
  );
}

/// 粘滞 Ctrl（Termux/Blink 惯例）：armed 时下一个字母输入自动变成 Ctrl+字母。
/// 软键盘的字母在 xterm 里走 `keyInput(keyA..keyZ)`（terminal_view 的
/// _onInsert 先按 hardware key 试），所以拦 keyInput 就同时覆盖了软键盘、
/// 键盘条和物理键盘三条来路；textInput 兜 IME 直落文本的那条路。
class StickyCtrlTerminal extends Terminal {
  StickyCtrlTerminal({super.maxLines});

  final ValueNotifier<bool> ctrlArmed = ValueNotifier<bool>(false);

  static bool _isLetter(TerminalKey key) {
    final name = key.name;
    return name.length == 4 && name.startsWith('key');
  }

  @override
  bool keyInput(
    TerminalKey key, {
    bool shift = false,
    bool alt = false,
    bool ctrl = false,
  }) {
    final armed = ctrlArmed.value && !ctrl && !alt && !shift;
    if (armed) {
      // 粘滞是一次性的：下一个键无论是什么都吃掉（Termux 行为），只有真按着
      // Ctrl 的组合键不消耗它。
      ctrlArmed.value = false;
      if (_isLetter(key)) {
        return super.keyInput(key, ctrl: true);
      }
      // 方向键等非字母键也带着 Ctrl 发（Ctrl+←→ 在 readline 里是按词跳），
      // 键位表不收的组合再按原样发一次。
      return super.keyInput(key, ctrl: true) || super.keyInput(key);
    }
    return super.keyInput(key, shift: shift, alt: alt, ctrl: ctrl);
  }

  @override
  void textInput(String text) {
    if (ctrlArmed.value && text.length == 1) {
      final c = text.codeUnitAt(0);
      final lower = c >= 0x41 && c <= 0x5A ? c + 0x20 : c;
      if (lower >= 0x61 && lower <= 0x7A) {
        ctrlArmed.value = false;
        charInput(lower, ctrl: true);
        return;
      }
    }
    super.textInput(text);
  }
}

/// Mobile-friendly key bar for common terminal keys. Public so the widget test
/// can pump it alone and assert each key emits the right byte.
class TerminalKeyBar extends StatelessWidget {
  final Terminal terminal;
  /// 粘滞 Ctrl 的开关状态。只在是 [StickyCtrlTerminal] 时由屏幕传入其自带的
  /// notifier；传 null 则不显示 Ctrl 键（退化成无粘滞的旧行为）。
  final ValueNotifier<bool>? ctrlArmed;
  /// 自定义按键：屏幕侧负责持久化和发送（onMacro），键盘条只管摆出来。
  final List<TerminalMacro> macros;
  final ValueChanged<TerminalMacro>? onMacro;
  /// 传了才显示「＋」（管理自定义按键的入口）。
  final VoidCallback? onEditMacros;
  /// 传了才在最左显示麦克风键（语音输入）；[voiceEnabled] 是连接态门禁。
  final VoiceComposerController? voice;
  final bool voiceEnabled;
  /// Reads the local clipboard and inserts it into the terminal. Kept as a
  /// callback so the bar remains easy to exercise without a full screen.
  final VoidCallback? onPaste;
  const TerminalKeyBar({
    super.key,
    required this.terminal,
    this.voice,
    this.voiceEnabled = true,
    this.onPaste,
    this.ctrlArmed,
    this.macros = const [],
    this.onMacro,
    this.onEditMacros,
  });

  @override
  Widget build(BuildContext context) {
    return Container(
      decoration: const BoxDecoration(
        color: Color(0xFFffffff),
        border: Border(top: BorderSide(color: Color(0xFFdce6f1))),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 6),
      child: Row(
        children: [
          Expanded(
            child: SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: Row(
                children: [
                  if (voice != null)
                    VoiceMicButton(controller: voice!, enabled: voiceEnabled),
                  // 回车和退格放在最左：软键盘的退格靠 deleteDetection 才工作、回车键
                  // 依输入法而定，这两个是手机上「终端能不能用」的底线，必须一眼可见。
                  _Key('⌫', () => terminal.keyInput(TerminalKey.backspace),
                      repeat: true),
                  _Key('Enter', () => terminal.keyInput(TerminalKey.enter)),
                  if (onPaste != null)
                    _Key('粘贴', onPaste!, tooltip: '粘贴本机剪贴板'),
                  // Ctrl+C 留成一颗实体键：中断跑飞的命令是安全操作，不该要两步。
                  _Key(
                    'Ctrl+C',
                    () => terminal.keyInput(TerminalKey.keyC, ctrl: true),
                  ),
                  // 其余 Ctrl 组合（^A/^E/^W/^U/^D/^Z…）交给粘滞 Ctrl，不再逐颗枚举。
                  if (ctrlArmed != null)
                    _CtrlKey(ctrlArmed: ctrlArmed!),
                  _Key('Tab', () => terminal.keyInput(TerminalKey.tab)),
                  _Key('Esc', () => terminal.keyInput(TerminalKey.escape)),
                  _Key('↑', () => terminal.keyInput(TerminalKey.arrowUp),
                      repeat: true),
                  _Key('↓', () => terminal.keyInput(TerminalKey.arrowDown),
                      repeat: true),
                  _Key('←', () => terminal.keyInput(TerminalKey.arrowLeft),
                      repeat: true),
                  _Key('→', () => terminal.keyInput(TerminalKey.arrowRight),
                      repeat: true),
                  // claude TUI 里翻长输出全靠这两个，方向键一格一格翻不动。
                  _Key('PgUp', () => terminal.keyInput(TerminalKey.pageUp),
                      repeat: true),
                  _Key('PgDn', () => terminal.keyInput(TerminalKey.pageDown),
                      repeat: true),
                  _Key('Home', () => terminal.keyInput(TerminalKey.home),
                      repeat: true),
                  _Key('End', () => terminal.keyInput(TerminalKey.end),
                      repeat: true),
                  // 自定义按键排在固定键后面：常用命令离手边近一点。
                  for (final macro in macros)
                    _Key(macro.label, () => onMacro?.call(macro)),
                  if (onEditMacros != null)
                    _Key('＋', onEditMacros!, tooltip: '自定义按键'),
                ],
              ),
            ),
          ),
          // 触控板不跟着键区横滚（固定在最右），方向键从此可以拖出来。
          TerminalGesturePad(terminal: terminal),
        ],
      ),
    );
  }
}

/// 触控手势区（Termius 的 hold-and-drag 一族）：滑动发送方向键，位移每满
/// 26px 发一颗，移动方向就是箭头方向，两轴各自计数（斜滑 = 交替两个方向）。
/// 对 claude TUI 的列表选择来说，这就是「不用一格一格点方向键」的那只手。
class TerminalGesturePad extends StatefulWidget {
  final Terminal terminal;
  const TerminalGesturePad({super.key, required this.terminal});

  @override
  State<TerminalGesturePad> createState() => _TerminalGesturePadState();
}

class _TerminalGesturePadState extends State<TerminalGesturePad> {
  static const double _stepPx = 26;
  double _dx = 0;
  double _dy = 0;

  void _onPan(DragUpdateDetails details) {
    _dx += details.delta.dx;
    _dy += details.delta.dy;
    while (_dy <= -_stepPx) {
      _dy += _stepPx;
      widget.terminal.keyInput(TerminalKey.arrowUp);
    }
    while (_dy >= _stepPx) {
      _dy -= _stepPx;
      widget.terminal.keyInput(TerminalKey.arrowDown);
    }
    while (_dx <= -_stepPx) {
      _dx += _stepPx;
      widget.terminal.keyInput(TerminalKey.arrowLeft);
    }
    while (_dx >= _stepPx) {
      _dx -= _stepPx;
      widget.terminal.keyInput(TerminalKey.arrowRight);
    }
  }

  @override
  Widget build(BuildContext context) {
    return Semantics(
      label: '滑动发送方向键',
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onPanUpdate: _onPan,
        onPanEnd: (_) {
          // 抬手清零余量：下一段滑动不该继承上一段的零头方向。
          _dx = 0;
          _dy = 0;
        },
        child: Container(
          margin: const EdgeInsets.only(left: 4),
          padding: const EdgeInsets.symmetric(horizontal: 10),
          height: 28,
          decoration: BoxDecoration(
            color: const Color(0xFFf8fbff),
            border: Border.all(color: const Color(0xFFdce6f1)),
            borderRadius: BorderRadius.circular(5),
          ),
          child: const Icon(
            Icons.open_with,
            size: 16,
            color: Color(0xFF6f8096),
          ),
        ),
      ),
    );
  }
}

/// 粘滞 Ctrl 键：点亮 = armed，下一个键消耗掉它。样式和 [_Key] 同一套，
/// 只是 armed 时换成主题蓝底白字，让「修饰键还挂着」一眼可见。
class _CtrlKey extends StatelessWidget {
  final ValueNotifier<bool> ctrlArmed;
  const _CtrlKey({required this.ctrlArmed});

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<bool>(
      valueListenable: ctrlArmed,
      builder: (context, armed, _) {
        return GestureDetector(
          // 读当前值而不是 builder 闭包里的 armed：消耗粘滞的那次 keyInput 可能
          // 还没来得及 rebuild，用旧值会把「取消」错算成「保持」。
          onTap: () => ctrlArmed.value = !ctrlArmed.value,
          child: Container(
            margin: const EdgeInsets.symmetric(horizontal: 3),
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
            decoration: BoxDecoration(
              color: armed ? const Color(0xFF1267b5) : const Color(0xFFf8fbff),
              border: Border.all(
                color: armed ? const Color(0xFF1267b5) : const Color(0xFFdce6f1),
              ),
              borderRadius: BorderRadius.circular(5),
            ),
            child: Text(
              'Ctrl',
              style: TextStyle(
                color: armed ? const Color(0xFFffffff) : const Color(0xFF233249),
                fontSize: 12,
                fontFamily: 'monospace',
                fontWeight: armed ? FontWeight.w700 : FontWeight.w400,
              ),
            ),
          ),
        );
      },
    );
  }
}

class _Key extends StatefulWidget {
  final String label;
  final VoidCallback onTap;
  /// 长按连发（Termux 行为）：按住约半秒后每 80ms 重复触发——删一行字、
  /// 连续翻页不用一下一下点。
  final bool repeat;
  final String? tooltip;
  const _Key(this.label, this.onTap, {this.repeat = false, this.tooltip});

  @override
  State<_Key> createState() => _KeyState();
}

class _KeyState extends State<_Key> {
  Timer? _repeatTimer;

  void _startRepeat() {
    _repeatTimer = Timer.periodic(const Duration(milliseconds: 80), (_) {
      widget.onTap();
    });
  }

  void _stopRepeat() {
    _repeatTimer?.cancel();
    _repeatTimer = null;
  }

  @override
  void dispose() {
    _stopRepeat();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return GestureDetector(
      onTap: widget.onTap,
      // 长按进入连发后 onTap 不再触发（同一手势二者取其一），
      // 抬手/取消都走 _stopRepeat 收尾。
      onLongPress: widget.repeat ? _startRepeat : null,
      onLongPressUp: _stopRepeat,
      onLongPressCancel: _stopRepeat,
      child: Container(
        margin: const EdgeInsets.symmetric(horizontal: 3),
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
        decoration: BoxDecoration(
          color: const Color(0xFFf8fbff),
          border: Border.all(color: const Color(0xFFdce6f1)),
          borderRadius: BorderRadius.circular(5),
        ),
        child: Tooltip(
          message: widget.tooltip ?? '',
          child: Text(
            widget.label,
            style: const TextStyle(
              color: Color(0xFF233249),
              fontSize: 12,
              fontFamily: 'monospace',
            ),
          ),
        ),
      ),
    );
  }
}

/// Terminal color theme matching web client
const _kTerminalTheme = TerminalTheme(
  cursor: Color(0xFFf0936b),
  selection: Color(0x44264f78),
  foreground: Color(0xFFe7eaee),
  background: Color(0xFF070809),
  black: Color(0xFF454b54),
  red: Color(0xFFff8a83),
  green: Color(0xFF7fd49a),
  yellow: Color(0xFFe3b341),
  blue: Color(0xFF6aa3ff),
  magenta: Color(0xFFbc8cff),
  cyan: Color(0xFF39c5cf),
  white: Color(0xFFb6bcc6),
  brightBlack: Color(0xFF5b616c),
  brightRed: Color(0xFFffb3ae),
  brightGreen: Color(0xFF56d364),
  brightYellow: Color(0xFFe3b341),
  brightBlue: Color(0xFF6aa3ff),
  brightMagenta: Color(0xFFd2a8ff),
  brightCyan: Color(0xFF56d4dd),
  brightWhite: Color(0xFFf2f4f7),
  searchHitBackground: Color(0xFFe3b341),
  searchHitBackgroundCurrent: Color(0xFF7fd49a),
  searchHitForeground: Color(0xFF070809),
);
