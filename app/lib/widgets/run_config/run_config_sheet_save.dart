part of 'run_config_sheet.dart';

/// 「同步到全部同 CLI 任务」的第二步：保存成功之后发。失败只弹提示，不能让调用
/// 方以为保存失败（此时配置已经落盘）。
Future<void> runSubagentSyncAfterSave({
  required ScaffoldMessengerState messenger,
  required SettingsService settings,
  required http.Client? httpClient,
  required String cli,
  required SessionSubagent? subagent,
}) async {
  if (cli.isEmpty) return;
  try {
    final res = await SubagentDefaultsService(
      settings: settings,
      httpClient: httpClient,
    ).sync(cli: cli, subagent: subagent);
    messenger.showSnackBar(
      SnackBar(content: Text(subagentSyncSuccessText(res))),
    );
  } catch (error) {
    messenger.showSnackBar(
      SnackBar(
        content: Text(
          '子 agent 设置已保存，但同步到其它任务失败：'
          '${subagentSyncFailureText(error)}',
        ),
      ),
    );
  }
}

@visibleForTesting
String subagentSyncSuccessText(SubagentSyncResult res) {
  final applied = res.applied > 0 ? '更新 ${res.applied} 个任务' : '';
  final deferred = res.deferred > 0 ? '${res.deferred} 个下轮生效' : '';
  final kept = res.kept > 0 ? '${res.kept} 个单独设置过的保持不变' : '';
  final skipped = res.skipped > 0 ? '${res.skipped} 个跳过' : '';
  final parts = [
    if (applied.isNotEmpty) applied,
    if (deferred.isNotEmpty) deferred,
    if (kept.isNotEmpty) kept,
    if (skipped.isNotEmpty) skipped,
  ];
  if (parts.isEmpty) return '✓ 子 agent 同步完成：没有需要更新的任务';
  return '✓ 子 agent 同步完成：${parts.join('，')}';
}

@visibleForTesting
String subagentSyncFailureText(Object error) {
  if (error is SubagentSyncUnavailable) return subagentSyncUnavailableText;
  return error.toString().replaceFirst(RegExp(r'^Exception:\s*'), '');
}

Future<void> _applyRunConfig(
  SessionManager mgr,
  String sessionId,
  RunConfigOutcome picked,
) async {
  final lane = picked.switchToCli;
  if (lane != null) {
    final target = tryParseCli(lane);
    if (target != null) {
      await mgr.switchSessionCli(sessionId, target);
    }
  }
  await mgr.updateSessionAIConfig(
    sessionId,
    provider: picked.provider,
    providerSelection: picked.providerSelection,
    model: picked.model,
    effort: picked.effort,
    claudeWorkflow: picked.claudeWorkflow,
    preferSubtasks: picked.preferSubtasks,
    subagent: picked.subagent,
    agent: picked.agent,
    cliAccounts: picked.cliAccounts,
    clearSubagent: picked.subagent == null,
  );
}

/// 连接被中途掐断或等不到响应：请求本身可能已经生效，值得原样重发一次。
/// package:http 把 SocketException/HttpException 都包成 [http.ClientException]。
@visibleForTesting
bool isTransientNetworkError(Object error) =>
    error is TimeoutException || error is http.ClientException;

/// 保存失败时给人看的那一句：不把 `ClientException: Connection closed before
/// full header was received` 这种传输层原文甩给用户。
@visibleForTesting
String runConfigSaveFailureText(Object error) {
  if (isTransientNetworkError(error)) {
    return '运行配置保存失败：网络连接中断，未能确认是否已保存。请稍后重新打开运行配置查看';
  }
  final text = error.toString().replaceFirst(RegExp(r'^Exception:\s*'), '');
  return '运行配置保存失败：$text';
}
