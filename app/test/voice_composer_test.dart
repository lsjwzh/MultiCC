// 语音输入只有一份实现：会话页输入条（InputBar）与目录「快速新建」
// （AirQuickComposer）用的是同一个 [VoiceComposerController]、同一颗
// [VoiceMicButton]、同一块 [VoiceDictationHud]。
//
// 这组用例钉的就是「目录页以会话页为准」：两边同一个流程 —— 点麦克风开始 →
// 出现实时浮层 → 提交 → 文本按同一条规则插进输入框；取消路径也一致。
// 真录音/真 socket 在 widget 测试里没有，走 [VoiceComposerController] 的
// debug 钩子塞假实现。

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/providers/chat_provider.dart';
import 'package:multicc_app/providers/session_manager.dart';
import 'package:multicc_app/services/air_service.dart';
import 'package:multicc_app/services/chat_service.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/services/voice_clip_recorder.dart';
import 'package:multicc_app/services/voice_dictation_service.dart';
import 'package:multicc_app/widgets/air/air_panels.dart';
import 'package:multicc_app/widgets/air/air_task_config.dart';
import 'package:multicc_app/widgets/input_bar.dart';
import 'package:multicc_app/widgets/voice_composer.dart';

/// 假的流式听写：不起 socket、不开麦，测试自己推状态与文本。
class _FakeDictation extends VoiceDictationService {
  // 传一个「永远打不开麦」的 opener，免得基类去建真的 AudioRecorder（测试里没有
  // 平台通道）。于是这个参数不能转成 super 参数。
  // ignore: use_super_parameters
  _FakeDictation({required SettingsService settings})
    : super(settings: settings, micOpener: (_) async => null);

  /// 点麦克风时「能不能开始」。false 触发回退到整段录音。
  bool startResult = true;

  VoiceDictationState _fakeState = VoiceDictationState.idle;
  String finalText = '';
  String partialText = '';
  String refinedText = '';

  @override
  VoiceDictationState get state => _fakeState;

  @override
  bool get isBusy =>
      _fakeState == VoiceDictationState.starting ||
      _fakeState == VoiceDictationState.listening ||
      _fakeState == VoiceDictationState.finalizing;

  @override
  bool get hasText =>
      finalText.trim().isNotEmpty || partialText.trim().isNotEmpty;

  @override
  String get rawFinal => finalText;

  @override
  String get rawPartial => partialText;

  @override
  String get refined => refinedText;

  @override
  String get errorDetail => '';

  @override
  Future<bool> start({String provider = 'auto'}) async {
    if (!startResult) return false;
    _fakeState = VoiceDictationState.listening;
    notifyListeners();
    return true;
  }

  @override
  Future<VoiceDictationResult> commit() async {
    _fakeState = VoiceDictationState.finalizing;
    notifyListeners();
    final raw = finalText.trim();
    final refined = refinedText.trim();
    _fakeState = VoiceDictationState.done;
    notifyListeners();
    return VoiceDictationResult(
      raw: raw,
      refined: refined,
      text: refined.isNotEmpty ? refined : raw,
    );
  }

  @override
  void cancel() {
    _fakeState = VoiceDictationState.idle;
    finalText = '';
    partialText = '';
    notifyListeners();
  }

  @override
  void reportFeedback(VoiceDictationResult result, {String? userFinal}) {}
}

/// 假的整段录音器。
class _FakeClip implements VoiceClipRecording {
  bool recording = false;
  bool startResult = true;
  String sttText = '';

  @override
  bool get isRecording => recording;

  @override
  bool get isTranscribing => false;

  @override
  Future<bool> start() async {
    if (!startResult) return false;
    recording = true;
    return true;
  }

  @override
  Future<String> stopAndTranscribe(SettingsService settings) async {
    recording = false;
    return sttText;
  }

  @override
  Future<void> cancel() async {
    recording = false;
  }

  @override
  void dispose() {}
}

class _ConnectedChatProvider extends ChatProvider {
  _ConnectedChatProvider({required super.settings})
    : super(sessionName: 'voice-test', sessionCwd: '/tmp');

