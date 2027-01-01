import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:http/http.dart' as http;

import '../../services/air_service.dart';
import '../../services/attachment_picker.dart';
import '../../i18n.dart';
import '../../models/unattended_state.dart';
import '../../services/goal_precheck.dart';
import '../../services/settings_service.dart';
import '../../theme.dart';
import '../../utils/cli_display.dart';
import '../attachment_image_editor_screen.dart';
import '../attachment_preview.dart';
import '../marquee_text.dart';
import '../run_config/run_config_presets.dart';
import '../run_config/smart_tier_nudge_control.dart';
import '../voice_composer.dart';
import 'air_role_editor.dart';
import 'air_employee_picker.dart';
import 'air_task_config.dart';
import 'air_task_status.dart';

/// 目录库（Web `#directory-library`）：一张目录一张卡，卡上写清它现在有多少
/// 任务、有没有人在跑。手机上一列，宽屏两列。
/// 目录卡片 ⋯ 菜单里的一件动作。本机目录与远端工作区各取所需 —— Web 那边同一
/// 张菜单也是按 `dir.external` 分岔的（`public/manage-dashboard.js:918-965`）。
enum AirDirectoryAction {
  /// 「↗ 分享工作区」——本机目录才有。
  share,

  /// 「重新导入以启用操作」——远端那条记录的授权已经不能用了，拿分享链接重来
  /// 一次。
  reimport,

  /// 「↻ 刷新远端状态」。
  refresh,

  /// 「移除共享工作区」——只从本机列表里摘掉，远端那份不动。
  remove,

  /// 「删除工作区」——本机目录才有。删的是登记记录，磁盘上的项目文件夹不动；
  /// 名下会话与 worktree 会级联删除，所以 handler 里要先确认一次。
  delete,
}

class AirDirectoryLibrary extends StatefulWidget {
  const AirDirectoryLibrary({
    super.key,
    required this.directories,
    required this.currentDirectoryId,
    required this.tasksOf,
    this.counts = const {},
    required this.runningDirectories,
    required this.onOpen,
    required this.onAddDirectory,
    this.onAction,
    this.addButtonKey,
  });

  final List<AirDirectory> directories;
  final String? currentDirectoryId;
  final List<AirTask> Function(String dirId) tasksOf;
  final Map<String, Map<String, int>> counts;

  /// 有任务正在执行的目录 id —— 卡片上那圈运行环用它。
  final Set<String> runningDirectories;
  final ValueChanged<String> onOpen;
  final VoidCallback onAddDirectory;

  /// 卡片 ⋯ 菜单选中了某一件。不给就不摆那颗 ⋯。
  final void Function(AirDirectory directory, AirDirectoryAction action)?
  onAction;

  /// 新手引导第 1 步要圈住的「添加」。套在外层而不是顶掉那颗按钮自己的
  /// `ValueKey` —— 那个键是既有测试和别处 finder 在用的。
  final Key? addButtonKey;

  @override
  State<AirDirectoryLibrary> createState() => _AirDirectoryLibraryState();
}

class _AirDirectoryLibraryState extends State<AirDirectoryLibrary> {
  String _query = '';

  @override
  Widget build(BuildContext context) {
    final query = _query.trim().toLowerCase();
    final rows = widget.directories
        .where(
          (d) => query.isEmpty
              ? true
              : '${d.name} ${d.path}'.toLowerCase().contains(query),
        )
        .toList();
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(20, 16, 20, 10),
          child: Row(
            children: [
              Expanded(
                child: TextField(
                  key: const ValueKey('air-directory-search'),
                  onChanged: (v) => setState(() => _query = v),
                  style: const TextStyle(color: AppColors.text),
                  decoration: InputDecoration(
                    hintText: '搜索名称或路径',
                    prefixIcon: const Icon(Icons.search, size: 19),
                    isDense: true,
                    filled: true,
                    fillColor: AppColors.panel,
                    contentPadding: const EdgeInsets.symmetric(vertical: 12),
                    border: OutlineInputBorder(
                      borderSide: BorderSide.none,
                      borderRadius: BorderRadius.circular(AppColors.radiusCard),
                    ),
                  ),
                ),
              ),
              const SizedBox(width: 10),
              KeyedSubtree(
                key: widget.addButtonKey,
                child: FilledButton.icon(
                  key: const ValueKey('air-add-directory'),
                  onPressed: widget.onAddDirectory,
                  icon: const Icon(Icons.add_rounded, size: 18),
                  label: const Text('添加'),
                  style: FilledButton.styleFrom(
                    backgroundColor: AppColors.accentDark,
                    minimumSize: const Size(0, 46),
                    shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(
                        AppColors.radiusButton,
                      ),
                    ),
                  ),
                ),
              ),
            ],
          ),
        ),
        Expanded(
          child: LayoutBuilder(
            builder: (context, constraints) {
              final columns = constraints.maxWidth >= 700 ? 2 : 1;
              if (rows.isEmpty) {
                return Center(
                  child: Text(
                    _query.isEmpty ? '还没有工作目录。' : '没有匹配的工作目录。',
                    style: const TextStyle(color: AppColors.faint),
                  ),
                );
              }
              return GridView.builder(
                padding: const EdgeInsets.fromLTRB(20, 0, 20, 20),
                gridDelegate: SliverGridDelegateWithFixedCrossAxisCount(
                  crossAxisCount: columns,
                  mainAxisExtent: 92,
                  crossAxisSpacing: 12,
                  mainAxisSpacing: 12,
                ),
                itemCount: rows.length,
                itemBuilder: (context, index) => _DirectoryCard(
                  directory: rows[index],
                  tasks: widget.tasksOf(rows[index].id),
                  counts: widget.counts[rows[index].id],
                  running: widget.runningDirectories.contains(rows[index].id),
                  current: rows[index].id == widget.currentDirectoryId,
                  onOpen: () => widget.onOpen(rows[index].id),
                  onAction: widget.onAction == null
                      ? null
                      : (action) => widget.onAction!(rows[index], action),
                ),
              );
            },
          ),
        ),
      ],
    );
  }
}

class _DirectoryCard extends StatelessWidget {
  const _DirectoryCard({
    required this.directory,
    required this.tasks,
    this.counts,
    required this.running,
    required this.current,
    required this.onOpen,
    this.onAction,
  });

  final AirDirectory directory;
  final List<AirTask> tasks;
  final Map<String, int>? counts;
  final bool running;
  final bool current;
  final VoidCallback onOpen;
  final ValueChanged<AirDirectoryAction>? onAction;

