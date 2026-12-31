import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:multicc_app/i18n.dart';
import 'package:multicc_app/services/air_service.dart';
import 'package:multicc_app/widgets/air/air_panels.dart';
import 'package:multicc_app/widgets/air/air_task_status.dart';

AirTask task(
  String id, {
  String status = 'active',
  String? runState,
  int updatedAt = 0,
}) => AirTask(
  id: id,
  dirId: 'd',
  title: id,
  status: status,
  recordType: '',
  updatedAt: updatedAt,
  readOnly: false,
  runState: runState,
);

void main() {
  // 统计格的「等我处理」标签来自词典（airNeedsMeFilter）。
  setUpAll(() => I18n.init('zh'));

  final now = DateTime.now();
  final midnight = DateTime(now.year, now.month, now.day);
  final today = midnight.millisecondsSinceEpoch + 1;
  final tasks = [
    task('running', runState: 'running'),
    task('waiting', runState: 'waiting'),
    task('error', runState: 'error'),
    task('success', runState: 'succeeded', updatedAt: today + 1),
    task('legacy', status: 'done', runState: 'succeeded', updatedAt: today),
    task('archived', status: 'archived', runState: 'running'),
  ];

  test(
    'shared filters distinguish execution success from completion today',
    () {
      for (final filter in [
        AirDirectoryTaskFilter.running,
        AirDirectoryTaskFilter.waiting,
        AirDirectoryTaskFilter.error,
        AirDirectoryTaskFilter.succeeded,
      ]) {
        expect(tasks.where(filter.matches).length, 1, reason: filter.name);
      }
      expect(tasks.where(AirDirectoryTaskFilter.today.matches).length, 2);
      expect(tasks.where(AirDirectoryTaskFilter.all.matches).length, 6);
      expect(tasks.where(AirDirectoryTaskFilter.open.matches).length, 4);
      expect(tasks.where(AirDirectoryTaskFilter.archived.matches).length, 1);
      // 「等我处理」和目录统计格同源：等待 + 出错，归档的不算。
      expect(tasks.where(AirDirectoryTaskFilter.needsMe.matches).length, 2);
      // 「待办」只收手动标记；这批任务一条都没标。
      expect(tasks.where(AirDirectoryTaskFilter.todo.matches), isEmpty);
    },
  );

  test('被忽略的异常：不在等我处理里，但仍在异常口径里', () {
    final ignoredError = AirTask(
      id: 'ignored-error',
      dirId: 'd',
      title: 'ignored-error',
      status: 'active',
      recordType: '',
      updatedAt: 0,
      readOnly: false,
      runState: 'error',
      todoIgnored: true,
    );
    expect(AirDirectoryTaskFilter.needsMe.matches(ignoredError), isFalse);
    expect(AirDirectoryTaskFilter.error.matches(ignoredError), isTrue);
    expect(
      [ignoredError].where(AirDirectoryTaskFilter.needsMe.matches),
      isEmpty,
    );
    expect(
      [ignoredError].where(AirDirectoryTaskFilter.error.matches).length,
      1,
    );
  });

  test(
    'done-today uses local midnight for succeeded and legacy done tasks',
    () {
      final fixedNow = DateTime(2026, 10, 10, 12);
      final fixedMidnight = DateTime(2026, 10, 10).millisecondsSinceEpoch;
      expect(
        airTaskDoneToday(
          task('fresh', runState: 'succeeded', updatedAt: fixedMidnight),
          fixedNow,
        ),
        isTrue,
      );
      expect(
        airTaskDoneToday(
          task('done', status: 'done', updatedAt: fixedMidnight),
          fixedNow,
        ),
        isTrue,
      );
      expect(
        airTaskDoneToday(
          task('old', runState: 'succeeded', updatedAt: fixedMidnight - 1),
          fixedNow,
        ),
        isFalse,
      );
    },
  );

  for (final width in [320.0, 430.0, 1280.0]) {
    testWidgets('five counters are clickable without overflow at $width px', (
      tester,
    ) async {
      tester.view.physicalSize = Size(width, 932);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      AirDirectoryTaskFilter? selected;
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: AirDirectoryStats(
              tasks: tasks,
              worktreeCount: 2,
              onFilter: (f) => selected = f,
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
      for (final filter in [
        AirDirectoryTaskFilter.running,
        AirDirectoryTaskFilter.needsMe,
        AirDirectoryTaskFilter.error,
        AirDirectoryTaskFilter.today,
        AirDirectoryTaskFilter.all,
      ]) {
        await tester.tap(find.byKey(ValueKey('air-stat-${filter.name}')));
        expect(selected, filter);
      }
      for (final label in ['进行中', '等我处理', '异常', '今日完成', '全部']) {
        expect(find.text(label), findsOneWidget);
      }
      // 进行中 1 · 等我处理 2 · 异常 1 · 今日完成 2 · 全部 6
      expect(find.text('1'), findsNWidgets(2));
      expect(find.text('2'), findsNWidgets(2));
      expect(find.text('6'), findsOneWidget);
      expect(find.text('今天跑完的任务'), findsOneWidget);
      expect(find.text('1 个已归档 · 2 个 WT'), findsOneWidget);
      expect(find.text('已完成'), findsNothing);
      expect(find.text('计划任务'), findsNothing);
      expect(tester.takeException(), isNull);
    });
  }

  testWidgets('手机宽度：五格并成一条横条，不再占三行', (tester) async {
    // 390px 的屏上「2 + 2 + 1」三行卡要 294px，比任务表头还高，进目录页第一屏
    // 一条任务都露不出来。五格并排，整块（连下面那行说明）不到 70px。
    tester.view.physicalSize = const Size(390, 932);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(body: AirDirectoryStats(tasks: tasks, worktreeCount: 2)),
      ),
    );
    await tester.pumpAndSettle();
    final names = ['running', 'needsMe', 'error', 'today', 'all'];
    final rects = {
      for (final name in names)
        name: tester.getRect(find.byKey(ValueKey('air-stat-$name'))),
    };
    // 同一行：顶边、底边都对齐。
    expect(rects.values.map((r) => r.top).toSet(), hasLength(1));
    expect(rects.values.map((r) => r.bottom).toSet(), hasLength(1));
    // 横着排满：格与格之间只隔 1px 竖线，不重叠、不留缝。
    for (var i = 1; i < names.length; i++) {
      expect(rects[names[i]]!.left, rects[names[i - 1]]!.right + 1);
    }
    // 两端只让出横条自己的 1px 边框。
    expect(rects['running']!.left, 1);
    expect(rects['all']!.right, 389);
    // 整块（横条 + 下面那行说明）不到 70px。
    expect(tester.getSize(find.byType(AirDirectoryStats)).height, lessThan(70));
    // 两句说明挪到横条下面那一行小字，字没丢。
    expect(find.text('今天跑完的任务'), findsOneWidget);
    expect(find.text('1 个已归档 · 2 个 WT'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('目录统计格：等我处理数字 = airTaskNeedsMe；被忽略的异常只退出汇总', (tester) async {
    final waiting = task('waiting', runState: 'waiting');
    final ignoredError = AirTask(
      id: 'ignored-error',
      dirId: 'd',
      title: 'ignored-error',
      status: 'active',
      recordType: '',
      updatedAt: 0,
      readOnly: false,
      runState: 'error',
      todoIgnored: true,
    );
    final rows = [waiting, ignoredError];
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(body: AirDirectoryStats(tasks: rows)),
      ),
    );
    await tester.pumpAndSettle();

    Finder tileText(String id, String text) => find.descendant(
      of: find.byKey(ValueKey('air-stat-$id')),
      matching: find.text(text),
    );
    expect(tileText('needsMe', '等我处理'), findsOneWidget);
    expect(
      tileText('needsMe', '${airNeedsMeTasks(rows).length}'),
      findsOneWidget,
      reason: '统计格与 airNeedsMeTasks 同一份口径',
    );
    expect(tileText('needsMe', '1'), findsOneWidget);
    expect(
      rows.where(AirDirectoryTaskFilter.error.matches).length,
      1,
      reason: '被忽略的异常仍在异常口径里',
    );
    expect(
      tileText('error', '1'),
      findsOneWidget,
      reason: '被忽略的异常仍计入异常格',
    );
    expect(tester.takeException(), isNull);
  });
}
