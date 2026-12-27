import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:xterm/xterm.dart';

import 'package:multicc_app/screens/terminal_screen.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/voice_composer.dart';

// 手机上「终端能不能用」的底线是键盘条里有没有回车和退格：软键盘的退格靠
// TerminalView 的 deleteDetection（terminal_screen 里已开），回车键则依输入法
// 而定。这两颗实体键必须在，且必须发出正确的字节。
//
// 之外的三件套（Termux/Blink 的移动端惯例）也在这里钉死：
// 粘滞 Ctrl（点亮后下一个字母自动 ^X）、长按连发（⌫/方向/PgUp 按住重复）、
// PgUp/PgDn（claude TUI 翻长输出）。
void main() {
  testWidgets('TerminalKeyBar has backspace and enter, and they emit the right bytes',
      (tester) async {
    final terminal = Terminal();
    final sent = <String>[];
    terminal.onOutput = sent.add;

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(body: TerminalKeyBar(terminal: terminal)),
    ));

    // 在最左，不用横滚就能看到。
    final row = tester.widget<SingleChildScrollView>(
        find.byType(SingleChildScrollView));
    expect(row.scrollDirection, Axis.horizontal, reason: 'key bar stays a single row');

    await tester.tap(find.text('⌫'));
    await tester.pump();
    await tester.tap(find.text('Enter'));
    await tester.pump();

    expect(sent.join(''), contains('\x7f'), reason: '⌫ sends DEL');
    expect(sent.join(''), contains('\r'), reason: 'Enter sends CR');
  });

  testWidgets('paste action is exposed next to the mobile terminal keys',
      (tester) async {
    final terminal = Terminal();
    var pasted = 0;

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: TerminalKeyBar(
          terminal: terminal,
          onPaste: () => pasted++,
        ),
      ),
    ));

    expect(find.text('粘贴'), findsOneWidget);
    await tester.tap(find.text('粘贴'));
    await tester.pump();
    expect(pasted, 1);
  });

  testWidgets('PgUp/PgDn keys emit the scroll escape sequences',
      (tester) async {
    final terminal = Terminal();
    final sent = <String>[];
    terminal.onOutput = sent.add;

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(body: TerminalKeyBar(terminal: terminal)),
    ));

    await tester.tap(find.text('PgUp'));
    await tester.pump();
    await tester.tap(find.text('PgDn'));
    await tester.pump();

    expect(sent.join(''), contains('\x1b[5~'), reason: 'PgUp sends CSI 5~');
    expect(sent.join(''), contains('\x1b[6~'), reason: 'PgDn sends CSI 6~');
  });

  testWidgets('sticky Ctrl: next letter becomes Ctrl+letter, once',
      (tester) async {
    final terminal = StickyCtrlTerminal();
    final sent = <String>[];
    terminal.onOutput = sent.add;

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: TerminalKeyBar(terminal: terminal, ctrlArmed: terminal.ctrlArmed),
      ),
    ));

    // 点亮 Ctrl。
    await tester.tap(find.text('Ctrl'));
    await tester.pump();
    expect(terminal.ctrlArmed.value, isTrue, reason: 'tapping Ctrl arms it');

    // 软键盘字母在 xterm 里走 keyInput(keyX)（terminal_view._onInsert 先按
    // hardware key 试），armed 时应变成 ^X。
    terminal.keyInput(TerminalKey.keyU);
    expect(sent.join(''), contains('\x15'), reason: 'armed Ctrl + u = ^U');
    expect(terminal.ctrlArmed.value, isFalse, reason: 'sticky is one-shot');

    // 消耗掉之后字母回到原样。
    sent.clear();
    terminal.keyInput(TerminalKey.keyU);
    expect(sent.join(''), isNot(contains('\x15')), reason: 'next u is a plain u');

    // 再点一次 Ctrl 可取消，不产生输出。
    await tester.tap(find.text('Ctrl'));
    await tester.pump();
    await tester.tap(find.text('Ctrl'));
    await tester.pump();
    expect(terminal.ctrlArmed.value, isFalse, reason: 'double-tap disarms');

    // textInput 兜底路径（IME 直落文本）：armed 时单个字母也转 ^X。
    sent.clear();
    terminal.ctrlArmed.value = true;
    terminal.textInput('c');
    expect(sent.join(''), contains('\x03'), reason: 'textInput path maps c to ^C');
    expect(terminal.ctrlArmed.value, isFalse);

    // 中文整串提交不 consumed：原样发送、粘滞不误伤。
    sent.clear();
    terminal.ctrlArmed.value = true;
    terminal.textInput('你好');
    expect(sent.join(''), '你好');
    expect(terminal.ctrlArmed.value, isTrue, reason: 'multi-char text keeps armed');
    terminal.ctrlArmed.value = false;
  });

  testWidgets('long-press on ⌫ repeats the delete byte',
      (tester) async {
    final terminal = Terminal();
    final sent = <String>[];
    terminal.onOutput = sent.add;

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(body: TerminalKeyBar(terminal: terminal)),
    ));

    final gesture = await tester.startGesture(tester.getCenter(find.text('⌫')));
    await tester.pump(const Duration(milliseconds: 700)); // 过长按阈值
    await tester.pump(const Duration(milliseconds: 400)); // 连发 ~5 次
    await gesture.up();
    await tester.pump();

    final delCount = '\x7f'.allMatches(sent.join('')).length;
    expect(delCount, greaterThanOrEqualTo(3),
        reason: 'holding ⌫ fires repeatedly (got $delCount)');

    // 抬手后必须停。
    await tester.pump(const Duration(milliseconds: 300));
    final after = '\x7f'.allMatches(sent.join('')).length;
    expect(after, delCount, reason: 'repeat stops on release');
  });

  testWidgets('gesture pad: swipe emits arrow keys per 26px step',
      (tester) async {
    final terminal = Terminal();
    final sent = <String>[];
    terminal.onOutput = sent.add;

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(body: TerminalGesturePad(terminal: terminal)),
    ));

    final gesture =
        await tester.startGesture(tester.getCenter(find.byType(TerminalGesturePad)));
    // 上滑 62px：两颗 ↑（26px 一颗），余量 10px 不发。
    await gesture.moveBy(const Offset(0, -62));
    await tester.pump();
    // 右滑 40px：一颗 →。
    await gesture.moveBy(const Offset(40, 0));
    await tester.pump();
    await gesture.up();
    await tester.pump();

    final out = sent.join('');
    final ups = '\x1b[A'.allMatches(out).length;
    final rights = '\x1b[C'.allMatches(out).length;
    expect(ups, 2, reason: '62px up = two ↑ steps (got $ups in ${out.codeUnits})');
    expect(rights, 1, reason: '40px right = one → step');

    // 抬手清零：再来一段滑动，上一段的余量不掺和。
    sent.clear();
    final g2 =
        await tester.startGesture(tester.getCenter(find.byType(TerminalGesturePad)));
    await g2.moveBy(const Offset(0, -15)); // < 一步，但接上旧余量 10px 也该是 0 颗
    await tester.pump();
    await g2.up();
    expect('\x1b[A'.allMatches(sent.join('')).length, 0,
        reason: 'residual distance is dropped on release');
  });

  testWidgets('custom macro keys render, fire onMacro, and ＋ shows the entry',
      (tester) async {
    final terminal = Terminal();
    const macro = TerminalMacro(label: 'gs', text: 'git status');
    final tapped = <TerminalMacro>[];
    var edits = 0;

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: TerminalKeyBar(
          terminal: terminal,
          macros: const [macro],
          onMacro: tapped.add,
          onEditMacros: () => edits++,
        ),
      ),
    ));

    // 固定键一排摆满 800 宽的测试视口，宏键在横滚区里得先滚进来才点得到。
    await tester.ensureVisible(find.text('gs'));
    await tester.pump();
    await tester.tap(find.text('gs'));
    await tester.pump();
    expect(tapped, const [macro], reason: 'macro tap reports the whole macro');

    await tester.ensureVisible(find.text('＋'));
    await tester.pump();
    await tester.tap(find.text('＋'));
    await tester.pump();
    expect(edits, 1, reason: '＋ opens the macro manager');
  });

  testWidgets('custom macros round-trip through SettingsService',
      (tester) async {
    SharedPreferences.setMockInitialValues({});
    final settings = await SettingsService.getInstance();

    expect(settings.readTerminalMacros(), const [],
        reason: 'no macros by default');

    const macros = [
      TerminalMacro(label: 'gs', text: 'git status'),
      TerminalMacro(label: 'll', text: 'ls -la', sendEnter: false),
    ];
    await settings.saveTerminalMacros(macros);
    expect(settings.readTerminalMacros(), macros,
        reason: 'macros survive a save/load round-trip');

    // 坏条目在解析层被丢弃（整份坏 JSON 走 readTerminalMacros 的同一条
    // try/catch；单例已握住旧缓存，这里就不换仓重放了）。
    expect(TerminalMacro.fromJson('nope'), isNull);
    expect(TerminalMacro.fromJson({'label': '', 'text': 'x'}), isNull);
    expect(TerminalMacro.fromJson({'label': 'a', 'text': 'b', 'enter': false})?.sendEnter,
        isFalse);
    expect(
        TerminalMacro.fromJson({'label': 'a', 'text': 'b'})?.sendEnter, isTrue,
        reason: 'missing enter flag defaults to true');
  });

  testWidgets('TerminalKeyBar shows the mic key only when a voice controller is passed',
      (tester) async {
    SharedPreferences.setMockInitialValues({});
    final settings = await SettingsService.getInstance();
    final voice = VoiceComposerController(
      settings: settings,
      target: TextEditingController(),
    );
    addTearDown(voice.dispose);
    final terminal = Terminal();

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(body: TerminalKeyBar(terminal: terminal)),
    ));
    expect(find.byIcon(Icons.mic_rounded), findsNothing);

    await tester.pumpWidget(MaterialApp(
      home: Scaffold(body: TerminalKeyBar(terminal: terminal, voice: voice)),
    ));
    expect(find.byIcon(Icons.mic_rounded), findsOneWidget);
  });
}