  @override
  Widget build(BuildContext context) {
    final active = counts?['open'] ?? tasks.where((t) => !t.closed).length;
    final pendingWorktree =
        counts?['pendingWorktree'] ??
        tasks
            .where(
              (t) =>
                  t.status != 'archived' && t.worktreeChanges?.pending == true,
            )
            .length;
    return Material(
      color: AppColors.panel,
      borderRadius: BorderRadius.circular(AppColors.radiusCard),
      child: InkWell(
        key: ValueKey('air-directory-${directory.id}'),
        onTap: onOpen,
        borderRadius: BorderRadius.circular(AppColors.radiusCard),
        child: Container(
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(AppColors.radiusCard),
            border: Border.all(
              color: current ? AppColors.accent : AppColors.line,
              width: current ? 1.4 : 1,
            ),
          ),
          padding: const EdgeInsets.fromLTRB(14, 12, 6, 12),
          child: Row(
            children: [
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    Row(
                      children: [
                        if (running) ...[
                          Container(
                            width: 7,
                            height: 7,
                            margin: const EdgeInsets.only(right: 6),
                            decoration: const BoxDecoration(
                              color: AppColors.success,
                              shape: BoxShape.circle,
                            ),
                          ),
                        ],
                        Flexible(
                          child: Text(
                            directory.name,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(
                              color: AppColors.text,
                              fontSize: 15,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ),
                      ],
                    ),
                    const SizedBox(height: 2),
                    Text(
                      directory.path,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        color: AppColors.faint,
                        fontSize: 11,
                      ),
                    ),
                    const SizedBox(height: 6),
                    Text(
                      // 远端工作区那行换掉「N 个任务 · M 个未完成」：它本机没有
                      // 任务记录，硬数成 0 会读成「这个工作区是空的」，而真相是
                      // 「它的任务在对面那台机器上」。授权不能用了也要说清楚 ——
                      // 那就是菜单里「重新导入以启用操作」出现的原因。
                      directory.external
                          ? '共享工作区'
                                '${directory.interactive ? '' : ' · 授权已失效'}'
                          : '${counts?['total'] ?? tasks.length} 个任务 · $active 个未完成'
                                ' · ${airWorktreeSummary(directory)}',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        color: AppColors.muted,
                        fontSize: 11.5,
                      ),
                    ),
                    if (!directory.external && pendingWorktree > 0) ...[
                      const SizedBox(height: 3),
                      Text(
                        '⎇ ${t('airDirPendingWorktree', {'n': '$pendingWorktree'})}',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          color: Color(0xff98630c),
                          fontSize: 11,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ],
                  ],
                ),
              ),
              if (onAction != null)
                PopupMenuButton<AirDirectoryAction>(
                  key: ValueKey('air-directory-menu-${directory.id}'),
                  icon: const Icon(
                    Icons.more_vert_rounded,
                    size: 18,
                    color: AppColors.faint,
                  ),
                  tooltip: '更多操作',
                  color: AppColors.panel,
                  onSelected: onAction,
                  itemBuilder: (context) => directory.external
                      ? [
                          if (!directory.interactive)
                            const PopupMenuItem(
                              value: AirDirectoryAction.reimport,
                              child: Text('重新导入以启用操作'),
                            ),
                          const PopupMenuItem(
                            value: AirDirectoryAction.refresh,
                            child: Text('↻ 刷新远端状态'),
                          ),
                          const PopupMenuItem(
                            value: AirDirectoryAction.remove,
                            child: Text('移除共享工作区'),
                          ),
                        ]
                      : [
                          const PopupMenuItem(
                            value: AirDirectoryAction.share,
                            child: Text('↗ 分享工作区'),
                          ),
                          const PopupMenuDivider(),
                          PopupMenuItem(
                            value: AirDirectoryAction.delete,
                            child: const Text(
                              '删除工作区',
                              style: TextStyle(color: AppColors.danger),
                            ),
                          ),
                        ],
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// 任务行。徽标说的是「这个任务现在算什么」（生命周期 + 这一轮的 runState），
/// 副行说的是「它在哪个目录、走到哪一步、卡在哪」。
///
/// 形状和 Web Air 的两份任务行同一套：**标题独占一行（最多两行），徽标 + 副行 +
/// 时间在它下面一行**。徽标原来摆在最左边（当时照抄的是 `air-admin.js` 的
/// `taskRow`），可那是一行三列的老排法：390px 的手机上徽标加行尾那排操作一共
/// 吃掉一半宽度，标题只剩 90 来 px —— 一个中文任务名被折成两条还读不完，而标题
/// 恰恰是这一行里唯一必须读全的东西。现在标题拿整行，徽标挪到它描述的那一行旁边
/// （和 `air.js` 的 `directory-task-row` 一样），Web 那边同一处也照这个改了。
///
/// 侧栏、当前目录、控制台都用这一行。Web 那边同样只有一份 `taskRow`：行长得
final RegExp _leadingAlarmPattern = RegExp(r'^⏰\uFE0F?\s*');

/// 去掉标题里已经带有的前导 ⏰，避免与 UI 闹钟图标重复显示。
String stripLeadingAlarm(String raw) =>
    raw.replaceFirst(_leadingAlarmPattern, '');

/// 任务 / 定时任务标题文本：当 [scheduled] 为真时在标题前内联渲染闹钟图标，
/// 同时自动去掉已有的前导 `⏰`。
class AirTaskTitleText extends StatelessWidget {
  const AirTaskTitleText({
    super.key,
    required this.title,
    required this.style,
    this.titleKey,
    this.scheduled = false,
    this.scheduleEnabled = true,
    this.maxLines,
    this.overflow = TextOverflow.ellipsis,
  });

  final String title;
  final TextStyle style;
  final Key? titleKey;
  final bool scheduled;
  final bool scheduleEnabled;
  final int? maxLines;
  final TextOverflow overflow;

  @override
  Widget build(BuildContext context) {
    if (!scheduled) {
      return Text(
        title,
        key: titleKey,
        maxLines: maxLines,
        overflow: overflow,
        style: style,
      );
    }
    final clean = stripLeadingAlarm(title);
    final display = clean.isEmpty ? title : clean;
    final iconSize = (style.fontSize ?? 14) + 1;
    final iconColor = scheduleEnabled ? AppColors.accent : AppColors.faint;
    return Text.rich(
      TextSpan(
        children: [
          WidgetSpan(
            alignment: PlaceholderAlignment.middle,
            child: Padding(
              padding: const EdgeInsets.only(right: 4),
              child: Icon(
                Icons.alarm_rounded,
                size: iconSize,
                color: iconColor,
              ),
            ),
          ),
          TextSpan(text: display),
        ],
      ),
      key: titleKey,
      maxLines: maxLines,
      overflow: overflow,
      style: style,
    );
  }
}

/// 不一样的地方，状态就会各说各话。
class AirTaskTile extends StatelessWidget {
  const AirTaskTile({
    super.key,
    required this.task,
    required this.onTap,
    this.onLongPress,
    this.directoryName = '',
    this.showTime = false,
    this.timeAt,
    this.trailing,
    this.selected = false,
  });

  final AirTask task;
  final VoidCallback onTap;

  /// 长按：切换「手动待办」。每个任务列表（目录、手机工作台、控制台、需关注、
  /// 正在执行）都接这一处，手机上长按哪一行都一样。
  final VoidCallback? onLongPress;

  /// 跨目录的列表（控制台、侧栏）要把「它在哪个目录」写在行上；当前目录的
  /// 列表里这句话是废话，留空即可（同 Web 的 `options.dir === false`）。
  final String directoryName;

  /// 行尾时间。控制台按更新时间排序，时间本身就是排序依据，要看得见。
  final bool showTime;

  /// Optional clock selected by the containing list (message or local visit).
  /// Other lists keep their existing task metadata time by leaving this null.
  final int? timeAt;
  final Widget? trailing;
  final bool selected;

  @override
  Widget build(BuildContext context) {
    final detail = airTaskDetail(task);
    final subtitle = [
      if (directoryName.isNotEmpty) directoryName,
      if ((task.assigneeEmployeeId ?? '').isNotEmpty)
        '${task.assigneeAvatar ?? '👤'} ${task.assigneeName ?? task.assigneeEmployeeId}',
      if ((task.providerName ?? '').isNotEmpty) task.providerName!,
      if (detail.isNotEmpty) detail,
      if ((task.resource['path']?.toString() ?? '').isNotEmpty)
        'WT${(task.resource['branch']?.toString() ?? '').isNotEmpty ? ' · ${task.resource['branch']}' : ''}',
      if (task.readOnly) '只读记录',
    ].join(' · ');
    final defaultTimeAt = task.lastMessageAt > 0
        ? task.lastMessageAt
        : task.updatedAt;
    final time = showTime ? airTaskTime(timeAt ?? defaultTimeAt) : '';
    return Material(
      color: AppColors.panel,
      borderRadius: BorderRadius.circular(AppColors.radiusCard),
      child: InkWell(
        key: ValueKey('air-task-${task.id}'),
        onTap: onTap,
        onLongPress: onLongPress,
        borderRadius: BorderRadius.circular(AppColors.radiusCard),
        child: Container(
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(AppColors.radiusCard),
            border: Border.all(
              color: selected ? AppColors.accent : AppColors.line,
            ),
          ),
          // 上下各留 4px：标题那一行本来就被行尾 42px 的操作键撑到 42px，
          // 从前再给 10px 内边距，一行任务就是 90px（两行标题 110px）。
          padding: const EdgeInsets.fromLTRB(12, 4, 8, 4),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                children: [
                  Expanded(
                    child: AirTaskTitleText(
                      title: task.title,
                      titleKey: ValueKey('air-task-title-${task.id}'),
                      scheduled: task.scheduled,
                      scheduleEnabled: task.scheduleEnabled,
                      maxLines: 2,
                      style: const TextStyle(
                        color: AppColors.text,
                        fontSize: 14.5,
                        fontWeight: FontWeight.w500,
                        height: 1.35,
                      ),
                    ),
                  ),
                  // 行尾操作和标题同一行：底下那行留给副行，它在窄屏上本来也
                  // 装不下多少字。
                  if (trailing != null) ...[
                    const SizedBox(width: 4),
                    trailing!,
                  ],
                ],
              ),
              const SizedBox(height: 2),
              Row(
                children: [
                  // 徽标用紧凑档（上下内边距 1px）：副行矮 2px，每行都省。
                  AirTaskStatusBadge(task: task, fontSize: 10.5, dense: true),
                  // 被忽略的任务仍留在「异常 / 等待回复」清单里：那颗小标说明
                  // 「它只是不再进『等我处理』」，不是故障已经被处理掉了。
                  if (task.todoIgnored) ...[
                    const SizedBox(width: 6),
                    Container(
                      key: ValueKey('air-task-ignored-${task.id}'),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 6,
                        vertical: 1,
                      ),
                      decoration: BoxDecoration(
                        color: AppColors.faint.withValues(alpha: 0.12),
                        borderRadius: BorderRadius.circular(
                          AppColors.radiusPill,
                        ),
                      ),
                      child: Text(
                        t('airTodoIgnoredBadge'),
                        style: const TextStyle(
                          color: AppColors.muted,
                          fontSize: 9.5,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                  ],
                  // 手动标记的待办（运行态那三类已经由徽标自己说了）。
                  if (task.manualTodo) ...[
                    const SizedBox(width: 6),
                    Icon(
                      Icons.flag_rounded,
                      key: ValueKey('air-task-todo-mark-${task.id}'),
                      size: 13,
                      color: AppColors.warning,
                    ),
                  ],
                  if (task.worktreeChanges?.pending == true) ...[
                    const SizedBox(width: 6),
                    AirWorktreeChangeBadge(task: task),
                  ],
                  // 副行自己吃掉剩下的宽度（空着也占着），时间才总在行尾。
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      subtitle,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        color: AppColors.faint,
                        fontSize: 11.5,
                      ),
                    ),
                  ),
                  if (time.isNotEmpty) ...[
                    const SizedBox(width: 8),
                    Text(
                      time,
                      style: const TextStyle(
                        color: AppColors.faint,
                        fontSize: 10.5,
                      ),
                    ),
                  ],
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class AirStatusBadge extends StatelessWidget {
  const AirStatusBadge({
    super.key,
    required this.text,
    this.closed = false,
    this.onTap,
  });

  final String text;
  final bool closed;

  /// 点了做什么。Web 的 `#task-state` 是一颗按钮（`public/air.js` 把点击接到
  /// 「打开那个任务的详情」）；App 的 Air 首页没有「当前打开的任务」这一层，
  /// 所以点开的目标交回宿主决定 —— 宿主不给就保持纯展示，不假装可点。
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    if (text.isEmpty) return const SizedBox.shrink();
    final color = closed ? AppColors.faint : AppColors.blue;
    final badge = Container(
      padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.10),
        borderRadius: BorderRadius.circular(AppColors.radiusPill),
        border: Border.all(color: color.withValues(alpha: 0.24)),
      ),
      child: Text(
        text,
        style: TextStyle(
          color: color,
          fontSize: 11,
          fontWeight: FontWeight.w600,
        ),
      ),
    );
    if (onTap == null) return badge;
    return Tooltip(
      message: '查看本目录正在执行的任务',
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(AppColors.radiusPill),
        child: badge,
      ),
    );
  }
}

/// Directory counters and quick filters share the Web status semantics.
class AirDirectoryStats extends StatelessWidget {
  const AirDirectoryStats({
    super.key,
    required this.tasks,
    this.counts,
    this.worktreeCount = 0,
    this.onFilter,
    this.footer,
  });

  final List<AirTask> tasks;
  final Map<String, int>? counts;
  final int worktreeCount;
  final ValueChanged<AirDirectoryTaskFilter>? onFilter;

  /// 说明那一行的尾巴：目录首页用它接目录路径（手机上省掉自己的一行）。
  final String? footer;

  /// 窄于这个宽度（手机）走横条：五格并排一行，而不是「2 + 2 + 1」三行卡。
  static const _stripBelow = 600.0;

  @override
  Widget build(BuildContext context) {
    final archived =
        counts?['archived'] ??
        tasks.where(AirDirectoryTaskFilter.archived.matches).length;
    const filters = [
      AirDirectoryTaskFilter.running,
      AirDirectoryTaskFilter.needsMe,
      AirDirectoryTaskFilter.error,
      AirDirectoryTaskFilter.today,
      AirDirectoryTaskFilter.all,
    ];
    String detailOf(AirDirectoryTaskFilter filter) => switch (filter) {
      AirDirectoryTaskFilter.today => '今天跑完的任务',
      AirDirectoryTaskFilter.all => '$archived 个已归档 · $worktreeCount 个 WT',
      _ => '',
    };
    // [compact]：横条里的格子只剩「色点 + 名字 / 数字」，两句说明（今天跑完的
    // 任务、N 个已归档 · M 个 WT）不在格里，由横条下面那一行小字代说。
    List<_StatTile> tiles({required bool compact}) => [
      for (final filter in filters)
        _StatTile(
          key: ValueKey('air-stat-${filter.name}'),
          label: switch (filter) {
            AirDirectoryTaskFilter.running => '进行中',
            // 「等我处理」和目录首页点开的清单同源：数字与列表都走
            // [AirDirectoryTaskFilter.needsMe.matches]（= airTaskNeedsMe）。
            AirDirectoryTaskFilter.needsMe => t('airNeedsMeFilter'),
            AirDirectoryTaskFilter.error => '异常',
            AirDirectoryTaskFilter.today => '今日完成',
            AirDirectoryTaskFilter.all => '全部',
            _ => filter.label,
          },
          value:
              '${counts?[filter.countKey] ?? tasks.where(filter.matches).length}',
          detail: compact ? '' : detailOf(filter),
          compact: compact,
          tone: switch (filter) {
            AirDirectoryTaskFilter.running => _StatTone.green,
            AirDirectoryTaskFilter.needsMe => _StatTone.amber,
            AirDirectoryTaskFilter.error => _StatTone.red,
            AirDirectoryTaskFilter.today => _StatTone.blue,
            AirDirectoryTaskFilter.all => _StatTone.purple,
            _ => _StatTone.plain,
          },
          onTap: onFilter == null ? null : () => onFilter!(filter),
        ),
    ];
    return LayoutBuilder(
      builder: (context, constraints) {
        final width = constraints.maxWidth;
        // 手机：一条横条。三行卡在 390px 的屏上占 294px —— 比任务表头还高，
        // 进目录页第一屏一条任务都露不出来；五格并排只要 43px。
        if (width < _stripBelow) {
          final cells = tiles(compact: true);
          final notes = [
            for (final filter in filters)
              if (detailOf(filter).isNotEmpty) detailOf(filter),
          ];
          return Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Container(
                clipBehavior: Clip.antiAlias,
                decoration: BoxDecoration(
                  color: AppColors.panel,
                  borderRadius: BorderRadius.circular(AppColors.radiusCard),
                  border: Border.all(color: AppColors.line),
                ),
                child: Row(
                  children: [
                    for (var i = 0; i < cells.length; i++) ...[
                      if (i > 0)
                        const VerticalDivider(
                          width: 1,
                          thickness: 1,
                          color: AppColors.line,
                        ),
                      Expanded(child: cells[i]),
                    ],
                  ],
                ),
              ),
              Padding(
                padding: const EdgeInsets.only(top: 2, left: 2),
                child: Wrap(
                  spacing: 8,
                  children: [
                    for (final note in notes)
                      Text(
                        note,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          color: Color(0xFF8A9AAB),
                          fontSize: 10.5,
                        ),
                      ),
                    if (footer?.isNotEmpty == true)
                      Text(
                        footer!,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          color: Color(0xFF8A9AAB),
                          fontSize: 10.5,
                        ),
                      ),
                  ],
                ),
              ),
            ],
          );
        }
        final cells = tiles(compact: false);
        final columns = width > 1040 ? 5 : 2;
        return Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            Wrap(
              spacing: 10,
              runSpacing: 10,
              children: [
                for (var i = 0; i < cells.length; i++)
                  SizedBox(
                    width: columns == 2 && i == cells.length - 1
                        ? width
                        : (width - (columns - 1) * 10) / columns,
                    child: cells[i],
                  ),
              ],
            ),
            if (footer?.isNotEmpty == true)
              Padding(
                padding: const EdgeInsets.only(top: 6),
                child: Text(
                  footer!,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    color: AppColors.faint,
                    fontSize: 11.5,
                  ),
                ),
              ),
          ],
        );
      },
    );
  }
}

