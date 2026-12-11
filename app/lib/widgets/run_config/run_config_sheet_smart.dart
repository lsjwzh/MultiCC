part of 'run_config_sheet.dart';

/// 「智能切换」的 seed。控件在 run_config_sheet_auto.dart 里（和「怎么挑」同
/// 一张面板）；状态字段在 RunConfigSheetBase 上，两个 mixin 都能直接读。
mixin RunConfigSmartSection on RunConfigSheetBase {
  /// 面板打开时把会话里那份 providerSelection 读回草稿。智能切换（provider
  /// == 'smart' 或 tiering == 'intelligence'，与 run_chip 同一个判法）不能落进
  /// jev 分支：否则重新保存一次全局智能会话会把 tiering 改写成 'price'、并丢掉
  /// 偏好/规则/排除等字段。
  @override
  void _seedAuto() {
    final selection = widget.providerSelection;
    if (selection == null) return;
    _seededRouting = selection.routing;
    _maxAttempts = selection.maxAttempts;
    _sticky = selection.sticky;
    _preferQuota = selection.preferMaxQuota;

    final seeded = selection.routing;
    final smart =
        seeded != null &&
        (seeded.provider == 'smart' || seeded.tiering == 'intelligence');
    if (smart) {
      _order = RunPickOrder.smart;
      _smartPreference = kSmartPreferences.contains(seeded.preference)
          ? seeded.preference!
          : kSmartDefaultPreference;
      _smartEvaluator = kSmartEvaluators.contains(seeded.evaluator)
          ? seeded.evaluator!
          : kSmartDefaultEvaluator;
      _allowAutoEffort = seeded.allowAutoEffort ?? true;
      _reevalIntervalMs =
          seeded.reevalIntervalMs ?? kSmartDefaultReevalIntervalMs;
      _smartRulesCtrl.text = seeded.customRules ?? '';
      _smartPoolMode = seeded.poolMode == 'include' ? 'include' : 'exclude';
      _smartExcluded
        ..clear()
        ..addAll(seeded.excludedProviders ?? const []);
    } else {
      _order = seeded != null ? RunPickOrder.difficulty : RunPickOrder.order;
      // 按价格（或还没配过 Jev 的新池子、以及只有 routing 没有档位的遗留池）
      // 一律落「交给 Jev」——那是这一档的默认；服务端认得的手标池（tiers 非空
      // 且没有 tiering）才落「我自己标」。
      final legacyManual =
          seeded != null &&
          seeded.tiering != 'price' &&
          seeded.tiers.isNotEmpty;
      _tiering = legacyManual ? RunTiering.manual : RunTiering.jev;
    }
    for (final candidate in selection.candidates) {
      final lane = (candidate.cli ?? '').trim().isEmpty
          ? widget.cli.name
          : candidate.cli!.trim();
      final openCodeNative = isOpenCodeNativeProvider(candidate.providerId);
      final vendorNative = vendorNativeProviderOf(candidate.providerId);
      final nativeLane = openCodeNative ? 'opencode' : vendorNative;
      final wrongLane = nativeLane.isNotEmpty && lane != nativeLane;
      final rung = autoRungFor(candidate, selection.routing?.tiers ?? const []);
      _rows.add(
        RunPoolRow(
          agyAccountId: widget.agyAccountId,
          lane: lane,
          providerId: candidate.providerId,
          model: candidate.model ?? '',
          effort: candidate.effort ?? '',
          claudeWorkflow: candidate.claudeWorkflow,
          autoModel: candidate.autoModel,
          markedTier: rung > 0 ? rung : null,
          problem: wrongLane
              ? (openCodeNative
                    ? 'OpenCode 原生线路只能跑在 OpenCode 车道上'
                    : '${vendorNativeProviderDisplayName(nativeLane)} 原生线路只能跑在它自己的车道上')
              : null,
          sendable: !wrongLane,
        ),
      );
    }
  }
}
