import 'package:flutter/material.dart';

import '../../i18n.dart';
import '../../services/air_service.dart';
import '../../theme.dart';
import 'air_task_status.dart';

Set<String> _taskDeleteRisks(Object error) {
  if (error is! AirTaskActionException) return const {};
  return {error.code, ...error.reasons}
      .where(
        (code) =>
            code == 'TASK_HISTORY_REFERENCED' ||
            code == 'task_workspace_dirty' ||
            code == 'task_workspace_unmerged',
      )
      .toSet();
}

/// 任务动作失败时给人看的那句话。服务端对「当前状态不能这么做」回的是错误码
/// （`todo_ignore_not_applicable` / `mark_achieved_not_applicable`），直接显示码
/// 等于什么都没说；其余错误仍保留原文。
String airTaskActionErrorMessage(Object error) {
  final raw = error.toString().replaceFirst('Exception: ', '');
  if (raw.contains('todo_ignore_not_applicable') ||
      raw.contains('mark_achieved_not_applicable')) {
    return t('airTodoErrNotApplicable');
  }
  return raw;
}

/// 标记 / 取消「手动待办」，并用一条 SnackBar 回执。清单在服务端
/// （`air-todos.json`），Web 与各台 App 读同一份；回执按服务端返回的新清单写，
/// 不按本地快照猜。[onChanged] 让调用方刷新快照，行上的 🚩 才会跟着变。
///
/// 每一条任务行的长按、详情面板里那颗按钮都走这里，所以哪个列表里长按都一样。
Future<bool> toggleAirTaskTodo({
  required BuildContext context,
  required AirService service,
  required AirTask task,
  Future<void> Function()? onChanged,
}) async {
  try {
    final todos = await service.toggleTaskTodo(task.id);
    if (onChanged != null && context.mounted) await onChanged();
    if (!context.mounted) return true;
    // 连着长按两下（标了又取消）时，上一条回执已经过时，不让它排在新的前面。
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(
        SnackBar(
          content: Text(
            t(todos.contains(task.id) ? 'airTodoMarked' : 'airTodoUnmarked', {
              'title': task.title,
            }),
          ),
          duration: const Duration(seconds: 2),
        ),
      );
    return true;
  } catch (error) {
    if (!context.mounted) return false;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(content: Text(airTaskActionErrorMessage(error))),
    );
    return false;
  }
}

/// 标记 / 取消同一条任务上的任意一个手动动作，供非乐观更新的宿主使用：
/// 手动待办走 `/api/air/todos/toggle`，忽略 / 取消忽略走 `/api/air/todos/ignore`，
/// 标记达成走 `/api/air/tasks/mark-achieved`。动作由 [airTaskPrimaryAction] 决定
/// （调用方要想按指定动作执行就传 [action]）。
Future<bool> runAirTaskAction({
  required BuildContext context,
  required AirService service,
  required AirTask task,
  AirTaskAction? action,
  Future<void> Function()? onChanged,
}) async {
  final chosen = action ?? airTaskPrimaryAction(task);
  try {
    if (chosen.usesIgnoreEndpoint) {
      await service.toggleTaskTodoIgnore(task.id);
    } else if (chosen == AirTaskAction.markAchieved) {
      await service.markTaskAchieved(task.id);
    } else {
      await service.toggleTaskTodo(task.id);
    }
    if (onChanged != null && context.mounted) await onChanged();
    if (!context.mounted) return true;
    final message = switch (chosen) {
      AirTaskAction.unignore => t('airTodoUnignoredDone'),
      AirTaskAction.ignoreError || AirTaskAction.ignoreWaiting =>
        t('airTodoIgnoredDone'),
      AirTaskAction.markAchieved => t('airTodoMarkAchievedDone'),
      AirTaskAction.markTodo => t('airTodoMarked', {'title': task.title}),
      AirTaskAction.unmarkTodo => t('airTodoUnmarked', {'title': task.title}),
    };
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(
        SnackBar(
          content: Text(message),
          duration: const Duration(seconds: 2),
        ),
      );
    return true;
  } catch (error) {
    if (!context.mounted) return false;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(content: Text(airTaskActionErrorMessage(error))),
    );
    return false;
  }
}