enum _StatTone { plain, blue, green, amber, red, purple }

extension on _StatTone {
  Color get color => switch (this) {
    _StatTone.blue => const Color(0xFF4D9BEA),
    _StatTone.green => const Color(0xFF43B88A),
    _StatTone.plain => const Color(0xFFAEBFD0),
    _StatTone.amber => const Color(0xFFE3B341),
    _StatTone.red => const Color(0xFFDA3633),
    _StatTone.purple => const Color(0xFF8F82DF),
  };
}

class _StatTile extends StatelessWidget {
  const _StatTile({
    super.key,
    this.onTap,
    required this.label,
    required this.value,
    required this.detail,
    this.tone = _StatTone.plain,
    this.compact = false,
  });

  final String label;
  final String value;
  final String detail;
  final _StatTone tone;
  final VoidCallback? onTap;

  /// 横条里的格子：没有自己的边框和底色（整条横条才是一个盒子），色条换成
  /// 名字前的一个小圆点，上下内边距 10 → 6。
  final bool compact;

  static const _labelStyle = TextStyle(color: Color(0xFF6D8094), fontSize: 10);
  static const _valueStyle = TextStyle(
    color: Color(0xFF2D4D68),
    fontSize: 19,
    height: 1.1,
    fontWeight: FontWeight.w700,
  );

