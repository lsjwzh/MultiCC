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
import 'package:multicc_app/widgets/air/air_panels.dart';
import 'package:multicc_app/widgets/air/air_task_config.dart';
import 'package:multicc_app/widgets/input_bar.dart';
import 'package:multicc_app/widgets/voice_composer.dart';

class _FakeClip implements VoiceClipRecording {
  bool recording = false;
  String sttText = '';

  @override
  bool get isRecording => recording;
  @override
  bool get isTranscribing => false;
  @override
  Future<bool> start() async => recording = true;
  @override
  Future<String> stopAndTranscribe(SettingsService settings) async {
    recording = false;
    return sttText;
  }
  @override
  Future<void> cancel() async => recording = false;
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
  String? sendMessage(String text, {String? clientMsgId, String? voiceRaw}) =>
      'test-msg';
}

Future<SettingsService> _settings() async {
  SharedPreferences.setMockInitialValues({
    'multicc_host': 'http://127.0.0.1:1',
    'multicc_token': '',
  });
  return SettingsService.getInstance();
}

Future<void> _drain(WidgetTester tester) async {
  await tester.pump();
  await tester.pump();
}

Future<void> _pumpDirectory(WidgetTester tester, SettingsService settings) async {
  await tester.pumpWidget(
    MaterialApp(
      home: Scaffold(
        body: AirQuickComposer(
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
  );
  await tester.pumpAndSettle();
  await tester.tap(find.byKey(const ValueKey('air-quick-input')));
  await tester.pumpAndSettle();
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => I18n.init('zh'));
  setUp(() {
    VoiceComposerController.debugReadinessProbe = (_) async => {'ready': true};
  });
  tearDown(() {
    VoiceComposerController.debugClipBuilder = null;
    VoiceComposerController.debugReadinessProbe = null;
    VoiceComposerController.resetReadinessCache();
  });

  testWidgets('聊天输入栏录完后可转文字放入草稿', (tester) async {
    final settings = await _settings();
    final clip = _FakeClip()..sttText = '你好世界';
    VoiceComposerController.debugClipBuilder = () => clip;
    final manager = SessionManager(settings: settings);
    final provider = _ConnectedChatProvider(settings: settings);
    await tester.pumpWidget(
      MultiProvider(
        providers: [
          ChangeNotifierProvider<SessionManager>.value(value: manager),
          ChangeNotifierProvider<ChatProvider>.value(value: provider),
        ],
        child: const MaterialApp(home: Scaffold(body: InputBar())),
      ),
    );
    await tester.enterText(find.byKey(const Key('chat-message-input')), '写一句：');
    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);
    expect(find.text(t('voiceListening')), findsOneWidget);
    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);
    await tester.tap(find.text(t('useOriginalText')));
    await _drain(tester);
    expect(
      tester.widget<TextField>(find.byKey(const Key('chat-message-input'))).controller!.text,
      '写一句：\n你好世界',
    );
    provider.dispose();
    manager.dispose();
  });

  testWidgets('目录输入栏录完后可转文字放入草稿', (tester) async {
    final settings = await _settings();
    final clip = _FakeClip()..sttText = '你好世界';
    VoiceComposerController.debugClipBuilder = () => clip;
    await _pumpDirectory(tester, settings);
    await tester.enterText(find.byType(TextField), '写一句：');
    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);
    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);
    await tester.tap(find.text(t('useOriginalText')));
    await _drain(tester);
    expect(find.byType(VoiceDictationHud), findsNothing);
  });

  testWidgets('录音中取消不会修改草稿', (tester) async {
    final settings = await _settings();
    final clip = _FakeClip();
    VoiceComposerController.debugClipBuilder = () => clip;
    await _pumpDirectory(tester, settings);
    await tester.enterText(find.byType(TextField), '别动我');
    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);
    await tester.tap(find.text(t('cancel')));
    await _drain(tester);
    expect(clip.recording, isFalse);
    expect(find.byType(VoiceDictationHud), findsNothing);
  });

  testWidgets('直接发送动作调用宿主回调', (tester) async {
    final settings = await _settings();
    final clip = _FakeClip()..sttText = '直接发送';
    var sent = false;
    final target = TextEditingController();
    final controller = VoiceComposerController(
      settings: settings,
      target: target,
      buildClip: () => clip,
      onSend: () => sent = true,
    );
    addTearDown(() {
      controller.dispose();
      target.dispose();
    });
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Column(
            children: [
              VoiceMicButton(controller: controller),
              VoiceDictationHud(controller: controller),
            ],
          ),
        ),
      ),
    );
    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);
    await tester.tap(find.byType(VoiceMicButton));
    await _drain(tester);
    await tester.tap(find.text(t('voiceSubmit')));
    await _drain(tester);
    expect(sent, isTrue);
    expect(target.text, '直接发送');
  });
}
