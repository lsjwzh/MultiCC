import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/services/remote_ime_controller.dart';

void main() {
  late RemoteImeController ime;
  late List<String> sent;
  setUp(() {
    sent = [];
    ime = RemoteImeController(
      onText: (text) => sent.add('文字:$text'),
      onBackspace: () => sent.add('退格'),
    )..enabled = true;
  });
  tearDown(() => ime.dispose());
  void edit(String text, {TextRange composing = TextRange.empty}) {
    ime.value = TextEditingValue(
      text: text,
      selection: TextSelection.collapsed(offset: text.length),
      composing: composing,
    );
  }

  const seed = RemoteImeController.sentinel;

  test('拼音候选期间不发送，确认中文只发一次', () {
    edit('${seed}n', composing: const TextRange(start: 1, end: 2));
    edit('${seed}nihao', composing: const TextRange(start: 1, end: 6));
    expect(sent, isEmpty);
    edit('$seed你好');
    expect(sent, ['文字:你好']);
    expect(ime.value, RemoteImeController.emptyValue);
  });
  test('删除预编辑或取消候选不误删远端内容', () {
    edit('${seed}ni', composing: const TextRange(start: 1, end: 3));
    edit('');
    expect(sent, isEmpty);
    edit('${seed}hao', composing: const TextRange(start: 1, end: 4));
    edit(seed);
    expect(sent, isEmpty);
    edit('');
    expect(sent, ['退格']);
  });
  test('空缓冲连续退格每次恰好发送一次', () {
    edit('');
    edit('');
    expect(sent, ['退格', '退格']);
  });
  test('相同文字重复提交不会被去重', () {
    edit('$seed好');
    edit('$seed好');
    expect(sent, ['文字:好', '文字:好']);
  });
  test('输入法整段替换缓冲时不截掉首字，emoji 和全角字符原样保留', () {
    edit('你好👩🏽‍💻（测试）');
    expect(sent, ['文字:你好👩🏽‍💻（测试）']);
  });
  test('回车、空格和粘贴的多行文字沿单一文字入口发送', () {
    edit('$seed\n');
    edit('$seed ');
    edit('$seed第一行\r\n第二行');
    expect(sent, ['文字:\n', '文字: ', '文字:第一行\r\n第二行']);
  });
  test('切页签或关闭后到达的候选提交被丢弃', () {
    edit('${seed}ni', composing: const TextRange(start: 1, end: 3));
    ime.enabled = false;
    edit('$seed你');
    expect(sent, isEmpty);
    ime.enabled = true;
    edit('$seed新');
    expect(sent, ['文字:新']);
  });
  test('选区位置变化不发按键，不删除正文中合法的零宽字符', () {
    ime.selection = const TextSelection.collapsed(offset: 0);
    expect(sent, isEmpty);
    expect(ime.selection, const TextSelection.collapsed(offset: 1));
    edit('${seed}a');
    expect(sent, ['文字:a']);
    sent.clear();
    edit('$seed甲$seed乙');
    expect(sent, ['文字:甲$seed乙']);
  });
}