  @override
  Widget build(BuildContext context) {
    if (compact) {
      return InkWell(
        onTap: onTap,
        child: Container(
          padding: const EdgeInsets.symmetric(vertical: 3, horizontal: 4),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Container(
                    width: 5,
                    height: 5,
                    margin: const EdgeInsets.only(right: 3),
                    decoration: BoxDecoration(
                      color: tone.color,
                      shape: BoxShape.circle,
                    ),
                  ),
                  Flexible(
                    child: Text(
                      label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: _labelStyle,
                    ),
                  ),
                ],
              ),
              Text(
                value,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: _valueStyle.copyWith(fontSize: 14, height: 1.1),
              ),
            ],
          ),
        ),
      );
    }
    return InkWell(
      onTap: onTap,
      borderRadius: BorderRadius.circular(AppColors.radiusCard),
      child: Container(
        padding: const EdgeInsets.symmetric(vertical: 10, horizontal: 12),
        decoration: BoxDecoration(
          color: AppColors.panel,
          borderRadius: BorderRadius.circular(AppColors.radiusCard),
          border: Border.all(color: AppColors.line),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Container(
              width: 18,
              height: 3,
              margin: const EdgeInsets.only(bottom: 6),
              decoration: BoxDecoration(
                color: tone.color,
                borderRadius: BorderRadius.circular(4),
              ),
            ),
            Text(
              label,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: _labelStyle,
            ),
            Padding(
              padding: const EdgeInsets.symmetric(vertical: 2),
              child: Text(
                value,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: _valueStyle,
              ),
            ),
            Text(
              detail,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(color: Color(0xFF8A9AAB), fontSize: 10.5),
            ),
          ],
        ),
      ),
    );
  }
}

/// 统一输入框模块的提交回调。目录首页那一片和承载它的弹层
/// （`air_new_task_sheet.dart`）共用这一份签名，两处不必各写一遍参数表。
///
/// 返回「这一份草稿确实整条交出去了吗」：输入区靠它决定清不清空、角色要不要跟着
/// 清。弹层那一层读的是同一个值，含义见那边的说明。
typedef AirComposerSubmit =
    Future<bool> Function({
      required String text,
      required String cli,
      required AirTaskRuntime runtime,
      required List<AirRoleBinding> roles,
      String? assigneeEmployeeId,
      Map<String, dynamic>? unattended,
    });

/// 目录空态里的「描述任务 → 创建并执行」。跟 Web `#quick-task-form` 一样：这段
/// 文字既是任务名也是要执行的第一条消息，所以建完就直接进去，不再问一遍。
///
/// 全站只有这一个模块：侧栏那颗「＋ 新任务」开的弹层装的也是它
/// （`air_new_task_sheet.dart`），不是第二份简易表单。
class AirQuickComposer extends StatefulWidget {
  const AirQuickComposer({
    super.key,
    required this.settings,
    required this.clis,
    required this.busy,
    required this.onSubmit,
    this.service,
    this.httpClient,
    this.autofocus = false,
    this.docked = false,
    this.lastRuntime,
    this.initialText,
    this.initialRuntime,
    this.initialRoles,
    this.initialUnattended,
  });

  /// 快照里的最近一次运行时（`AirSnapshot.lastRuntime`）。新任务的线路从它起步，
  /// 用户在胶囊里自己改过就不再被后台刷新覆盖（同 Web quickRuntimeDirty）。
  final Map<String, dynamic>? lastRuntime;

  /// 创建失败后从会话页点「返回修改」时带回来的草稿，免得用户重打一遍。
  final String? initialText;
  final AirTaskRuntime? initialRuntime;
  final List<AirRoleBinding>? initialRoles;
  final Map<String, dynamic>? initialUnattended;

  /// 角色库（`/api/agent-presets`）要走服务地址和令牌，角色编辑器需要它。
  final SettingsService settings;
  final List<String> clis;
  final bool busy;
  final AirService? service;

  /// 贴底可伸缩模式（目录首页用）：空闲时收成一行贴底输入条（同聊天页 InputBar
  /// 的形态），聚焦或有草稿/附件时才展开成整块创建面板；弹层里那一份保持常开。
  final bool docked;

  /// 线路面板要先拉这个 CLI 的 Provider 池。宿主已经有客户端的就传进来，
  /// 测试拿它桩掉整条线。
  final http.Client? httpClient;

  /// 弹层里那一份打开就要能写字（侧栏「＋ 新任务」是「点开就写」的意思），所以
  /// 那边传 true；目录首页常驻这一片不抢焦点 —— 页面一进来就弹键盘会顶掉滚动
  /// 位置，而它本来就在最上面，够不着才需要打字。
  final bool autofocus;

  /// 返回「这一份草稿确实建出去了吗」。建成了才清空输入框和角色 —— 失败时留着，
  /// 重试就是原样再点一次（同 Web Air 只在成功后清）。
  ///
  /// [text] 是**最终正文**：附件路径已经按 Web 的写法拼在末尾（`\n\n附件：…`）。
  /// [unattended] 是无人值守配置（`{goal?, criteria?, maxDurationMinutes?}`），
  /// 只有勾上「无人值守」才有值；它随第一条消息发给服务端（docs/unattended-mode.md）。
  final AirComposerSubmit onSubmit;

  @override
  State<AirQuickComposer> createState() => _AirQuickComposerState();
}

class _AirQuickComposerState extends State<AirQuickComposer> {
  final _controller = TextEditingController();

  // 无人值守（docs/unattended-mode.md 的创建入口）：勾上之后才展开目标、判断
  // 标准和最长值守时间。都是可选的 —— goal 空着由服务端默认成第一条消息正文。
  final _unattendedGoalCtrl = TextEditingController();
  final _unattendedCriteriaCtrl = TextEditingController();
  final _unattendedDurationCtrl = TextEditingController(
    text: '${const UnattendedLimits().maxDurationMinutesDefault}',
  );
  bool _unattended = false;
  bool _prechecking = false;
  String _precheckError = '';
  List<String> _precheckNotes = const [];
  GoalPrecheckConfig _precheckConfig = const GoalPrecheckConfig();
  // 这里存的是「还没有任务的那一份角色」和「还没有任务的那一条线路」，创建时
  // 随任务一起写下去；建完就清空 —— 一个任务的上下文不该悄悄漏进下一个任务
  // （同 Web Air 的 quickRoles / quickRuntime）。
  List<AirRoleBinding> _roles = const [];
  Map<String, dynamic>? _employee;
  AirTaskRuntime _runtime = const AirTaskRuntime();

  /// 已经传上去的附件（服务端路径 + 展示名）。创建时按 Web 的写法拼进正文，
  /// 不是单独发一份附件列表。
  final List<UploadedAttachment> _attachments = [];
  final Set<UploadedAttachment> _replacingAttachments = {};
  bool _uploading = false;
  String _attachError = '';

  /// 🎙 语音输入：与聊天页输入条共用同一个 [VoiceComposerController]（流式听写
  /// `/ws/voice` 加实时浮层，起不来回退整段 `/api/voice/stt`）—— 行为完全一样，
  /// 不再另摘一套。识别到的文本由它自己插进 [_controller]。
  late final VoiceComposerController _voice;

  /// 贴底模式的展开态。收起/展开跟着焦点和草稿走：聚焦或有字/有附件就展开，
  /// 失焦且空草稿就收回去 —— 输入条不该在没人用时占着半屏。
  bool _expanded = false;
  final _focus = FocusNode();