  @override
  ChatConnectionState get connectionState => ChatConnectionState.connected;

  @override
  bool get isStreaming => false;

  @override
  String? sendMessage(
    String text, {
    String? clientMsgId,
    String? voiceRaw,
  }) => 'test-msg';
}

Future<SettingsService> _settings() async {
  SharedPreferences.setMockInitialValues({
    'multicc_host': 'http://127.0.0.1:1',
    'multicc_token': '',
  });
  return SettingsService.getInstance();
}

/// 造一份会话页输入条（带它要的 provider）。
Widget _chatHost({
  required SettingsService settings,
  required SessionManager manager,
  required ChatProvider provider,
}) {
  return MultiProvider(
    providers: [
      ChangeNotifierProvider<SessionManager>.value(value: manager),
      ChangeNotifierProvider<ChatProvider>.value(value: provider),
    ],
    child: const MaterialApp(home: Scaffold(body: InputBar())),
  );
}

/// 造一份目录「快速新建」并展开到整块面板。
Future<void> _pumpDirectory(WidgetTester tester, SettingsService settings) async {
  await tester.pumpWidget(
    MaterialApp(
      home: Scaffold(
        body: Align(
          alignment: Alignment.bottomCenter,
          child: AirQuickComposer(
            settings: settings,
            clis: const ['claude-exp'],
            busy: false,
            docked: true,
            onSubmit:
                ({
                  required String text,
                  required String cli,
                  required AirTaskRuntime runtime,
                  required List<AirRoleBinding> roles,
                  String? assigneeEmployeeId,
                  Map<String, dynamic>? unattended,
                }) async => true,
          ),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
  await tester.tap(find.byKey(const ValueKey('air-quick-input')));
  await tester.pumpAndSettle();
}

Future<void> _drain(WidgetTester tester) async {
  await tester.pump();
  await tester.pump();
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => I18n.init('zh'));

  // 点麦克风前会先问服务端语音能不能用；这组用例只管听写流程，一律答「能」。
  setUp(() {
    VoiceComposerController.debugReadinessProbe = (_) async => {'ready': true};
  });

  tearDown(() {
    VoiceComposerController.debugDictationBuilder = null;
    VoiceComposerController.debugClipBuilder = null;
    VoiceComposerController.debugReadinessProbe = null;
    VoiceComposerController.resetReadinessCache();
    VoiceDictationService.resetSharedResources();
  });

  testWidgets('会话页输入条：点麦克风 → 实时浮层 → 提交，文本按换行接进草稿', (
    tester,
  ) async {
    final settings = await _settings();
    _FakeDictation? fake;
    VoiceComposerController.debugDictationBuilder = (s) =>
        fake = _FakeDictation(settings: s);
    VoiceComposerController.debugClipBuilder = () => _FakeClip();

    final manager = SessionManager(settings: settings);
    final provider = _ConnectedChatProvider(settings: settings);
    await tester.pumpWidget(
      _chatHost(settings: settings, manager: manager, provider: provider),
    );
    await tester.pump();

    expect(find.byType(VoiceMicButton), findsOneWidget);

    await tester.enterText(
      find.byKey(const Key('chat-message-input')),
      '写一句：',
    );
    await tester.pump();

    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);

    expect(fake, isNotNull);
    expect(find.byType(VoiceDictationHud), findsOneWidget);
    expect(find.text(t('voiceListening')), findsOneWidget);

    fake!.finalText = '你好世界';
    fake!.notifyListeners();
    await _drain(tester);
    expect(find.text('你好世界'), findsOneWidget);

    fake!.refinedText = '你好，世界！';
    await tester.tap(find.text(t('voiceSubmit')));
    await _drain(tester);

    expect(find.textContaining(t('aiRefine')), findsOneWidget);
    expect(
      tester
          .widget<TextField>(find.byKey(const Key('chat-message-input')))
          .controller!
          .text,
      '写一句：\n你好，世界！',
    );

    await tester.pumpWidget(const SizedBox.shrink());
    provider.dispose();
    manager.dispose();
  });

  testWidgets('目录快速新建：点麦克风 → 实时浮层 → 提交，规则与会话页逐字节相同', (
    tester,
  ) async {
    final settings = await _settings();
    _FakeDictation? fake;
    VoiceComposerController.debugDictationBuilder = (s) =>
        fake = _FakeDictation(settings: s);
    VoiceComposerController.debugClipBuilder = () => _FakeClip();

    await _pumpDirectory(tester, settings);

    // 同一颗按钮、同一块浮层组件 —— 目录页不再是自己那套。
    expect(find.byType(VoiceMicButton), findsOneWidget);
    expect(find.byType(VoiceDictationHud), findsNothing);

    await tester.enterText(find.byType(TextField), '写一句：');
    await tester.pump();

    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);

    expect(fake, isNotNull);
    expect(find.byType(VoiceDictationHud), findsOneWidget);
    expect(find.text(t('voiceListening')), findsOneWidget);

    fake!.finalText = '你好世界';
    fake!.notifyListeners();
    await _drain(tester);
    expect(find.text('你好世界'), findsOneWidget);

    await tester.tap(find.text(t('voiceSubmit')));
    await _drain(tester);

    expect(find.text(t('voiceRefineFallback')), findsOneWidget);
    expect(
      tester.widget<TextField>(find.byType(TextField)).controller!.text,
      '写一句：\n你好世界',
    );
  });

  testWidgets('取消路径：两边都是浮层消失、草稿原封不动', (tester) async {
    final settings = await _settings();
    _FakeDictation? fake;
    VoiceComposerController.debugDictationBuilder = (s) =>
        fake = _FakeDictation(settings: s);
    VoiceComposerController.debugClipBuilder = () => _FakeClip();

    await _pumpDirectory(tester, settings);
    await tester.enterText(find.byType(TextField), '别动我');
    await tester.pump();
    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);
    fake!.partialText = '半句';
    fake!.notifyListeners();
    await _drain(tester);
    expect(find.byType(VoiceDictationHud), findsOneWidget);

    await tester.tap(find.text(t('cancel')));
    await _drain(tester);

    expect(find.byType(VoiceDictationHud), findsNothing);
    expect(
      tester.widget<TextField>(find.byType(TextField)).controller!.text,
      '别动我',
    );
  });

  testWidgets('流式听写起不来时，目录页也回退到整段录音（与会话页同一条退路）', (
    tester,
  ) async {
    final settings = await _settings();
    VoiceComposerController.debugDictationBuilder = (s) =>
        _FakeDictation(settings: s)..startResult = false;
    final clip = _FakeClip()..sttText = '整段识别结果';
    VoiceComposerController.debugClipBuilder = () => clip;

    await _pumpDirectory(tester, settings);
    // 先写点草稿：贴底面板「空草稿失焦就收回一条」，有字才不会中途收起。
    await tester.enterText(find.byType(TextField), '草稿：');
    await tester.pump();

    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);

    // 失败后麦克风关闭，只有明确选择整段录音才重开。
    expect(find.byType(VoiceDictationHud), findsNothing);
    expect(clip.recording, isFalse);
    expect(find.text(t('voiceStreamStopped')), findsOneWidget);
    await tester.pumpAndSettle();
    await tester.tap(find.text(t('voiceRecordClip')));
    await _drain(tester);
    expect(clip.recording, isTrue);

    // 再点一下收尾 → 弹出原文面板 → 用原文填进草稿（空格相接，同会话页退路）。
    await tester.pumpAndSettle();
    await tester.tap(find.byType(VoiceMicButton));
    await tester.pumpAndSettle();

    expect(find.text(t('voiceRecognition')), findsNothing); // 提示里带 🎤 前缀
    expect(find.textContaining(t('voiceRecognition')), findsOneWidget);
    await tester.tap(find.text(t('useOriginalText')));
    await tester.pumpAndSettle();

    // 空格相接（会话页退路那条规则），不是流式听写那条换行规则。
    expect(
      tester.widget<TextField>(find.byType(TextField)).controller!.text,
      '草稿： 整段识别结果',
    );
  });

  testWidgets('debugReadinessProbe 绕过全局就绪缓存，保证不同控制器间测试隔离', (
    tester,
  ) async {
    final settings = await _settings();
    var probes = 0;
    VoiceComposerController.debugDictationBuilder = (s) =>
        _FakeDictation(settings: s);
    VoiceComposerController.debugClipBuilder = () => _FakeClip();
    VoiceComposerController.debugReadinessProbe = (_) async {
      probes++;
      return {'ready': true};
    };

    final targetA = TextEditingController();
    final ctrlA = VoiceComposerController(settings: settings, target: targetA);
    final targetB = TextEditingController();
    final ctrlB = VoiceComposerController(settings: settings, target: targetB);
    addTearDown(() {
      ctrlA.dispose();
      ctrlB.dispose();
      targetA.dispose();
      targetB.dispose();
    });

    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Builder(
            builder: (ctx) => Column(
              children: [
                TextButton(
                  onPressed: () => ctrlA.toggleMic(ctx),
                  child: const Text('a'),
                ),
                TextButton(
                  onPressed: () => ctrlB.toggleMic(ctx),
                  child: const Text('b'),
                ),
              ],
            ),
          ),
        ),
      ),
    );

    await tester.tap(find.text('a'));
    await _drain(tester);
    expect(probes, 1);

    // 同一控制器二次进入走实例缓存；新建控制器在 debugReadinessProbe 下仍会重新探测。
    await tester.tap(find.text('b'));
    await _drain(tester);
    expect(probes, 2);
  });

  testWidgets('VoiceComposerController 懒初始化整段录音器：构造与正常听写不建 _clip，仅回退时才建', (
    tester,
  ) async {
    final settings = await _settings();
    var clipBuilds = 0;
    final clip = _FakeClip()..sttText = '回退转写';
    VoiceComposerController.debugClipBuilder = () {
      clipBuilds++;
      return clip;
    };

    // 1) 正常流式听写路径：构造 → 开始听写 → 提交，全程不触发 _clip 构造。
    final okFake = _FakeDictation(settings: settings);
    final target1 = TextEditingController();
    final ctrl1 = VoiceComposerController(
      settings: settings,
      target: target1,
      buildDictation: (_) => okFake,
    );
    addTearDown(() {
      ctrl1.dispose();
      target1.dispose();
    });
    expect(clipBuilds, 0);
    expect(ctrl1.hasInitializedClip, isFalse);

    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Builder(
            builder: (ctx) => TextButton(
              onPressed: () => ctrl1.toggleMic(ctx),
              child: const Text('ok-mic'),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('ok-mic'));
    await _drain(tester);
    okFake.finalText = '流式成功';
    await tester.tap(find.text('ok-mic'));
    await _drain(tester);
    expect(target1.text, '流式成功');
    expect(clipBuilds, 0);
    expect(ctrl1.hasInitializedClip, isFalse);

    // 2) 回退路径：只在主动选择整段录音后懒建 _clip。
    final failFake = _FakeDictation(settings: settings)..startResult = false;
    final target2 = TextEditingController();
    final ctrl2 = VoiceComposerController(
      settings: settings,
      target: target2,
      buildDictation: (_) => failFake,
    );
    addTearDown(() {
      ctrl2.dispose();
      target2.dispose();
    });
    expect(clipBuilds, 0);
    expect(ctrl2.hasInitializedClip, isFalse);

    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Builder(
            builder: (ctx) => TextButton(
              onPressed: () => ctrl2.toggleMic(ctx),
              child: const Text('fallback-mic'),
            ),
          ),
        ),
      ),
    );
    await tester.tap(find.text('fallback-mic'));
    await _drain(tester);
    expect(clipBuilds, 0);
    expect(ctrl2.isRecording, isFalse);
    await tester.pumpAndSettle();
    await tester.tap(find.text(t('voiceRecordClip')));
    await _drain(tester);
    expect(clipBuilds, 1);
    expect(ctrl2.hasInitializedClip, isTrue);
    expect(ctrl2.isRecording, isTrue);
  });
}
