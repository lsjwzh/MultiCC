import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/providers/chat_provider.dart';
import 'package:multicc_app/screens/chat_screen.dart';
import 'package:multicc_app/services/settings_service.dart';
import 'package:multicc_app/widgets/chat_composer_fold.dart';
import 'package:multicc_app/widgets/chat_loading_view.dart';
import 'package:multicc_app/widgets/message_bubble.dart';
import 'package:provider/provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

class _Transcript extends ChatProvider {
  _Transcript(SettingsService settings)
    : super(settings: settings, sessionName: 'reading', sessionCwd: '/tmp');

  @override
  final List<ChatMessage> messages = [];

  void append(int count) {
    for (var i = 0; i < count; i++) {
      final index = messages.length;
      // An estimate made from the first viewport misses the tall rows later.
      final lines = index < 12 ? 1 : 1 + index % 11;
      messages.add(
        ChatMessage(
          id: 'row-$index',
          role: MessageRole.user,
          content: List.filled(lines, 'Message $index').join('\n'),
          timestamp: DateTime.utc(2026, 1, 1).add(Duration(seconds: index)),
        ),
      );
    }
    notifyListeners();
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => I18n.init('zh'));

  late _Transcript transcript;
  late ChatComposerScrollController controller;
  late ValueNotifier<double> height;
  late int historyRequests;
  setUp(() async {
    SharedPreferences.setMockInitialValues({
      'multicc_host': 'http://127.0.0.1:1',
      'multicc_token': '',
    });
    transcript = _Transcript(await SettingsService.getInstance());
    height = ValueNotifier(380);
    controller = ChatComposerScrollController();
    historyRequests = 0;
  });
  tearDown(() {
    transcript.dispose();
    height.dispose();
    controller.dispose();
  });

  Widget screen({
    String? highlightId,
    GlobalKey? focusKey,
    bool focusPending = false,
  }) => ChangeNotifierProvider<ChatProvider>.value(
    value: transcript,
    child: MaterialApp(
      home: Scaffold(
        body: ValueListenableBuilder<double>(
          valueListenable: height,
          builder: (_, size, _) => SizedBox(
            height: size,
            child: ChatMessageList(
              scrollCtrl: controller,
              highlightId: highlightId,
              focusKey: focusKey,
              focusPending: focusPending,
              loadOlder: () async {
                historyRequests++;
                return 0;
              },
            ),
          ),
        ),
      ),
    ),
  );

  Future<void> frames(WidgetTester tester, [int n = 24]) async {
    for (var frame = 0; frame < n; frame++) {
      await tester.pump(const Duration(milliseconds: 16));
    }
  }

  Finder bubble(String id) => find.byWidgetPredicate(
    (widget) => widget is MessageBubble && widget.message.id == id,
  );

  void expectLatest(WidgetTester tester) {
    final last = bubble(transcript.messages.last.id!);
    expect(last, findsOneWidget);
    expect(
      controller.position.pixels,
      closeTo(controller.position.maxScrollExtent, 0.5),
    );
    final visible = tester.getRect(find.byType(ChatMessageList));
    expect(
      tester.getRect(last).bottom,
      inInclusiveRange(visible.top + 1, visible.bottom),
    );
    expect(transcript.userPinnedAway, isFalse);
    expect(historyRequests, 0);
  }

  testWidgets(
    'cold and cached opens show the actual last variable-height row',
    (tester) async {
      await tester.pumpWidget(screen());
      expect(find.byType(ChatLoadingView), findsOneWidget);
      expect(controller.hasClients, isFalse);
      transcript.append(95);
      await frames(tester);
      expectLatest(tester);

      await tester.drag(find.byType(ListView), const Offset(0, 225));
      await frames(tester);
      expect(transcript.userPinnedAway, isTrue);
      await tester.pumpWidget(const SizedBox.shrink());
      controller.dispose();
      controller = ChatComposerScrollController();
      await tester.pumpWidget(screen());
      await frames(tester);
      expectLatest(tester);
    },
  );

  testWidgets('layout and driven changes keep following; a reader stays put', (
    tester,
  ) async {
    transcript.append(100);
    await tester.pumpWidget(screen());
    await frames(tester);
    for (final size in [280.0, 190.0, 420.0, 240.0]) {
      height.value = size;
      await frames(tester, 4);
    }
    tester.platformDispatcher.textScaleFactorTestValue = 1.3;
    addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
    await frames(tester);
    expectLatest(tester);
    // A non-user scroll event at the history edge must never request a page.
    controller.jumpTo(0);
    await frames(tester);
    expectLatest(tester);

    await tester.drag(find.byType(ListView), const Offset(0, 310));
    await frames(tester);
    final reading = controller.offset;
    expect(transcript.userPinnedAway, isTrue);
    height.value = 185;
    transcript.append(5);
    await frames(tester);
    expect(controller.offset, closeTo(reading, 0.5));
    expect(historyRequests, 0);
    controller.jumpTo(28);
    await frames(tester, 2);
    expect(historyRequests, 0);
    // The lazy list re-estimates the leading rows after the long jump.
    // Drag from the position it actually laid out through the history edge.
    await tester.drag(
      find.byType(ListView),
      Offset(0, controller.position.extentBefore + 80),
    );
    await frames(tester);
    expect(historyRequests, greaterThan(0));
  });

  testWidgets(
    'an offscreen focus stays at its reading position after the highlight',
    (tester) async {
      transcript.append(100);
      final key = GlobalKey();
      await tester.pumpWidget(screen(focusPending: true));
      await tester.pumpWidget(screen(highlightId: 'row-42', focusKey: key));
      await frames(tester);
      final visible = tester.getRect(find.byType(ChatMessageList));
      expect(
        tester.getRect(bubble('row-42')).top,
        inInclusiveRange(visible.top, visible.bottom),
      );
      final reading = controller.offset;
      await tester.pumpWidget(screen());
      transcript.append(2);
      await frames(tester);
      expect(controller.offset, closeTo(reading, 0.5));
      expect(historyRequests, 0);
    },
  );
}