  @override
  void initState() {
    super.initState();
    // 任务的线路是 chat 线路：取列表里第一条能作 chat 的车道 —— `claude -p` 那个
    // 一次性命令已经不在 chat 的选择里了（服务端 cli-capability 的 kinds 列），
    // 所以这里也不再默认到它。
    final cli = widget.clis.firstWhere(
      (cli) => cliOffersIn(cli, 'chat'),
      orElse: () => 'claude',
    );
    _runtime = AirTaskRuntime(cli: cli);
    _followLastRuntime();
    if (widget.initialText != null && widget.initialText!.isNotEmpty) {
      _controller.text = widget.initialText!;
      _controller.selection = TextSelection.collapsed(
        offset: _controller.text.length,
      );
      if (widget.docked) _expanded = true;
    }
    if (widget.initialRuntime != null) {
      _runtime = widget.initialRuntime!;
      _runtimeDirty = true;
    }
    if (widget.initialRoles != null && widget.initialRoles!.isNotEmpty) {
      _roles = List<AirRoleBinding>.from(widget.initialRoles!);
    }
    if (widget.initialUnattended != null &&
        widget.initialUnattended!.isNotEmpty) {
      _unattended = true;
      final goal = widget.initialUnattended!['goal'];
      if (goal is String && goal.isNotEmpty) {
        _unattendedGoalCtrl.text = goal;
      }
      final criteria = widget.initialUnattended!['criteria'];
      if (criteria is List && criteria.isNotEmpty) {
        _unattendedCriteriaCtrl.text = criteria.map((e) => '$e').join('\n');
      }
      final maxMin = widget.initialUnattended!['maxDurationMinutes'];
      if (maxMin is num && maxMin > 0) {
        _unattendedDurationCtrl.text = '${maxMin.toInt()}';
      }
    }
    // 新任务默认从「最近用过的那套」起步，那套常常是某份预设的池子：药丸要
    // 说出预设名，所以先把跨端共享的预设表取回来，取到/变了就重画。
    runConfigPresetCatalog.addListener(_onPresetCatalog);
    unawaited(
      refreshRunConfigPresetCatalog(
        settings: widget.settings,
        httpClient: widget.httpClient,
      ),
    );
    _voice = VoiceComposerController(
      settings: widget.settings,
      target: _controller,
    );
    // 无人值守的「AI 补全判断标准」沿用全局目标预检配置（维度 + 等待预算）。
    // 拿不到就用默认四项；预检本身失败也只显示原因，不挡创建。
    unawaited(
      GoalPrecheckConfig.load(
        settings: widget.settings,
        httpClient: widget.httpClient,
      ).then((config) {
        if (mounted) setState(() => _precheckConfig = config);
      }),
    );
    // 🎙 的实时浮层是条件挂载的，所以整块面板要跟着语音状态重建。
    _voice.addListener(_onVoiceChanged);
    _focus.addListener(_onFocusChanged);
    _controller.addListener(_onDraftChanged);
  }

  /// 用户亲手改过线路（[_runtimeDirty]）之后不再跟随；建完任务清掉脏标记，下一次
  /// 同步又回到「最近使用」。最近那套的 CLI 这台机器不提供时放弃，留第一条车道。
  bool _runtimeDirty = false;

  void _followLastRuntime() {
    if (_runtimeDirty) return;
    final last = AirTaskRuntime.fromLast(widget.lastRuntime);
    if (last == null) return;
    if (widget.clis.isNotEmpty && !widget.clis.contains(last.cli)) return;
    _runtime = last;
  }