/// 列表、详情与聊天菜单共用的一次性删除流程。这里集中维护确认文案、请求和错误
/// 呈现；调用处只负责在成功后刷新列表或退出已经被删除的任务。
Future<bool> deleteAirTaskWithConfirmation({
  required BuildContext context,
  required AirService service,
  required String taskId,
  required String title,
  String keyPrefix = 'air-task',
  ValueChanged<Object>? onError,
}) async {
  final confirmed = await showDialog<bool>(
    context: context,
    builder: (dialogContext) => AlertDialog(
      key: ValueKey('$keyPrefix-delete-confirm'),
      title: Text('删除任务「$title」？'),
      content: const Text('它的专属会话与 worktree 会被直接删除。此操作不可撤销。'),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(dialogContext).pop(false),
          child: const Text('取消'),
        ),
        TextButton(
          key: ValueKey('$keyPrefix-delete-confirm-ok'),
          onPressed: () => Navigator.of(dialogContext).pop(true),
          child: const Text('删除', style: TextStyle(color: AppColors.danger)),
        ),
      ],
    ),
  );
  if (confirmed != true || !context.mounted) return false;
  try {
    await service.deleteTask(taskId);
  } catch (error) {
    final risks = _taskDeleteRisks(error);
    if (risks.isEmpty || !context.mounted) {
      if (onError != null) {
        onError(error);
      } else if (context.mounted) {
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(SnackBar(content: Text('$error')));
      }
      return false;
    }
    final findings = [
      if (risks.contains('TASK_HISTORY_REFERENCED')) t('airDeleteRiskReferenced'),
      if (risks.contains('task_workspace_dirty')) '• 有未提交的代码改动或未跟踪文件',
      if (risks.contains('task_workspace_unmerged')) '• 有尚未合入基分支（如 main）的提交',
    ];
    final force = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        key: ValueKey('$keyPrefix-delete-risk-confirm'),
        title: Text(
          risks.contains('TASK_HISTORY_REFERENCED')
              ? '其他任务仍引用此会话，仍然删除？'
              : '工作区还有未保存的代码',
        ),
        content: Text(
          '${findings.join('\n')}\n\n仍然删除会直接移除 worktree 和分支。MultiCC 会在仓库的 .git/multicc-backups 中备份 Git 能识别的提交、改动和未跟踪文件；Git 忽略的文件不会被备份。',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(false),
            child: const Text('保留任务'),
          ),
          TextButton(
            key: ValueKey('$keyPrefix-delete-risk-confirm-ok'),
            onPressed: () => Navigator.of(dialogContext).pop(true),
            child: const Text(
              '仍然删除',
              style: TextStyle(color: AppColors.danger),
            ),
          ),
        ],
      ),
    );
    if (force != true || !context.mounted) return false;
    try {
      await service.deleteTask(taskId, force: true);
    } catch (forceError) {
      if (onError != null) {
        onError(forceError);
      } else if (context.mounted) {
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(SnackBar(content: Text('$forceError')));
      }
      return false;
    }
  }
  if (context.mounted) {
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(const SnackBar(content: Text('任务已删除。')));
  }
  return true;
}

/// 任务行行尾的一枚操作图标（当前目录列表的 Pin / 详情 / 删除，控制台的删除）。
///
/// 尺寸只在这里定义：`IconButton` 默认会被 `MaterialTapTargetSize.padded` 撑到
/// 48px，三个并排就是 144px —— 390px 的手机上超过任务行宽度的三分之一，而那一截
/// 本来该是标题的。42px 比 Material 的 48px 目标略小（仍是拇指点得中的尺寸），
/// 换来的是标题多出一整行的读字量。
class AirTaskRowAction extends StatelessWidget {
  const AirTaskRowAction({
    super.key,
    required this.tooltip,
    required this.icon,
    this.onPressed,
  });

  /// 一行里这类按钮的统一边长。
  static const double size = 42;

  final String tooltip;
  final Widget icon;
  final VoidCallback? onPressed;

  @override
  Widget build(BuildContext context) => IconButton(
    onPressed: onPressed,
    tooltip: tooltip,
    iconSize: 18,
    padding: EdgeInsets.zero,
    style: IconButton.styleFrom(
      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
      minimumSize: const Size(size, size),
      maximumSize: const Size(size, size),
    ),
    icon: icon,
  );
}
