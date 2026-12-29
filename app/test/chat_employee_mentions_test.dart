import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/widgets/chat_employee_mentions.dart';

void main() {
  testWidgets('loads on @, filters names and inserts at the cursor', (
    tester,
  ) async {
    final controller = TextEditingController();
    final focus = FocusNode();
    var calls = 0;
    addTearDown(controller.dispose);
    addTearDown(focus.dispose);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Column(
            children: [
              ChatEmployeeMentions(
                controller: controller,
                focusNode: focus,
                loadEmployees: () async {
                  calls++;
                  return [
                    {'name': '程序员', 'avatar': '💻'},
                    {'name': '产品经理'},
                  ];
                },
              ),
              TextField(controller: controller, focusNode: focus),
            ],
          ),
        ),
      ),
    );
    expect(calls, 0);
    await tester.tap(find.byType(TextField));
    await tester.enterText(find.byType(TextField), '请问@程 后面的文字');
    controller.selection = const TextSelection.collapsed(offset: 4);
    await tester.pumpAndSettle();
    expect(calls, 1);
    expect(find.text('程序员'), findsOneWidget);
    expect(find.text('产品经理'), findsNothing);
    await tester.tap(find.text('程序员'));
    await tester.pump();
    expect(controller.text, '请问@程序员  后面的文字');
    expect(controller.selection.baseOffset, 7);
    expect(focus.hasFocus, isTrue);
  });

  testWidgets('duplicate names cannot be inserted', (tester) async {
    final controller = TextEditingController();
    final focus = FocusNode();
    addTearDown(controller.dispose);
    addTearDown(focus.dispose);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Column(
            children: [
              ChatEmployeeMentions(
                controller: controller,
                focusNode: focus,
                loadEmployees: () async => [
                  {'name': '程序员'},
                  {'name': '程序员'},
                ],
              ),
              TextField(controller: controller, focusNode: focus),
            ],
          ),
        ),
      ),
    );
    await tester.tap(find.byType(TextField));
    await tester.enterText(find.byType(TextField), '@程');
    await tester.pumpAndSettle();
    expect(find.text('重名，请先修改员工名称'), findsNWidgets(2));
    final tiles = tester.widgetList<ListTile>(find.byType(ListTile));
    expect(tiles.every((tile) => !tile.enabled && tile.onTap == null), isTrue);
    expect(controller.text, '@程');
  });

  testWidgets('email addresses do not open the employee picker', (
    tester,
  ) async {
    final controller = TextEditingController();
    final focus = FocusNode();
    var calls = 0;
    addTearDown(controller.dispose);
    addTearDown(focus.dispose);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Column(
            children: [
              ChatEmployeeMentions(
                controller: controller,
                focusNode: focus,
                loadEmployees: () async {
                  calls++;
                  return [];
                },
              ),
              TextField(controller: controller, focusNode: focus),
            ],
          ),
        ),
      ),
    );
    await tester.tap(find.byType(TextField));
    await tester.enterText(find.byType(TextField), 'test@example.com');
    await tester.pump();
    expect(calls, 0);
  });

  testWidgets('tapping a candidate works even when TextField unfocuses onTapOutside', (
    tester,
  ) async {
    final controller = TextEditingController();
    final focus = FocusNode();
    addTearDown(controller.dispose);
    addTearDown(focus.dispose);
    await tester.pumpWidget(
      MaterialApp(
        theme: ThemeData(platform: TargetPlatform.iOS),
        home: Scaffold(
          body: Column(
            children: [
              const SizedBox(
                height: 40,
                width: double.infinity,
                child: ColoredBox(
                  key: Key('outside-area'),
                  color: Colors.transparent,
                ),
              ),
              ChatEmployeeMentions(
                controller: controller,
                focusNode: focus,
                loadEmployees: () async => [
                  {'name': '程序员', 'avatar': '💻'},
                  {'name': '产品经理', 'avatar': '📋'},
                ],
              ),
              TextField(
                controller: controller,
                focusNode: focus,
                onTapOutside: (_) => focus.unfocus(),
              ),
            ],
          ),
        ),
      ),
    );

    await tester.tap(find.byType(TextField));
    await tester.enterText(find.byType(TextField), '@');
    await tester.pumpAndSettle();
    expect(find.text('程序员'), findsOneWidget);

    await tester.tap(find.text('程序员'));
    await tester.pump();

    expect(controller.text, '@程序员 ');
    expect(controller.selection.baseOffset, 5);
    expect(focus.hasFocus, isTrue);

    // Tapping truly outside the composer still unfocuses and closes mentions.
    await tester.enterText(find.byType(TextField), '@程序员 @');
    await tester.pumpAndSettle();
    expect(find.text('产品经理'), findsOneWidget);

    await tester.tap(find.byKey(const Key('outside-area')));
    await tester.pump();
    expect(focus.hasFocus, isFalse);
    expect(find.text('产品经理'), findsNothing);
  });

  testWidgets('tapping retry works when TextField unfocuses onTapOutside', (
    tester,
  ) async {
    final controller = TextEditingController();
    final focus = FocusNode();
    var calls = 0;
    addTearDown(controller.dispose);
    addTearDown(focus.dispose);
    await tester.pumpWidget(
      MaterialApp(
        theme: ThemeData(platform: TargetPlatform.iOS),
        home: Scaffold(
          body: Column(
            children: [
              ChatEmployeeMentions(
                controller: controller,
                focusNode: focus,
                loadEmployees: () async {
                  calls++;
                  if (calls == 1) throw Exception('network');
                  return [
                    {'name': '程序员', 'avatar': '💻'},
                  ];
                },
              ),
              TextField(
                controller: controller,
                focusNode: focus,
                onTapOutside: (_) => focus.unfocus(),
              ),
            ],
          ),
        ),
      ),
    );

    await tester.tap(find.byType(TextField));
    await tester.enterText(find.byType(TextField), '@');
    await tester.pumpAndSettle();
    expect(find.text('员工列表加载失败，点击重试'), findsOneWidget);

    await tester.tap(find.text('员工列表加载失败，点击重试'));
    await tester.pumpAndSettle();

    expect(calls, 2);
    expect(find.text('程序员'), findsOneWidget);
    expect(focus.hasFocus, isTrue);
  });
}