  @override
  void didUpdateWidget(covariant AirQuickComposer oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.lastRuntime != widget.lastRuntime) {
      setState(_followLastRuntime);
    }
  }

  void _onVoiceChanged() {
    if (mounted) setState(() {});
  }

  void _dismissIosKeyboard(PointerDownEvent event) {
    if (Theme.of(context).platform == TargetPlatform.iOS) {
      FocusManager.instance.primaryFocus?.unfocus();
    }
  }

  void _onPresetCatalog() {
    if (mounted) setState(() {});
  }

  void _onFocusChanged() {
    if (!widget.docked) return;
    if (_focus.hasFocus) {
      if (!_expanded) setState(() => _expanded = true);
    } else if (_expanded &&
        _controller.text.trim().isEmpty &&
        _attachments.isEmpty) {
      setState(() => _expanded = false);
    }
  }

  /// 点收起条：先展开，等展开面板里那颗真输入框挂上之后再要焦点 —— 键盘走
  /// 正常的「聚焦抬起」路径，而不是靠换组件时把焦点搬过去（那条路 iOS 不抬）。
  void _expandAndFocus() {
    setState(() => _expanded = true);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _focus.requestFocus();
    });
  }

  void _onDraftChanged() {
    // 收起条上那一行字读的是草稿（🎙 写进来的也算），不在展开态才需要重建。
    if (widget.docked && !_expanded) setState(() {});
  }

  @override
  void dispose() {
    runConfigPresetCatalog.removeListener(_onPresetCatalog);
    _voice.dispose();
    _focus.removeListener(_onFocusChanged);
    _focus.dispose();
    _controller.removeListener(_onDraftChanged);
    _controller.dispose();
    _unattendedGoalCtrl.dispose();
    _unattendedCriteriaCtrl.dispose();
    _unattendedDurationCtrl.dispose();
    super.dispose();
  }

  /// 一行一条 → 清洗后的判断标准（最多 12 条，每条截到 300 字，服务端契约）。
  List<String> _readCriteria() => [
    for (final line in _unattendedCriteriaCtrl.text.split('\n'))
      if (line.trim().isNotEmpty)
        line.trim().length > UnattendedState.maxCriterionLength
            ? line.trim().substring(0, UnattendedState.maxCriterionLength)
            : line.trim(),
  ].take(UnattendedState.maxCriteria).toList();

  /// 最长值守时间（分钟）：默认 120，按服务端 limits 的 5..1440 收口。
  int _readMaxDurationMinutes() {
    const limits = UnattendedLimits();
    final parsed = int.tryParse(_unattendedDurationCtrl.text.trim());
    if (parsed == null) return limits.maxDurationMinutesDefault;
    return limits.clampDurationMinutes(
      parsed <= 0 ? limits.maxDurationMinutesMin : parsed,
    );
  }

  /// 组装随第一条消息发出去的无人值守配置。空 goal 不发（服务端默认用正文）。
  Map<String, dynamic>? _readUnattended() {
    if (!_unattended) return null;
    final goal = _unattendedGoalCtrl.text.trim();
    final criteria = _readCriteria();
    return {
      if (goal.isNotEmpty) 'goal': goal,
      if (criteria.isNotEmpty) 'criteria': criteria,
      'maxDurationMinutes': _readMaxDurationMinutes(),
    };
  }

  /// 「AI 补全判断标准」：用目标预检草拟验收标准。目标空着就先用正文。
  Future<void> _draftCriteria() async {
    final typedGoal = _unattendedGoalCtrl.text.trim();
    final task = typedGoal.isNotEmpty ? typedGoal : _controller.text.trim();
    if (task.isEmpty) {
      setState(() => _precheckError = '先写一句任务描述，或先填目标');
      return;
    }
    setState(() {
      _prechecking = true;
      _precheckError = '';
      _precheckNotes = const [];
    });
    final data = await requestGoalPrecheck(
      settings: widget.settings,
      task: task,
      dimensions: _precheckConfig.dimensions,
      httpClient: widget.httpClient,
      precheckWaitMs: _precheckConfig.precheckWaitMs,
    );
    if (!mounted) return;
    setState(() {
      _prechecking = false;
      if (data['ok'] == true) {
        final criteria = goalPrecheckStringList(data['criteria']);
        if (criteria.isNotEmpty) {
          _unattendedCriteriaCtrl.text = criteria.join('\n');
        }
        final revised = (data['revised'] as String?)?.trim() ?? '';
        if (typedGoal.isEmpty && revised.isNotEmpty) {
          _unattendedGoalCtrl.text = revised;
        }
        _precheckNotes = [
          ...goalPrecheckStringList(data['issues']),
          ...goalPrecheckStringList(data['questions']),
        ];
      } else {
        _precheckError = '预检失败：${data['error'] ?? '未知错误'}';
      }
    });
  }

  /// 最终正文 = 输入框里的字 + 附件路径（Web `air.js:545` 的写法：`\n\n附件：a b`）。
  /// 后缀以空行开头，所以第一行仍然是用户写的第一行 —— 标题正是从第一行推出来的。
  String _composedText(String typed) => _attachments.isEmpty
      ? typed
      : '$typed\n\n附件：${_attachments.map((a) => a.path).join(' ')}';

  Future<void> _pickAttach() async {
    final picked = await pickChatAttachment(context);
    if (picked == null || !mounted) return;
    setState(() {
      _uploading = true;
      _attachError = '';
    });
    try {
      final uploaded = await uploadChatAttachment(
        settings: widget.settings,
        picked: picked,
        httpClient: widget.httpClient,
      );
      if (mounted) setState(() => _attachments.add(uploaded));
    } catch (error) {
      // 单个文件失败而已：已经传上去的那些留着，把这一条的名字和原因说出来。
      if (mounted) {
        setState(() => _attachError = '${picked.filename} · $error');
      }
    } finally {
      if (mounted) setState(() => _uploading = false);
    }
  }

  Future<void> _previewAttachment(UploadedAttachment file) async {
    if (_replacingAttachments.contains(file)) return;
    _focus.unfocus();
    final result = await openUploadedAttachmentPreview(
      context,
      attachment: file,
      settings: widget.settings,
    );
    if (!mounted || result == null) return;
    if (result.deleted) {
      setState(() => _attachments.remove(file));
      return;
    }
    final edited = result.editedImage;
    if (edited != null) {
      await _replaceEditedAttachment(file, edited);
    }
  }

  Future<void> _editAttachment(UploadedAttachment file) async {
    if (_replacingAttachments.contains(file) || !file.isImage) return;
    _focus.unfocus();
    final edited = await openUploadedAttachmentEditor(
      context,
      attachment: file,
      settings: widget.settings,
    );
    if (!mounted || edited == null) return;
    await _replaceEditedAttachment(file, edited);
  }

  Future<void> _replaceEditedAttachment(
    UploadedAttachment target,
    EditedAttachmentImage edited,
  ) async {
    setState(() {
      _replacingAttachments.add(target);
      _attachError = '';
    });
    try {
      final uploaded = await uploadChatAttachment(
        settings: widget.settings,
        picked: PickedAttachment(
          bytes: edited.bytes,
          filename: edited.filename,
          mimeType: 'image/png',
        ),
        httpClient: widget.httpClient,
      );
      if (!mounted) return;
      setState(() {
        final idx = _attachments.indexOf(target);
        if (idx >= 0) {
          _attachments[idx] = uploaded;
        }
      });
    } catch (error) {
      if (mounted) {
        final msg = t('attachEditorSaveFailed', {'error': '$error'});
        setState(() => _attachError = msg);
        ScaffoldMessenger.maybeOf(context)?.showSnackBar(
          SnackBar(content: Text(msg), backgroundColor: AppColors.danger),
        );
      }
    } finally {
      if (mounted) setState(() => _replacingAttachments.remove(target));
    }
  }

  /// 给新任务挑 CLI、线路、模型和推理强度。结果先留在这一层，等创建任务时随
  /// `POST /api/air/tasks` 一起写下去 —— 第一条消息就按它执行（同 Web Air）。
  Future<void> _editRuntime() async {
    _focus.unfocus();
    final picked = await showAirTaskRuntimeEditor(
      context,
      settings: widget.settings,
      httpClient: widget.httpClient,
      initial: _runtime,
      availableClis: widget.clis,
    );
    if (picked != null && mounted) {
      setState(() {
        _runtime = picked;
        _runtimeDirty = true;
      });
    }
  }

  /// 任务还不存在，所以走编辑器的草稿模式：编辑结果先留在这一层，等创建流程
  /// 建出任务、发第一条消息之前再写下去 —— 绑定说的是「下一条消息」，那条消息
  /// 正是紧接着要发的那条。
  Future<void> _editRoles() async {
    _focus.unfocus();
    final edited = await showAirRoleEditor(
      context,
      settings: widget.settings,
      service: widget.service,
      initial: _roles,
    );
    if (edited != null && mounted) setState(() => _roles = edited);
  }

  /// 提交草稿（收起条的发送键和展开面板的「创建并执行」走同一条流水线）。
  Future<void> _submit() async {
    if (_replacingAttachments.isNotEmpty) return;
    final text = _controller.text.trim();
    if (text.isEmpty) return;
    final sent = await widget.onSubmit(
      text: _composedText(text),
      cli: _runtime.cli,
      runtime: _runtime,
      roles: _roles,
      assigneeEmployeeId: _employee?['id'] as String?,
      unattended: _readUnattended(),
    );
    if (!sent || !mounted) return;
    // 任务建出去了才清草稿；角色和线路也一起清 —— 一个任务
    // 的上下文不该悄悄漏进下一个任务。附件同样清掉：它已经
    // 随正文交出去了，留着会跟着下一个任务再发一遍。
    setState(() {
      _controller.clear();
      _roles = const [];
      _employee = null;
      _runtimeDirty = false;
      _runtime = AirTaskRuntime(cli: _runtime.cli);
      _followLastRuntime();
      _unattended = false;
      _attachments.clear();
      _attachError = '';
      _unattendedGoalCtrl.clear();
      _unattendedCriteriaCtrl.clear();
      _unattendedDurationCtrl.text =
          '${const UnattendedLimits().maxDurationMinutesDefault}';
      _precheckError = '';
      _precheckNotes = const [];
    });
    // 贴底模式交完就收键盘：焦点监听会把空草稿的展开态一起收回去。
    if (widget.docked) _focus.unfocus();
  }

  /// 贴底收起态：一行输入条（形态同聊天页 InputBar）。聚焦即展开成整块面板，
  /// 所以这里只留「写一句话 + 发送」和最少的状态提示（无人值守 / 附件角标）。
  Widget _buildCollapsedBar() {
    return Container(
      decoration: BoxDecoration(
        color: AppColors.panel,
        borderRadius: BorderRadius.circular(AppColors.radiusPill),
        border: Border.all(color: AppColors.line),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
      child: Row(
        children: [
          IconButton(
            key: const ValueKey('air-quick-attach'),
            onPressed: widget.busy || _uploading ? null : _pickAttach,
            iconSize: 19,
            padding: EdgeInsets.zero,
            constraints: const BoxConstraints(minWidth: 32, minHeight: 32),
            visualDensity: VisualDensity.compact,
            tooltip: '上传图片或文件',
            icon: Icon(
              _uploading
                  ? Icons.hourglass_top_rounded
                  : Icons.attach_file_rounded,
              color: AppColors.faint,
            ),
          ),
          Expanded(
            // 收起条里不放真输入框：焦点落在它身上再换组件展开，iOS 的键盘
            // 不会跟着新 EditableText 再抬起来。这里只做样子，点一下先展开、
            // 再把焦点请求到展开面板里那颗真输入框上（常规路径，键盘正常）。
            child: GestureDetector(
              key: const ValueKey('air-quick-input'),
              behavior: HitTestBehavior.opaque,
              onTap: widget.busy ? null : _expandAndFocus,
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 6,
                ),
                child: Text(
                  _controller.text.isEmpty ? '描述要完成的任务…' : _controller.text,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    color: _controller.text.isEmpty
                        ? AppColors.faint
                        : AppColors.text,
                    fontSize: 13.5,
                  ),
                ),
              ),
            ),
          ),
          if (_unattended)
            const Padding(
              padding: EdgeInsets.only(left: 6),
              child: Icon(
                Icons.smart_toy_rounded,
                size: 15,
                color: AppColors.accent,
              ),
            ),
          if (_attachments.isNotEmpty)
            Padding(
              padding: const EdgeInsets.only(left: 6),
              child: Icon(
                Icons.attach_file_rounded,
                size: 15,
                color: AppColors.accent,
              ),
            ),
          IconButton(
            key: const ValueKey('air-quick-submit'),
            onPressed: widget.busy ? null : _submit,
            iconSize: 20,
            constraints: const BoxConstraints(minWidth: 40, minHeight: 36),
            visualDensity: VisualDensity.compact,
            tooltip: '创建并执行',
            icon: Icon(
              Icons.send_rounded,
              color: widget.busy ? AppColors.faint : AppColors.accentDark,
            ),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    // 🎙 跟着当前设置走（顶层的 settings 会随会话/登录刷新）。
    _voice.syncSettings(widget.settings);
    if (widget.docked && !_expanded) return _buildCollapsedBar();
    // 操作按钮与输入框属于同一交互区，点按钮时不要先失焦收起整个面板。
    return TextFieldTapRegion(child: _buildExpanded());
  }

  Widget _buildExpanded() {
    return Container(
      decoration: BoxDecoration(
        color: AppColors.panel,
        borderRadius: BorderRadius.circular(AppColors.radiusPanel),
        border: Border.all(color: AppColors.line),
      ),
      padding: const EdgeInsets.fromLTRB(12, 10, 12, 12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          // 两颗药丸在 320px 上可能挤不进一行，所以让它们
          // 换行而不是横着溢出 —— Web 那边窄屏同样靠换行排。
          Wrap(
            spacing: 8,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Tooltip(
                message: '新任务的 AI 配置：CLI、线路与模型（创建后即生效）',
                child: _Pill(
                  key: const ValueKey('air-quick-ai'),
                  label:
                      '${cliDisplayName(_runtime.cli)} · ${_runtime.routeLabel}',
                  icon: Icons.tune_rounded,
                  active: _runtime.provider.isNotEmpty || _runtime.isAuto,
                  labelMaxWidth: (MediaQuery.sizeOf(context).width * 0.68)
                      .clamp(0.0, 320.0),
                  onTap: widget.busy ? null : _editRuntime,
                ),
              ),
              if (_runtime.providerSelection?.isSmart == true)
                SmartTierNudgeControl(
                  pill: true,
                  value: _runtime.smartTierNudge,
                  onChanged: widget.busy
                      ? null
                      : (next) => setState(() {
                          _runtime = _runtime.copyWith(
                            smartTierNudge: next,
                            clearSmartTierNudge: next == null,
                            syncSubagentDefaults: _runtime.syncSubagentDefaults,
                          );
                          _runtimeDirty = true;
                        }),
                ),
              AirEmployeePicker(
                settings: widget.settings,
                httpClient: widget.httpClient,
                value: _employee,
                enabled: !widget.busy,
                onChanged: (employee) => setState(() => _employee = employee),
              ),
              Tooltip(
                message: '新任务的角色上下文（写入第一条消息）',
                child: _Pill(
                  key: const ValueKey('air-quick-role'),
                  label: _roles.isEmpty ? '＋ 角色' : '${_roles.length} 个角色',
                  icon: Icons.badge_outlined,
                  active: _roles.isNotEmpty,
                  onTap: widget.busy ? null : _editRoles,
                ),
              ),
            ],
          ),
          if (_employee != null)
            Padding(
              padding: const EdgeInsets.only(top: 6),
              child: Text(
                '🔒 ${_employee!['name']} · ${t('airEmpPrompt')}',
                style: const TextStyle(fontSize: 11.5, color: AppColors.muted),
              ),
            ),
          if (_attachments.isNotEmpty || _uploading || _attachError.isNotEmpty)
            Padding(
              padding: const EdgeInsets.only(top: 8),
              child: Wrap(
                spacing: 6,
                runSpacing: 6,
                children: [
                  for (final file in _attachments)
                    UploadedAttachmentChip(
                      attachment: file,
                      settings: widget.settings,
                      busy: _replacingAttachments.contains(file),
                      onTap: widget.busy
                          ? null
                          : () => _previewAttachment(file),
                      onEdit: widget.busy || !file.isImage
                          ? null
                          : () => _editAttachment(file),
                      onRemove: widget.busy
                          ? null
                          : () => setState(() => _attachments.remove(file)),
                    ),
                  if (_uploading) const _FileChip(label: '处理并上传中…', busy: true),
                  if (_attachError.isNotEmpty)
                    _FileChip(
                      label: _attachError,
                      failed: true,
                      onRemove: () => setState(() => _attachError = ''),
                    ),
                ],
              ),
            ),
          const SizedBox(height: 8),
          // 🎙 流式听写的实时浮层：与聊天页输入条同一块，摆在输入框上方，
          // 说的过程中就能看见字（起不来才回退到整段录音面板）。
          if (_voice.showHud)
            Padding(
              padding: const EdgeInsets.only(bottom: 8),
              child: VoiceDictationHud(controller: _voice),
            ),
          TextField(
            key: const ValueKey('air-quick-input'),
            onTapOutside: _dismissIosKeyboard,
            controller: _controller,
            focusNode: _focus,
            autofocus: widget.autofocus,
            maxLines: 4,
            minLines: 3,
            maxLength: 32000,
            enabled: !widget.busy,
            style: const TextStyle(color: AppColors.text, fontSize: 14.5),
            decoration: InputDecoration(
              hintText: '描述要完成的任务；创建后会把这段内容作为第一条消息执行。',
              hintStyle: const TextStyle(
                color: AppColors.faint,
                fontSize: 13.5,
              ),
              filled: true,
              fillColor: AppColors.well,
              counterText: '',
              border: OutlineInputBorder(
                borderSide: BorderSide.none,
                borderRadius: BorderRadius.circular(AppColors.radiusCard),
              ),
            ),
          ),
          // 无人值守的展开面板（勾上才问）：目标（可空 = 用正文）、判断标准
          // 一行一条、最长值守时间（分钟），外加一个用目标预检草拟判断标准的
          // 按钮（这里保持手动触发；聊天页的「启动」才自动预检）。
          if (_unattended) ...[
            Container(
              margin: const EdgeInsets.only(top: 8),
              padding: const EdgeInsets.fromLTRB(10, 8, 10, 10),
              decoration: BoxDecoration(
                color: AppColors.well,
                borderRadius: BorderRadius.circular(AppColors.radiusCard),
                border: Border.all(color: AppColors.line),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      const Icon(
                        Icons.smart_toy_rounded,
                        size: 16,
                        color: AppColors.accent,
                      ),
                      const SizedBox(width: 6),
                      const Text(
                        '无人值守',
                        style: TextStyle(
                          color: AppColors.muted,
                          fontSize: 12,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      const Spacer(),
                      TextButton.icon(
                        key: const ValueKey('air-quick-unattended-precheck'),
                        onPressed: widget.busy || _prechecking
                            ? null
                            : _draftCriteria,
                        style: TextButton.styleFrom(
                          visualDensity: VisualDensity.compact,
                          padding: const EdgeInsets.symmetric(horizontal: 6),
                          minimumSize: const Size(0, 30),
                          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                        ),
                        icon: _prechecking
                            ? const SizedBox(
                                width: 13,
                                height: 13,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                ),
                              )
                            : const Icon(Icons.auto_awesome, size: 15),
                        label: const Text(
                          'AI 补全判断标准',
                          style: TextStyle(fontSize: 11.5),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 4),
                  TextField(
                    key: const ValueKey('air-quick-unattended-goal'),
                    onTapOutside: _dismissIosKeyboard,
                    controller: _unattendedGoalCtrl,
                    enabled: !widget.busy,
                    maxLines: 2,
                    minLines: 1,
                    maxLength: UnattendedState.maxGoalLength,
                    style: const TextStyle(color: AppColors.text, fontSize: 13),
                    decoration: const InputDecoration(
                      hintText: '目标（留空 = 用上面这段任务正文）',
                      hintStyle: TextStyle(
                        color: AppColors.faint,
                        fontSize: 12.5,
                      ),
                      isDense: true,
                      counterText: '',
                      filled: true,
                      fillColor: AppColors.panel,
                      border: OutlineInputBorder(),
                    ),
                  ),
                  const SizedBox(height: 6),
                  TextField(
                    key: const ValueKey('air-quick-unattended-criteria'),
                    onTapOutside: _dismissIosKeyboard,
                    controller: _unattendedCriteriaCtrl,
                    enabled: !widget.busy,
                    maxLines: 4,
                    minLines: 2,
                    style: const TextStyle(color: AppColors.text, fontSize: 13),
                    decoration: const InputDecoration(
                      hintText: '判断标准，一行一条（可选，最多 12 条）',
                      hintStyle: TextStyle(
                        color: AppColors.faint,
                        fontSize: 12.5,
                      ),
                      isDense: true,
                      filled: true,
                      fillColor: AppColors.panel,
                      border: OutlineInputBorder(),
                    ),
                  ),
                  const SizedBox(height: 6),
                  Row(
                    children: [
                      const Text(
                        '最长值守时间',
                        style: TextStyle(color: AppColors.muted, fontSize: 12),
                      ),
                      const SizedBox(width: 6),
                      SizedBox(
                        width: 72,
                        child: TextField(
                          key: const ValueKey('air-quick-unattended-duration'),
                          onTapOutside: _dismissIosKeyboard,
                          controller: _unattendedDurationCtrl,
                          enabled: !widget.busy,
                          keyboardType: TextInputType.number,
                          inputFormatters: [
                            FilteringTextInputFormatter.digitsOnly,
                          ],
                          style: const TextStyle(
                            color: AppColors.text,
                            fontSize: 12.5,
                          ),
                          decoration: const InputDecoration(
                            isDense: true,
                            contentPadding: EdgeInsets.symmetric(
                              horizontal: 8,
                              vertical: 7,
                            ),
                            filled: true,
                            fillColor: AppColors.panel,
                            border: OutlineInputBorder(),
                          ),
                        ),
                      ),
                      const SizedBox(width: 6),
                      const Text(
                        '分钟 · 5–1440，默认 120',
                        style: TextStyle(color: AppColors.faint, fontSize: 11),
                      ),
                    ],
                  ),
                  if (_precheckNotes.isNotEmpty)
                    Padding(
                      padding: const EdgeInsets.only(top: 6),
                      child: Text(
                        _precheckNotes.map((line) => '• $line').join('\n'),
                        style: const TextStyle(
                          color: AppColors.muted,
                          fontSize: 11.5,
                          height: 1.35,
                        ),
                      ),
                    ),
                  if (_precheckError.isNotEmpty)
                    Padding(
                      padding: const EdgeInsets.only(top: 6),
                      child: Text(
                        _precheckError,
                        style: const TextStyle(
                          color: AppColors.danger,
                          fontSize: 11.5,
                        ),
                      ),
                    ),
                ],
              ),
            ),
          ],
          const SizedBox(height: 8),
          Row(
            children: [
              // 320px 宽的手机上这一行只剩 254px：Material 3 的 chip 和按钮默认
              // 都带 24px 的横向内边距，两份默认值加起来就把这一行撑出去了。
              // 尺寸跟着 Web `air.css:354` 那一行走 —— `.quick-task-actions
              // button { min-height: 32px; padding: 5px 9px; font-size: 11px; }`
              // —— 四件（🎙 / 附件 / 无人值守 / 提交）都按这套缩。
              //
              // 顺序也照 Web `air.html:186-191`：🎙、📎、无人值守，然后是提交。左边这
              // 三位装进一个 Wrap：Web 在窄屏上给这一行开了 `flex-wrap: wrap`
              // （`air.css:816`），装不下就换行，而不是硬挤。
              Expanded(
                child: Wrap(
                  spacing: 2,
                  runSpacing: 6,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    // 🎙 与聊天页输入条同一颗按钮（同一份 [VoiceComposerController]，
                    // 同尺寸同配色 —— 用户要求「以会话页为准」）。
                    VoiceMicButton(
                      key: const ValueKey('air-quick-mic'),
                      controller: _voice,
                      enabled: !widget.busy,
                    ),
                    IconButton(
                      key: const ValueKey('air-quick-attach'),
                      onPressed: widget.busy || _uploading ? null : _pickAttach,
                      iconSize: 19,
                      padding: EdgeInsets.zero,
                      constraints: const BoxConstraints(
                        minWidth: 32,
                        minHeight: 32,
                      ),
                      visualDensity: VisualDensity.compact,
                      tooltip: '上传图片或文件（也可以直接粘贴或拖入）',
                      icon: Icon(
                        _uploading
                            ? Icons.hourglass_top_rounded
                            : Icons.attach_file_rounded,
                        color: AppColors.faint,
                      ),
                    ),
                    IconButton(
                      key: const ValueKey('air-quick-hide-keyboard'),
                      onPressed: () =>
                          FocusManager.instance.primaryFocus?.unfocus(),
                      iconSize: 19,
                      padding: EdgeInsets.zero,
                      constraints: const BoxConstraints(
                        minWidth: 32,
                        minHeight: 32,
                      ),
                      visualDensity: VisualDensity.compact,
                      tooltip: '收起键盘',
                      icon: const Icon(
                        Icons.keyboard_hide_rounded,
                        color: AppColors.faint,
                      ),
                    ),
                    Tooltip(
                      message: '无人值守：每轮结束后由辅助 AI 判断目标是否达成，未达成自动继续',
                      child: FilterChip(
                        key: const ValueKey('air-quick-unattended'),
                        label: const Text('无人值守'),
                        labelStyle: const TextStyle(fontSize: 11),
                        avatar: const Icon(Icons.smart_toy_rounded, size: 14),
                        selected: _unattended,
                        onSelected: widget.busy
                            ? null
                            : (v) => setState(() => _unattended = v),
                        showCheckmark: false,
                        visualDensity: VisualDensity.compact,
                        materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
                        labelPadding: const EdgeInsets.symmetric(horizontal: 2),
                        padding: const EdgeInsets.symmetric(horizontal: 6),
                      ),
                    ),
                  ],
                ),
              ),
              const SizedBox(width: 4),
              FilledButton(
                key: const ValueKey('air-quick-submit'),
                onPressed: widget.busy ? null : _submit,
                style: FilledButton.styleFrom(
                  backgroundColor: AppColors.accentDark,
                  minimumSize: const Size(0, 36),
                  padding: const EdgeInsets.symmetric(horizontal: 9),
                  visualDensity: VisualDensity.compact,
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                  textStyle: const TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                  ),
                  shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(AppColors.radiusButton),
                  ),
                ),
                child: Text(widget.busy ? '正在创建…' : '创建并执行 ↑'),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

const TextStyle _pillLabelStyle = TextStyle(
  color: AppColors.text,
  fontSize: 12.5,
  fontWeight: FontWeight.w500,
);

class _Pill extends StatelessWidget {
  const _Pill({
    super.key,
    required this.label,
    required this.icon,
    required this.onTap,
    this.active = false,
    this.labelMaxWidth,
  });

  final String label;
  final IconData icon;
  final VoidCallback? onTap;
  final bool active;

  /// 运行配置药丸的文字上限（Web `.mc-composer__pill--ai` 的 `min(68%, 320px)`）。
  /// 线路名是用户数据，长了就把旁边的按钮挤走 —— 超过上限就走跑马灯，见
  /// [MarqueeText]。角色药丸文字短且固定，不需要上限。
  final double? labelMaxWidth;

  @override
  Widget build(BuildContext context) => Material(
    color: active ? AppColors.blueSoft : AppColors.well,
    borderRadius: BorderRadius.circular(AppColors.radiusPill),
    child: InkWell(
      onTap: onTap,
      borderRadius: BorderRadius.circular(AppColors.radiusPill),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(AppColors.radiusPill),
          border: Border.all(color: active ? AppColors.accent : AppColors.line),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(icon, size: 15, color: AppColors.muted),
            const SizedBox(width: 6),
            if (labelMaxWidth == null)
              Text(label, style: _pillLabelStyle)
            else
              MarqueeText(
                text: label,
                maxWidth: labelMaxWidth!,
                style: _pillLabelStyle,
              ),
          ],
        ),
      ),
    ),
  );
}

/// 已上传附件的那一小条（Web `#quick-task-files` 里的 chip）。
class _FileChip extends StatelessWidget {
  const _FileChip({
    required this.label,
    this.onRemove,
    this.busy = false,
    this.failed = false,
  });

  final String label;
  final VoidCallback? onRemove;
  final bool busy;
  final bool failed;

  @override
  Widget build(BuildContext context) {
    final color = failed ? AppColors.danger : AppColors.muted;
    return Container(
      padding: const EdgeInsets.fromLTRB(9, 4, 4, 4),
      decoration: BoxDecoration(
        color: failed ? AppColors.dangerSoft : AppColors.well,
        borderRadius: BorderRadius.circular(AppColors.radiusPill),
        border: Border.all(color: failed ? AppColors.danger : AppColors.line),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (busy) ...[
            const SizedBox(
              width: 11,
              height: 11,
              child: CircularProgressIndicator(strokeWidth: 1.6),
            ),
            const SizedBox(width: 6),
          ],
          ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 170),
            child: Text(
              label,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(color: color, fontSize: 11.5),
            ),
          ),
          if (onRemove != null)
            InkWell(
              onTap: onRemove,
              borderRadius: BorderRadius.circular(AppColors.radiusPill),
              child: const Padding(
                padding: EdgeInsets.symmetric(horizontal: 5, vertical: 1),
                child: Text(
                  '×',
                  style: TextStyle(
                    color: AppColors.faint,
                    fontSize: 14,
                    height: 1.1,
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}
