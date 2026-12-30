part of 'run_config_sheet.dart';

/// 「自动挑选」那半张面板。与固定一条共用同一份 state（这个文件是
/// run_config_sheet.dart 的 part，所以能直接读私有成员）。
mixin RunConfigAutoSection on RunConfigSheetBase {
  @override
  List<Widget> buildAutoSection() {
    return [
      _autoPresetBar(),
      const SizedBox(height: 14),
      _autoPickOrderRow(),
      const SizedBox(height: 8),
      Text(
        _order == RunPickOrder.order
            ? '依次尝试线路，不可用时自动换下一条。'
            : _order == RunPickOrder.smart
            ? t('runConfigPickSmartDetail')
            : 'Jev 判断每条消息的难度，再选择合适的线路。',
        style: const TextStyle(
          color: AppColors.muted,
          fontSize: 12,
          height: 1.5,
        ),
      ),
      if (_order == RunPickOrder.difficulty) ..._autoDifficultyExtras(),
      if (_order == RunPickOrder.smart) ..._autoSmartExtras(),
      const SizedBox(height: 14),
      const Text(
        '线路池',
        style: TextStyle(
          color: AppColors.text,
          fontSize: 13,
          fontWeight: FontWeight.w600,
        ),
      ),
      const SizedBox(height: 6),
      ..._autoRows(),
      if (_order != RunPickOrder.smart) _autoAddLine(),
      _autoMoreToggle(),
      _subtaskPreference(),
      if (_autoMore) ..._autoMoreSection(),
      // 子 agent：和固定一条同一项设置、同一份 state，只是主线路换成池子第一
      // 条。那条车道的 CLI 不支持子 agent（和固定一条同一张表）就整块不画。
      if (_autoSubCli() != null) ...[
        const SizedBox(height: 14),
        _autoSubagentSection(),
      ],
      const SizedBox(height: 6),
    ];
  }

  @override
  AutoWireResult _autoSelectionResult() {
    // 「我自己标」：没点过档位的行按模型名先猜一次（flash/mini 这类归简单），
    // 和 web 的 syncRungs 同一条规则 —— 不然刚切过来的池子会因为「只有一档」
    // 存不出去。猜不出来的（名字分不出高下）按顺序第一条接简单任务。
    if (_order == RunPickOrder.difficulty && _tiering == RunTiering.manual) {
      final plan = resolveAutoRungs(
        rowTexts: [
          for (final row in _rows)
            '${runLineName(row.providerId, _poolFor(row.lane))}（${row.model}）',
        ],
        chosenRungs: [for (final row in _rows) row.markedTier],
      );
      for (var i = 0; i < _rows.length; i += 1) {
        _rows[i].markedTier ??= plan.rungs[i];
      }
    }
    for (final row in _rows) {
      if (!_supportsWorkflow(tryParseCli(row.lane), row.providerId, row.model)) {
        row.claudeWorkflow = false;
      }
    }
    // 智能切换的排除模式要带上目录里的全部原始线路，不只是面板里 seed 出来的
    // 那几条 —— 否则「排除模式 = 全部原始线路 − 已排除」会越存越窄。
    final rows = _order == RunPickOrder.smart
        ? _autoSmartRows()
        : _rows.where((row) => !_pool.blocked(row.providerId)).toList();
    return buildAutoSelection(
      AutoWireInput(
        sessionLane: widget.cli.name,
        rows: rows,
        pickOrder: _order,
        tiering: _tiering,
        maxAttempts: _maxAttempts,
        sticky: _sticky,
        allowCrossTrust: _poolCrossesTrust(),
        previousRouting: _seededRouting,
        preferMaxQuota: _preferQuota,
        smartPreference: _smartPreference,
        evaluator: _smartEvaluator,
        allowAutoEffort: _allowAutoEffort,
        reevalIntervalMs: _reevalIntervalMs,
        customRules: _smartRulesCtrl.text,
        poolMode: _smartPoolMode,
        excludedProviders: _smartExcluded.toList(growable: false),
      ),
    );
  }

  /// 官方「全局智能」的机器级覆盖层：只写「与默认不同」的字段，全部默认时
  /// 只剩 `savedAt`（服务端据此清空覆盖层）。UI 其余形态（名字、pick、poolMode、
  /// candidates…）由服务端以内置基准为准，这里不带。
  @override
  Map<String, dynamic>? _officialSmartOverrideEntry() {
    if (_order != RunPickOrder.smart) return null;
    if (_activePresetId != officialGlobalSmartPresetId) return null;
    final entry = <String, dynamic>{
      'savedAt': DateTime.now().millisecondsSinceEpoch,
    };
    final rules = _smartRulesCtrl.text.trim();
    if (_smartEvaluator != 'local' && rules.isNotEmpty) {
      entry['customRules'] = rules.length > 1000
          ? rules.substring(0, 1000)
          : rules;
    }
    if (_smartPoolMode == 'exclude' && _smartExcluded.isNotEmpty) {
      entry['excludedProviders'] = _smartExcluded.toList(growable: false);
    }
    if (_smartPreference != kSmartDefaultPreference) {
      entry['smartPreference'] = _smartPreference;
    }
    if (_smartEvaluator != kSmartDefaultEvaluator) {
      entry['evaluator'] = _smartEvaluator;
    }
    if (!_allowAutoEffort) entry['allowAutoEffort'] = false;
    if (!_preferQuota) entry['preferMaxQuota'] = false;
    if (_reevalIntervalMs != kSmartDefaultReevalIntervalMs) {
      entry['reevalIntervalMs'] = _reevalIntervalMs;
    }
    if (!_sticky) entry['sticky'] = false;
    return entry;
  }

  /// 自动挑选的「子 agent」卡片：线路候选从主线路那条车道的池子里取，模型候选
  /// 挂在选中的子任务线路上（随主时跟主线路的线路走）。留空 = 跟随主线路。
  Widget _autoSubagentSection() {
    final cli = _autoSubCli();
    if (cli == null) return const SizedBox.shrink();
    final pool = _autoSubPool();
    final providerId = _autoSubProviderId(pool);
    final choices = _autoSubChoices(cli, pool, providerId);
    return _subagentSection(
      cli: cli,
      pool: pool,
      providerId: providerId,
      mainProviderId: _autoPrimaryProviderId,
      choices: choices,
      model: _autoSubModel(choices),
    );
  }

  /// 同步 / 默认展示要的那份「当前子 agent 设置」—— 自动挑选下是池子第一条
  /// 那条车道上的那份（和保存时上 wire 的是同一套折算）。
  @override
  _SubagentTarget? _autoSubagentTarget() {
    final cli = _autoSubCli();
    if (cli == null) return null;
    return _SubagentTarget(
      cli: cli,
      mainProviderId: _autoPrimaryProviderId,
      subagent: _collectAutoSubagent(_autoPrimaryProviderId),
    );
  }

  Widget _autoPresetBar() => Column(
    crossAxisAlignment: CrossAxisAlignment.start,
    children: [
      const Text('预设', style: TextStyle(color: AppColors.faint, fontSize: 12)),
      // 当前池子来自哪份预设：打开时按会话认出来的、或刚套用 / 存下的那份。
      if (_activePresetName.isNotEmpty)
        Padding(
          padding: const EdgeInsets.only(top: 4),
          child: Text(
            '当前预设：$_activePresetName',
            key: const ValueKey('run-preset-active'),
            style: const TextStyle(
              color: AppColors.text,
              fontSize: 13,
              fontWeight: FontWeight.w600,
            ),
          ),
        ),
      const SizedBox(height: 6),
      Wrap(
        spacing: 8,
        runSpacing: 8,
        children: [
          OutlinedButton.icon(
            key: const ValueKey('run-preset-choose'),
            onPressed: _presets.isEmpty || _presetBusy ? null : _choosePreset,
            icon: const Icon(Icons.bookmarks_outlined, size: 16),
            label: Text(_presets.isEmpty ? '暂无预设' : '选择预设（${_presets.length}）'),
          ),
          TextButton.icon(
            key: const ValueKey('run-preset-save'),
            onPressed: _presetBusy ? null : _savePreset,
            icon: const Icon(Icons.add_rounded, size: 16),
            label: const Text('存为预设'),
          ),
          if (_activePresetId.isNotEmpty &&
              _activePresetId != officialGlobalSmartPresetId)
            TextButton.icon(
              key: const ValueKey('run-preset-update'),
              onPressed: _presetBusy ? null : _updatePreset,
              icon: const Icon(Icons.save_outlined, size: 16),
              label: const Text('更新预设'),
            ),
        ],
      ),
      if (_presetNotice.isNotEmpty)
        Padding(
          padding: const EdgeInsets.only(top: 4),
          child: Text(
            _presetNotice,
            key: const ValueKey('run-preset-notice'),
            style: TextStyle(
              color: _presetNoticeError ? AppColors.danger : AppColors.muted,
              fontSize: 11,
            ),
          ),
        ),
    ],
  );

  void _presetMessage(String message, {bool error = false}) {
    if (!mounted) return;
    setState(() {
      _presetNotice = message;
      _presetNoticeError = error;
    });
  }

  Future<bool> _confirmPreset(
    String title,
    String detail,
    String action,
  ) async {
    return await showDialog<bool>(
          context: context,
          builder: (dialogContext) => AlertDialog(
            title: Text(title),
            content: Text(detail),
            actions: [
              TextButton(
                onPressed: () => Navigator.pop(dialogContext, false),
                child: const Text('取消'),
              ),
              FilledButton(
                onPressed: () => Navigator.pop(dialogContext, true),
                child: Text(action),
              ),
            ],
          ),
        ) ??
        false;
  }

  /// 保存 / 套用预设前先把相关车道的线路目录取回来：目录没到就没法判断某条
  /// 线路是不是已被删掉。取失败（forCli 返回 null）不写缓存，
  /// [missingPresetProviderLines] 会把这条车道当「未知」跳过，不误报。
  Future<void> _warmPresetPools(Iterable<String> lanes) async {
    for (final lane in lanes) {
      if (lane.trim().isEmpty || _pool.cached(lane) != null) continue;
      await _pool.forCli(lane);
    }
  }

  /// 智能切换 · 排除模式的「全部原始线路」来自所有可用车道，不只当前会话那条。
  Future<void> _warmSmartPools() async {
    for (final lane in kAutoLanes) {
      final cli = tryParseCli(lane);
      if (cli == null || !_available(cli)) continue;
      if (!(cli.supportsProvider || vendorOnlyClis.contains(lane))) continue;
      if (_pool.cached(lane) != null) continue;
      await _pool.forCli(lane);
    }
  }

  Iterable<String> _presetLanes(Iterable<RunPoolRow> rows) sync* {
    final seen = <String>{};
    for (final row in rows) {
      if (seen.add(row.lane)) yield row.lane;
    }
  }

  /// 车道 → 已取到的目录。同一家族（claude / claude-exp）退回调用方给的那份
  /// providers，和 [_poolFor] 同一条规则；其余车道没取到就是 null（未知）。
  Map<String, List<Map<String, dynamic>>?> _presetPools(
    Iterable<String> lanes,
  ) => {
    for (final lane in lanes)
      lane:
          _pool.cached(lane) ??
          (cliFamilyOf(lane) == cliFamilyOf(widget.cli.name)
              ? widget.providers
              : null),
  };

  Future<List<RunPresetMissingLine>> _missingPresetLines(
    Iterable<RunPoolRow> rows,
  ) async {
    final lanes = _presetLanes(rows).toList();
    await _warmPresetPools(lanes);
    return missingPresetProviderLines(rows, _presetPools(lanes));
  }

  String _missingLineLabels(Iterable<RunPresetMissingLine> lines) =>
      lines.map((line) => line.label).join('、');

  Future<void> _savePreset() async {
    final result = _autoSelectionResult();
    if (!result.ok) {
      _presetMessage(result.error ?? '先配置至少两条可用线路', error: true);
      return;
    }
    // 悬空供应商的池子存下去就是又一份坏预设：先把目录补齐，拒绝保存并一次
    // 列出所有被删的线路（原生线路不算，目录拿不到不算）。
    final missing = await _missingPresetLines(_rows);
    if (!mounted) return;
    if (missing.isNotEmpty) {
      _presetMessage(
        '这些线路已被删除：${_missingLineLabels(missing)}。先从列表里移除再存为预设。',
        error: true,
      );
      return;
    }
    var typedName = '';
    final name = await showDialog<String>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: const Text('存为预设'),
        content: TextField(
          key: const ValueKey('run-preset-name'),
          autofocus: true,
          maxLength: 40,
          textInputAction: TextInputAction.done,
          decoration: const InputDecoration(hintText: '预设名称'),
          onChanged: (value) => typedName = value,
          onSubmitted: (value) {
            if (value.trim().isNotEmpty) {
              Navigator.pop(dialogContext, value.trim());
            }
          },
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(dialogContext),
            child: const Text('取消'),
          ),
          FilledButton(
            key: const ValueKey('run-preset-name-save'),
            onPressed: () {
              final value = typedName.trim();
              if (value.isNotEmpty) Navigator.pop(dialogContext, value);
            },
            child: const Text('保存预设'),
          ),
        ],
      ),
    );
    if (name == null || !mounted) return;
    final existing = _presets
        .where((item) => item.name.toLowerCase() == name.toLowerCase())
        .firstOrNull;
    if (existing != null &&
        !await _confirmPreset(
          '覆盖同名预设？',
          '“$name”已有保存的线路组合。覆盖后无法恢复旧组合。',
          '覆盖',
        )) {
      return;
    }
    if (!mounted) return;
    final saved = await _writePreset(
      result: result,
      id:
          existing?.id ??
          DateTime.now().microsecondsSinceEpoch.toRadixString(36),
      name: name,
    );
    if (saved != null) {
      _presetMessage('已存为预设；当前会话还需点击底部“保存”才会生效。');
    }
  }

  /// 原地更新套用中的那份预设：同 id、同名字，不再弹命名框（避免手打同名
  /// 才覆盖、打错名就多出一份）。
  Future<void> _updatePreset() async {
    if (_activePresetId.isEmpty) return;
    final result = _autoSelectionResult();
    if (!result.ok) {
      _presetMessage(result.error ?? '先配置至少两条可用线路', error: true);
      return;
    }
    final missing = await _missingPresetLines(_rows);
    if (!mounted) return;
    if (missing.isNotEmpty) {
      _presetMessage(
        '这些线路已被删除：${_missingLineLabels(missing)}。先从列表里移除再存为预设。',
        error: true,
      );
      return;
    }
    if (!await _confirmPreset(
      '更新预设？',
      '“$_activePresetName”会保存成当前的线路组合，旧组合不再保留。',
      '更新',
    )) {
      return;
    }
    if (!mounted) return;
    final saved = await _writePreset(
      result: result,
      id: _activePresetId,
      name: _activePresetName,
    );
    if (saved != null) {
      _presetMessage('已更新预设；当前会话还需点击底部“保存”才会生效。');
    }
  }

  Future<RunConfigPreset?> _writePreset({
    required AutoWireResult result,
    required String id,
    required String name,
  }) async {
    setState(() => _presetBusy = true);
    try {
      final subagent = _collectAutoSubagent(_autoPrimaryProviderId);
      final preset = RunConfigPreset(
        id: id,
        name: name,
        protocol: result.protocol,
        rows: [
          for (final row in (_order == RunPickOrder.smart
                  ? _autoSmartRows()
                  : _rows)
              .where((row) => row.sendable))
            RunPoolRow(
              agyAccountId: widget.agyAccountId,
              lane: row.lane,
              providerId: row.providerId,
              model: row.model,
              effort: row.effort,
              claudeWorkflow: row.claudeWorkflow,
              autoModel: row.autoModel,
              markedTier: row.markedTier,
            ),
        ],
        pickOrder: _order,
        tiering: _tiering,
        maxAttempts: result.selection!.maxAttempts,
        sticky: _sticky,
        preferMaxQuota: _preferQuota,
        smartPreference: _smartPreference,
        evaluator: _smartEvaluator,
        allowAutoEffort: _allowAutoEffort,
        reevalIntervalMs: _reevalIntervalMs,
        customRules: _order == RunPickOrder.smart ? _smartRulesCtrl.text : '',
        poolMode: _order == RunPickOrder.smart ? _smartPoolMode : '',
        excludedProviders: _order == RunPickOrder.smart &&
                _smartPoolMode == 'exclude'
            ? _smartExcluded.toList(growable: false)
            : const [],
        savedAt: DateTime.now().millisecondsSinceEpoch,
        // 子任务线路 id + 模型跟池子一起存（不含任何密钥）；留空 = 跟随主线路。
        subagentProviderId: subagent?.providerId ?? '',
        subagentModel: subagent?.model ?? '',
      );
      final saved = await _presetStore.save(preset);
      if (mounted) {
        setState(() {
          _presets = saved;
          _activePresetId = preset.id;
          _activePresetName = preset.name;
        });
      }
      return preset;
    } catch (_) {
      _presetMessage('预设未能保存到本机，请重试。', error: true);
      return null;
    } finally {
      if (mounted) setState(() => _presetBusy = false);
    }
  }

  Future<void> _choosePreset() async {
    // 选之前把预设涉及的车道目录都取回来：列表里要标「N 条线路已删除」，
    // 套用也要按同一份目录判定。拿不到目录的车道保持未知，不误标。
    final lanes = _presetLanes(
      _presets.expand((preset) => preset.rows),
    ).toList();
    await _warmPresetPools(lanes);
    if (!mounted) return;
    final pools = _presetPools(lanes);
    final missingByPreset = {
      for (final preset in _presets)
        preset.id: missingPresetProviderLines(preset.rows, pools).length,
    };
    final action = await showModalBottomSheet<String>(
      context: context,
      isScrollControlled: true,
      backgroundColor: AppColors.panel,
      builder: (sheetContext) => SafeArea(
        child: ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: MediaQuery.sizeOf(sheetContext).height * 0.7,
          ),
          child: ListView(
            shrinkWrap: true,
            children: [
              const ListTile(title: Text('选择线路预设')),
              for (final preset in _presets)
                ListTile(
                  key: Key('run-preset-${preset.id}'),
                  title: Text(preset.name),
                  subtitle: Text(
                    '${preset.isSmart && preset.rows.isEmpty ? t('runConfigSmartPoolAll') : '${preset.rows.length} 条线路'} · '
                    '${preset.pickOrder == RunPickOrder.difficulty ? '按难度' : preset.pickOrder == RunPickOrder.smart ? t('runConfigPickSmart') : '按顺序'}'
                    '${(missingByPreset[preset.id] ?? 0) > 0 ? ' · ${missingByPreset[preset.id]} 条线路已删除' : ''}',
                    style: (missingByPreset[preset.id] ?? 0) > 0
                        ? const TextStyle(color: AppColors.warning)
                        : null,
                  ),
                  onTap: () => Navigator.pop(sheetContext, preset.id),
                  trailing: preset.id == officialGlobalSmartPresetId
                      ? null
                      : IconButton(
                          key: Key('run-preset-delete-${preset.id}'),
                          tooltip: '删除预设',
                          onPressed: () =>
                              Navigator.pop(sheetContext, 'delete:${preset.id}'),
                          icon: const Icon(Icons.delete_outline_rounded),
                        ),
                ),
            ],
          ),
        ),
      ),
    );
    if (action == null || !mounted) return;
    final deleting = action.startsWith('delete:');
    final id = deleting ? action.substring(7) : action;
    final preset = _presets.where((item) => item.id == id).firstOrNull;
    if (preset == null) return;
    if (deleting) {
      if (!await _confirmPreset(
        '删除预设？',
        '只删除本机保存的“${preset.name}”，不会修改当前线路池。',
        '删除',
      )) {
        return;
      }
      try {
        final remaining = await _presetStore.delete(id);
        if (mounted) {
          setState(() {
            _presets = remaining;
            // 删掉的正是当前套用的那份：退回「存为预设」，池子本身不动。
            if (_activePresetId == id) {
              _activePresetId = '';
              _activePresetName = '';
            }
          });
        }
        _presetMessage('已删除预设；当前线路池未改变。');
      } catch (_) {
        _presetMessage('预设未能删除，请重试。', error: true);
      }
      return;
    }
    if (!await _confirmPreset(
      '套用“${preset.name}”？',
      '这会替换面板里尚未保存的线路池草稿；当前会话不会立即改变。',
      '套用',
    )) {
      return;
    }
    if (!mounted) return;
    setState(() => _presetBusy = true);
    try {
      // 一次列出所有失效线路，而不是碰到第一条就只说一个裸 id：车道没装的、
      // 供应商已被删的、协议对不上的都收进来（同 Web applyPreset）。
      final issues = <String>[];
      final seenIssues = <String>{};
      void addIssue(String label) {
        if (label.isEmpty || !seenIssues.add(label)) return;
        issues.add(label);
      }

      final missing = missingPresetProviderLines(preset.rows, pools);
      for (final line in missing) {
        addIssue(line.label);
      }
      for (final row in preset.rows) {
        final cli = tryParseCli(row.lane);
        if (cli == null || !_available(cli)) {
          addIssue('${row.lane}（CLI）');
          continue;
        }
        // 旧会话仍可能用 claude/codex 车道；它们不在“新建线路”的现代车道菜单里，
        // 但协议兼容时可以继续套用既有预设。
        if (_pool.blocked(row.providerId)) {
          addIssue('${row.lane} 本机登录已禁用');
          continue;
        }
        if (isVendorNativeProvider(row.providerId)) continue;
        if (missing.any(
          (line) => line.lane == row.lane && line.providerId == row.providerId,
        )) {
          continue;
        }
        final matching = pools[row.lane]
            ?.where((item) => item['id'] == row.providerId)
            .firstOrNull;
        if (matching == null) {
          // 目录没取到（null）或确实没这条：都算不可用，但文案只说「不可用」，
          // 不把它说成「已删除」—— 拿不到目录不等于线路被删。
          final short = row.providerId.length > 8
              ? row.providerId.substring(0, 8)
              : row.providerId;
          addIssue('$short（${row.lane}）');
          continue;
        }
        if (!laneServesProtocol(row.lane, providerProtocolOf(matching))) {
          addIssue('${matching['name'] ?? row.providerId}（${row.lane}）');
        }
      }
      if (issues.isNotEmpty) {
        _presetMessage(
          '预设中的这些线路已不可用：${issues.join('、')}。未套用。',
          error: true,
        );
        return;
      }
      // 官方「全局智能」的空候选要展开成「除排除外的全部原始线路」：先把各
      // 可用车道的目录取回来，否则只会发出当前车道那几条。
      if (preset.isSmart && preset.rows.isEmpty) {
        await _warmSmartPools();
        if (!mounted) return;
      }
      if (!mounted) return;
      setState(() {
        // 先把目录里的原始线路展开成池子，再按预设的排除清单过滤。
        _smartPoolMode = preset.isSmart
            ? (preset.poolMode == 'include' ? 'include' : 'exclude')
            : _smartPoolMode;
        _smartExcluded
          ..clear()
          ..addAll(preset.isSmart ? preset.excludedProviders : const []);
        _rows
          ..clear()
          ..addAll(
            preset.isSmart && preset.rows.isEmpty
                ? _autoSmartAvailableRows()
                : preset.copyRows(agyAccountId: widget.agyAccountId),
          );
        if (preset.isSmart) {
          _smartPreference = preset.smartPreference;
          _smartEvaluator = preset.evaluator;
          _allowAutoEffort = preset.allowAutoEffort;
          _reevalIntervalMs = preset.reevalIntervalMs;
          _smartRulesEdited = true;
          _smartRulesCtrl.text = widget.draft && preset.id == officialGlobalSmartPresetId
              ? _lastSmartRules ?? preset.customRules
              : preset.customRules;
        }
        // 之后改池子再点「更新预设」写回的就是这一条。
        _activePresetId = preset.id;
        _activePresetName = preset.name;
        _order = preset.pickOrder;
        _tiering = preset.tiering;
        _maxAttempts = preset.maxAttempts;
        _sticky = preset.sticky;
        _preferQuota = preset.preferMaxQuota;
        _subProvider = preset.subagentProviderId;
        _subModel = preset.subagentModel;
        _customSubModel = false;
        _subCustomCtrl.text = preset.subagentModel;
        // 预设里那条子任务模型的候选可能还没取回来（池子是异步的）：取不到就
        // 先按「自定义」摆出来，等价于 web 的 renderSub(true) 重播一次种子。
        final subCli = _autoSubCli();
        if (subCli != null) {
          final pool = _autoSubPool();
          final providerId = _autoSubProviderId(pool);
          if (_subModel.isNotEmpty &&
              !_autoSubChoices(subCli, pool, providerId).contains(_subModel)) {
            _customSubModel = true;
          }
        }
        _autoError = '';
      });
      _noteSubagentChanged();
      _presetMessage('已套用草稿；检查线路后点击底部“保存”。');
    } finally {
      if (mounted) setState(() => _presetBusy = false);
    }
  }

  // ── 怎么挑 ────────────────────────────────────────────────────────────

  Widget _autoPickOrderRow() {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        const Text(
          '怎么挑',
          style: TextStyle(color: AppColors.faint, fontSize: 12),
        ),
        const SizedBox(height: 5),
        Row(
          children: [
            Expanded(
              child: _autoRadio(
                key: const ValueKey('run-order-order'),
                label: '按顺序',
                detail: '依次尝试池子里的线路，前一条不行才轮到下一条',
                selected: _order == RunPickOrder.order,
                onTap: () => setState(() {
                  _order = RunPickOrder.order;
                  _autoError = '';
                }),
              ),
            ),
            const SizedBox(width: 8),
            Expanded(
              child: _autoRadio(
                key: const ValueKey('run-order-difficulty'),
                label: '按难度',
                detail: '每条消息先判难度，再挑对应档位的线路',
                selected: _order == RunPickOrder.difficulty,
                onTap: () => setState(() {
                  _order = RunPickOrder.difficulty;
                  _autoError = '';
                }),
              ),
            ),
            const SizedBox(width: 8),
            Expanded(
              child: _autoRadio(
                key: const ValueKey('run-order-smart'),
                label: t('runConfigPickSmart'),
                detail: t('runConfigPickSmartDetail'),
                selected: _order == RunPickOrder.smart,
                onTap: () => setState(() {
                  _order = RunPickOrder.smart;
                  _autoError = '';
                }),
              ),
            ),
          ],
        ),
      ],
    );
  }

  Widget _autoRadio({
    required Key key,
    required String label,
    required String detail,
    required bool selected,
    required VoidCallback onTap,
  }) => Tooltip(
    message: detail,
    child: _segmentedButton(
      key: key,
      label: label,
      selected: selected,
      onTap: onTap,
    ),
  );

  List<Widget> _autoDifficultyExtras() {
    return [
      const SizedBox(height: 12),

      const Text('档位', style: TextStyle(color: AppColors.faint, fontSize: 12)),
      const SizedBox(height: 5),
      Row(
        children: [
          Expanded(
            child: _autoRadio(
              key: const ValueKey('run-tiering-jev'),
              label: '交给 Jev',
              detail: 'Jev 看每条消息的难度挑线路和模型，线路不用标注',
              selected: _tiering == RunTiering.jev,
              onTap: () => setState(() {
                _tiering = RunTiering.jev;
                _autoError = '';
              }),
            ),
          ),
          const SizedBox(width: 8),
          Expanded(
            child: _autoRadio(
              key: const ValueKey('run-tiering-manual'),
              label: '我自己标',
              detail: '每条线路标 简单 / 中等 / 复杂',
              selected: _tiering == RunTiering.manual,
              onTap: () => setState(() {
                _tiering = RunTiering.manual;
                _autoError = '';
              }),
            ),
          ),
        ],
      ),
      const SizedBox(height: 8),
      Text(
        _tiering == RunTiering.jev ? '线路和模型交给 Jev，无需手动标档。' : '为每条线路标注简单、中等或复杂。',
        style: const TextStyle(
          color: AppColors.muted,
          fontSize: 12,
          height: 1.5,
        ),
      ),
      const SizedBox(height: 10),
      _jevRow(),
    ];
  }

  Widget _jevRow() {
    final ready = _rowPoolsReady;
    return Container(
      key: const ValueKey('run-jev-status'),
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: ready ? const Color(0xFFf4f8fd) : const Color(0xFFfff6e8),
        border: Border.all(
          color: ready ? const Color(0xFFdce6f1) : const Color(0xFFf0c98a),
        ),
        borderRadius: BorderRadius.circular(12),
      ),
      child: Text(
        ready
            ? 'Jev（判断消息难度的小模型）已就绪 · 更换'
            : '先配置 Jev（判断消息难度的小模型，网关 / key 在 Air 的自动挑选里设置）',
        style: TextStyle(
          color: ready ? AppColors.muted : const Color(0xFFa85a25),
          fontSize: 11.5,
          height: 1.35,
        ),
      ),
    );
  }

  /// Jev 的就绪状态：池子里原本带着 routing 块（说明配过网关）就算就绪。
  bool get _rowPoolsReady => _seededRouting != null;

  // ── 智能切换 ──────────────────────────────────────────────────────────

  static const List<(int, String)> _smartReevalChoices = [
    (0, 'runConfigSmartReevalEveryTurn'),
    (3600000, 'runConfigSmartReevalEveryHour'),
    (86400000, 'runConfigSmartReevalEveryDay'),
    (604800000, 'runConfigSmartReevalEveryWeek'),
  ];

  List<Widget> _autoSmartExtras() {
    return [
      const SizedBox(height: 12),
      Text(
        t('runConfigSmartPrefLabel'),
        style: const TextStyle(color: AppColors.faint, fontSize: 12),
      ),
      const SizedBox(height: 5),
      Row(
        children: [
          for (final (value, key) in const [
            ('quality', 'runConfigSmartPrefQuality'),
            ('balanced', 'runConfigSmartPrefBalanced'),
            ('quota_saver', 'runConfigSmartPrefSaver'),
          ]) ...[
            if (value != 'quality') const SizedBox(width: 8),
            Expanded(
              child: _autoRadio(
                key: ValueKey('run-smart-pref-$value'),
                label: t(key),
                detail: t('${key}Hint'),
                selected: _smartPreference == value,
                onTap: () => setState(() {
                  _smartPreference = value;
                  _autoError = '';
                }),
              ),
            ),
          ],
        ],
      ),
      const SizedBox(height: 12),
      Text(
        t('runConfigSmartEvalLabel'),
        style: const TextStyle(color: AppColors.faint, fontSize: 12),
      ),
      const SizedBox(height: 5),
      Row(
        children: [
          for (final (value, key) in const [
            ('aux', 'runConfigSmartEvalAssistant'),
            ('jev', 'runConfigSmartEvalJev'),
            ('local', 'runConfigSmartEvalLocal'),
          ]) ...[
            if (value != 'aux') const SizedBox(width: 8),
            Expanded(
              child: _autoRadio(
                key: ValueKey('run-smart-eval-$value'),
                label: t(key),
                detail: t('${key}Hint'),
                selected: _smartEvaluator == value,
                onTap: () => setState(() {
                  _smartEvaluator = value;
                  _autoError = '';
                }),
              ),
            ),
          ],
        ],
      ),
      const SizedBox(height: 8),
      Text(
        t('${_smartEvalLabelKey(_smartEvaluator)}Hint'),
        style: const TextStyle(
          color: AppColors.muted,
          fontSize: 12,
          height: 1.5,
        ),
      ),
      if (_smartEvaluator != 'local') ...[
        const SizedBox(height: 12),
        Text(
          t('runConfigSmartRulesLabel'),
          style: const TextStyle(color: AppColors.faint, fontSize: 12),
        ),
        const SizedBox(height: 5),
        TextField(
          key: const ValueKey('run-smart-rules'),
          controller: _smartRulesCtrl,
          onChanged: (_) => _smartRulesEdited = true,
          maxLength: 1000,
          maxLines: 3,
          minLines: 2,
          style: const TextStyle(color: AppColors.text, fontSize: 12.5),
          decoration: runConfigInputDecoration(
            hint: t('runConfigSmartRulesPlaceholder'),
          ),
        ),
        Text(
          t('runConfigSmartRulesHint'),
          style: const TextStyle(
            color: AppColors.faint,
            fontSize: 11,
            height: 1.35,
          ),
        ),
      ],
      const SizedBox(height: 12),
      Text(
        t('runConfigSmartReevalLabel'),
        style: const TextStyle(color: AppColors.faint, fontSize: 12),
      ),
      const SizedBox(height: 5),
      DropdownButtonFormField<int>(
        key: const ValueKey('run-smart-reeval'),
        value: _smartReevalChoices.any(
          (choice) => choice.$1 == _reevalIntervalMs,
        )
            ? _reevalIntervalMs
            : 86400000,
        isExpanded: true,
        dropdownColor: AppColors.panel,
        decoration: runConfigInputDecoration(),
        items: [
          for (final (ms, key) in _smartReevalChoices)
            DropdownMenuItem(value: ms, child: Text(t(key))),
        ],
        onChanged: (value) => setState(() {
          _reevalIntervalMs = value ?? kSmartDefaultReevalIntervalMs;
        }),
      ),
      const SizedBox(height: 12),
      Text(
        t('runConfigSmartPoolModeLabel'),
        style: const TextStyle(color: AppColors.faint, fontSize: 12),
      ),
      const SizedBox(height: 5),
      Row(
        children: [
          Expanded(
            child: _autoRadio(
              key: const ValueKey('run-smart-poolmode-exclude'),
              label: t('runConfigPoolModeExclude'),
              detail: t('runConfigPoolModeExcludeHint'),
              selected: _smartPoolMode == 'exclude',
              onTap: () => setState(() {
                _smartPoolMode = 'exclude';
                _autoError = '';
              }),
            ),
          ),
          const SizedBox(width: 8),
          Expanded(
            child: _autoRadio(
              key: const ValueKey('run-smart-poolmode-include'),
              label: t('runConfigPoolModeInclude'),
              detail: t('runConfigPoolModeIncludeHint'),
              selected: _smartPoolMode == 'include',
              onTap: () => setState(() {
                _smartPoolMode = 'include';
                _autoError = '';
              }),
            ),
          ),
        ],
      ),
      const SizedBox(height: 10),
      Text(
        t('runConfigSmartAiFullNote'),
        style: const TextStyle(
          color: AppColors.muted,
          fontSize: 12,
          height: 1.5,
        ),
      ),
      if (_smartPoolMode == 'exclude') ...[
        const SizedBox(height: 12),
        Text(
          t('runConfigSmartExcludeLabel'),
          style: const TextStyle(color: AppColors.faint, fontSize: 12),
        ),
        const SizedBox(height: 4),
        ..._autoSmartExcludeRows(),
      ],
    ];
  }

  String _smartEvalLabelKey(String evaluator) => switch (evaluator) {
    'jev' => 'runConfigSmartEvalJev',
    'local' => 'runConfigSmartEvalLocal',
    _ => 'runConfigSmartEvalAssistant',
  };

  /// 「排除线路」的候选：面板里当前可用的全部原始线路（已在目录里的）。
  /// 同一条线路按 `车道:线路` 去重，行本身与其它线路池一样只有 id/车道。
  List<RunPoolRow> _autoSmartAvailableRows() {
    final out = <RunPoolRow>[];
    final seen = <String>{};
    for (final lane in kAutoLanes) {
      final cli = tryParseCli(lane);
      if (cli == null || !_available(cli)) continue;
      if (!(cli.supportsProvider || vendorOnlyClis.contains(lane))) continue;
      final cached = _pool.cached(lane);
      final pool = cached ??
          (cliFamilyOf(lane) == cliFamilyOf(widget.cli.name)
              ? widget.providers
              : const <Map<String, dynamic>>[]);
      for (final provider in pool) {
        if (provider['builtinSource'] == true) continue;
        final id = (provider['id'] ?? '').toString().trim();
        if (id.isEmpty) continue;
        final openCodeNative = isOpenCodeNativeProvider(id);
        final vendorNative = isVendorNativeProvider(id);
        // OpenCode 车道只列它自己的原生线路；自持目录车道只列厂商原生线路；
        // 其余车道只列托管线路 —— 和 Web collectPrimarySmartLines 一致。
        if (lane == 'opencode') {
          if (!openCodeNative) continue;
        } else if (vendorOnlyClis.contains(lane)) {
          if (!vendorNative) continue;
        } else if (openCodeNative || vendorNative) {
          continue;
        }
        if (!seen.add('$lane:$id')) continue;
        out.add(
          RunPoolRow(
            lane: lane,
            providerId: id,
            agyAccountId: widget.agyAccountId,
            autoModel: true,
          ),
        );
      }
    }
    return out;
  }

  /// 当前线路池：排除模式 = 已 seed 的池子并入目录里的全部原始线路（官方预设
  /// 的空候选靠它展开）；手动指定 = 只用池子里现有的行。
  List<RunPoolRow> _autoSmartRows() {
    if (_smartPoolMode == 'include') {
      return _rows.where((row) => !_pool.blocked(row.providerId)).toList();
    }
    final out = <RunPoolRow>[];
    final seen = <String>{};
    void add(RunPoolRow row) {
      if (_pool.blocked(row.providerId)) return;
      if (seen.add('${row.lane}:${row.providerId}')) out.add(row);
    }

    for (final row in _rows) {
      add(row);
    }
    for (final row in _autoSmartAvailableRows()) {
      add(row);
    }
    return out;
  }

  bool _autoSmartExcluded(RunPoolRow row) =>
      _smartExcluded.contains(row.providerId) ||
      _smartExcluded.contains('${row.lane}:${row.providerId}');

  List<Widget> _autoSmartExcludeRows() {
    final available = _autoSmartRows();
    if (available.isEmpty) {
      return [
        Padding(
          padding: const EdgeInsets.symmetric(vertical: 6),
          child: Text(
            t('runConfigExcludeEmpty'),
            style: const TextStyle(color: AppColors.muted, fontSize: 12),
          ),
        ),
      ];
    }
    return [
      for (final row in available)
        CheckboxListTile(
          key: Key('run-smart-exclude-${row.id}'),
          dense: true,
          contentPadding: EdgeInsets.zero,
          controlAffinity: ListTileControlAffinity.leading,
          value: !_autoSmartExcluded(row),
          title: Text(
            '${_autoRowName(row)} · ${cliChoiceLabel(row.lane)}',
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: const TextStyle(color: AppColors.text, fontSize: 12.5),
          ),
          subtitle: Text(
            _autoSmartExcluded(row)
                ? t('runConfigExcludeStateOff')
                : t('runConfigExcludeStateOn'),
            style: const TextStyle(color: AppColors.faint, fontSize: 10.5),
          ),
          onChanged: (on) => setState(() {
            final key = '${row.lane}:${row.providerId}';
            if (on == true) {
              _smartExcluded.removeWhere(
                (item) => item == key || item == row.providerId,
              );
            } else {
              _smartExcluded.add(key);
            }
            _autoError = '';
          }),
        ),
    ];
  }

  /// 智能切换下的只读线路池：全部原始线路 − 已排除。
  List<Widget> _autoSmartReadonlyRows() {
    final active = _order == RunPickOrder.smart && _smartPoolMode == 'exclude'
        ? _autoSmartRows().where((row) => !_autoSmartExcluded(row)).toList()
        : _autoSmartRows();
    if (active.isEmpty) {
      return [
        const Padding(
          padding: EdgeInsets.symmetric(vertical: 10),
          child: Text(
            '没有可用的线路',
            style: TextStyle(color: AppColors.muted, fontSize: 12),
          ),
        ),
      ];
    }
    return [
      for (final row in active)
        Padding(
          padding: const EdgeInsets.only(bottom: 6),
          child: Container(
            key: Key('run-smart-pool-row-${row.id}'),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
            decoration: BoxDecoration(
              color: const Color(0xFFf4f8fd),
              border: Border.all(color: const Color(0xFFdce6f1)),
              borderRadius: BorderRadius.circular(12),
            ),
            child: Row(
              children: [
                Expanded(
                  child: Text(
                    _autoRowName(row),
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: AppColors.text,
                      fontSize: 12.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
                const SizedBox(width: 8),
                Text(
                  cliChoiceLabel(row.lane),
                  style: const TextStyle(color: AppColors.faint, fontSize: 10.5),
                ),
              ],
            ),
          ),
        ),
    ];
  }

  // ── 线路池 ────────────────────────────────────────────────────────────

  List<Widget> _autoRows() {
    // 智能切换：线路与模型都由 AI 决定，池子只是一份只读清单。
    if (_order == RunPickOrder.smart) return _autoSmartReadonlyRows();
    if (_rows.isEmpty) {
      return [
        const Padding(
          padding: EdgeInsets.symmetric(vertical: 10),
          child: Text(
            '池子还是空的，先添加线路',
            style: TextStyle(color: AppColors.muted, fontSize: 12),
          ),
        ),
      ];
    }
    final out = <Widget>[];
    for (var index = 0; index < _rows.length; index += 1) {
      out.add(_autoRow(index));
    }
    return out;
  }

  Widget _autoRow(int index) {
    final row = _rows[index];
    final hasProblem = row.problem != null;
    final limitDetail = _autoRowLimitDetail(row);
    return Padding(
      padding: const EdgeInsets.only(bottom: 8),
      child: Container(
        key: Key('run-pool-row-${row.id}'),
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(
          color: hasProblem ? const Color(0xFFFFF6E8) : const Color(0xFFf4f8fd),
          border: Border.all(
            color: hasProblem
                ? const Color(0xFFF0C98A)
                : const Color(0xFFdce6f1),
          ),
          borderRadius: BorderRadius.circular(12),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                _laneChip(row),
                const SizedBox(width: 6),
                Expanded(
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        _autoRowName(row),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          color: AppColors.text,
                          fontSize: 12.5,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      // 池子里这一行的额度/余额，小字副行；没数据时不画，
                      // 行高和以前完全一致。
                      if (limitDetail.isNotEmpty)
                        Padding(
                          padding: const EdgeInsets.only(top: 1),
                          child: Text(
                            limitDetail,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(
                              color: AppColors.faint,
                              fontSize: 10.5,
                            ),
                          ),
                        ),
                    ],
                  ),
                ),
                _rowIcon(
                  icon: Icons.keyboard_arrow_up_rounded,
                  tooltip: '上移',
                  onTap: index == 0
                      ? null
                      : () => setState(() {
                          final moved = _rows.removeAt(index);
                          _rows.insert(index - 1, moved);
                        }),
                ),
                _rowIcon(
                  icon: Icons.keyboard_arrow_down_rounded,
                  tooltip: '下移',
                  onTap: index == _rows.length - 1
                      ? null
                      : () => setState(() {
                          final moved = _rows.removeAt(index);
                          _rows.insert(index + 1, moved);
                        }),
                ),
                _rowIcon(
                  icon: Icons.close_rounded,
                  tooltip: '移出池子',
                  onTap: () => setState(() => _rows.removeAt(index)),
                ),
              ],
            ),
            const SizedBox(height: 6),
            _rowModelPicker(index),
            if ((tryParseCli(row.lane)?.effortOptionsForModel(row.model, agyAccountId: widget.agyAccountId) ?? []).isNotEmpty)
              DropdownButtonFormField<String>(
                key: Key('run-pool-effort-${row.id}'),
                value: row.selectedEffort ?? '',
                decoration: runConfigInputDecoration(),
                isExpanded: true,
                items: [
                  const DropdownMenuItem(value: '', child: Text('推理强度（跟随会话）')),
                  for (final (value, label) in effortRungsFor(tryParseCli(row.lane)!, row.model, widget.agyAccountId))
                    if (value.isNotEmpty) DropdownMenuItem(value: value, child: Text(label)),
                ],
                onChanged: (value) => setState(() => row.effort = value ?? ''),
              ),
            if (_supportsWorkflow(tryParseCli(row.lane), row.providerId, row.model))
              SwitchListTile(title: const Text('Claude 动态工作流'), value: row.claudeWorkflow,
                onChanged: (value) => setState(() => row.claudeWorkflow = value)),
            // 「我自己标」才有一行 简单/中等/复杂；「交给 Jev」的档位由价格表算，
            // 面板上不标（标了也会被服务端当成两者同时存在拒掉）。
            if (_tiering == RunTiering.manual) ...[
              const SizedBox(height: 6),
              _rowTierPicker(row),
            ],
            if (hasProblem) ...[
              const SizedBox(height: 4),
              Text(
                '⚠ ${row.problem}',
                key: Key('run-pool-row-problem-${row.id}'),
                style: const TextStyle(
                  color: Color(0xFFa85a25),
                  fontSize: 11,
                  height: 1.35,
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }

  String _autoRowName(RunPoolRow row) {
    final vendor = vendorNativeProviderOf(row.providerId);
    if (vendor.isNotEmpty) {
      for (final p in _poolFor(row.lane)) {
        if (p['id'] == row.providerId) {
          return p['name']?.toString() ??
              vendorNativeProviderDisplayName(vendor);
        }
      }
      return vendorNativeProviderDisplayName(vendor);
    }
    if (isOpenCodeNativeProvider(row.providerId)) {
      final native = openCodeNativeProviderOf(row.providerId);
      for (final p in _poolFor(row.lane)) {
        if (p['id'] == row.providerId) return p['name']?.toString() ?? native;
      }
      return openCodeNativeProviderDisplayName(native);
    }
    return runLineName(row.providerId, _poolFor(row.lane));
  }

  /// 池子里这一行线路的额度/余额摘要（`providerLimitDetail` 的产物）。原生
  /// OpenCode 线路没有 provider、目录里也查不到的线路（已删/写错）都没有额度，
  /// 返回空串 —— 调用方据此不画副行。
  String _autoRowLimitDetail(RunPoolRow row) {
    if (isOpenCodeNativeProvider(row.providerId)) return '';
    if (isVendorNativeProvider(row.providerId)) return '';
    for (final p in _poolFor(row.lane)) {
      if (p['id'] == row.providerId) return providerLimitDetail(p);
    }
    return '';
  }

  Widget _rowIcon({
    required IconData icon,
    required String tooltip,
    required VoidCallback? onTap,
  }) {
    return IconButton(
      onPressed: onTap,
      tooltip: tooltip,
      icon: Icon(icon, size: 16),
      color: AppColors.muted,
      disabledColor: AppColors.faint.withValues(alpha: 0.4),
      padding: EdgeInsets.zero,
      constraints: const BoxConstraints(minWidth: 26, minHeight: 26),
      splashRadius: 14,
    );
  }

  /// 行首那颗车道 chip：点开是这个行能挂到的车道菜单，跑不了的车道灰着并说明理由。
  Widget _laneChip(RunPoolRow row) {
    return PopupMenuButton<String>(
      key: Key('run-pool-lane-${row.id}'),
      tooltip: '换车道',
      color: AppColors.panel,
      onSelected: (lane) => setState(() {
        if (row.lane != lane) row.effort = '';
        row.lane = lane;
        _autoError = '';
      }),
      itemBuilder: (context) {
        final lanes = _compatibleLanes(row);
        return [
          for (final lane in kAutoLanes)
            PopupMenuItem<String>(
              value: lane,
              enabled: lanes.contains(lane) && lane != row.lane,
              child: Row(
                children: [
                  Text(
                    cliChoiceLabel(lane),
                    style: TextStyle(
                      color: lanes.contains(lane)
                          ? AppColors.text
                          : AppColors.faint,
                      fontSize: 12.5,
                    ),
                  ),
                  // 跑不了的说为什么；跑得了但这条车道要自带端点（zcode / kimi），
                  // 也把「需要 baseUrl + token」摆出来 —— 那不是拦路石，是提醒。
                  if (_laneHint(lane, lanes.contains(lane)).isNotEmpty) ...[
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        _laneHint(lane, lanes.contains(lane)),
                        style: const TextStyle(
                          color: AppColors.faint,
                          fontSize: 10.5,
                        ),
                      ),
                    ),
                  ],
                ],
              ),
            ),
        ];
      },
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
        decoration: BoxDecoration(
          color: cliBrandColor(
            tryParseCli(row.lane) ?? widget.cli,
          ).withValues(alpha: 0.15),
          borderRadius: BorderRadius.circular(4),
        ),
        child: Text(
          cliChoiceLabel(row.lane),
          style: TextStyle(
            color: cliBrandColor(tryParseCli(row.lane) ?? widget.cli),
            fontSize: 10,
            fontWeight: FontWeight.w700,
          ),
        ),
      ),
    );
  }

  /// 这条线路能挂到的车道。协议从任一已加载的池里读；读不到（还没取过）就按
  /// 原生/未知处理 —— OpenCode 原生只有 opencode，未知协议只有 opencode。
  List<String> _compatibleLanes(RunPoolRow row) {
    if (isOpenCodeNativeProvider(row.providerId)) return const ['opencode'];
    final vendor = vendorNativeProviderOf(row.providerId);
    if (vendor.isNotEmpty) return [vendor];
    for (final lane in {row.lane, ...kAutoLanes}) {
      final provider = _providerMap(lane, row.providerId);
      if (provider != null) return lanesForLine(provider);
    }
    return lanesForLine({'id': row.providerId});
  }

  String _laneBlockReason(String lane) {
    if (kLaneNeedsEndpoint.contains(lane)) return '需要 baseUrl + token';
    if (!_available(tryParseCli(lane) ?? widget.cli)) return '未安装';
    return '协议不兼容';
  }

  /// 车道菜单里那一行小字：跑不了的说为什么；跑得了但要自带端点（zcode / kimi）
  /// 的也提醒一句，剩下的空着。
  String _laneHint(String lane, bool compatible) {
    if (!compatible) return _laneBlockReason(lane);
    return kLaneNeedsEndpoint.contains(lane) ? '需要 baseUrl + token' : '';
  }

  Widget _rowModelPicker(int index) {
    final row = _rows[index];
    final cli = tryParseCli(row.lane) ?? widget.cli;
    final choices = runModelChoices(
      cli,
      row.providerId,
      _poolFor(row.lane),
      agyAccountId: widget.agyAccountId,
    ).where((m) => m.trim().isNotEmpty).toList();
    final autoAllowed = _order == RunPickOrder.difficulty;
    final value = row.autoModel
        ? '__auto__'
        : (choices.contains(row.model)
              ? row.model
              : (row.model.isEmpty ? '' : '__custom__'));
    return DropdownButtonFormField<String>(
      key: Key('run-pool-model-${row.id}'),
      value: value,
      isExpanded: true,
      dropdownColor: AppColors.panel,
      decoration: runConfigInputDecoration(),
      style: Theme.of(
        context,
      ).textTheme.bodyMedium?.copyWith(color: AppColors.text, fontSize: 12.5),
      items: [
        const DropdownMenuItem(value: '', child: Text('线路默认')),
        if (autoAllowed)
          const DropdownMenuItem(value: '__auto__', child: Text('自动（Jev 挑）')),
        ...choices.map(
          (m) => DropdownMenuItem(
            value: m,
            child: Text(
              runModelOptionLabel(cli, row.providerId, m, _poolFor(row.lane)),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
          ),
        ),
        DropdownMenuItem(
          value: '__custom__',
          child: Text(
            row.model.isNotEmpty &&
                    !choices.contains(row.model) &&
                    !row.autoModel
                ? '自定义…（${row.model}）'
                : '自定义…',
          ),
        ),
      ],
      onChanged: (v) => setState(() {
        row.autoModel = v == '__auto__';
        if (v == '__auto__') {
          row.model = '';
        } else if (v == '__custom__') {
          row.model = row.model.isEmpty ? '' : row.model;
        } else {
          row.model = v ?? '';
        }
        row.effort = row.selectedEffort ?? '';
      }),
    );
  }

  /// 「我自己标」：一行一条线路的档位。空档（没点过）会按模型名猜一次，这里
  /// 点过就固定下来（web 的 dataset.rung vs dataset.value）。
  Widget _rowTierPicker(RunPoolRow row) {
    const labels = ['简单', '中等', '复杂'];
    return Row(
      children: [
        for (var i = 0; i < labels.length; i += 1) ...[
          if (i > 0) const SizedBox(width: 6),
          Expanded(
            child: _segmentedButton(
              key: Key('run-pool-tier-${row.id}-${i + 1}'),
              label: labels[i],
              selected: row.markedTier == i + 1,
              onTap: () => setState(() {
                row.markedTier = i + 1;
                _autoError = '';
              }),
            ),
          ),
        ],
      ],
    );
  }

  // ── 添加线路 ──────────────────────────────────────────────────────────

  Widget _autoAddLine() {
    return Align(
      alignment: Alignment.centerLeft,
      child: TextButton.icon(
        key: const ValueKey('run-add-line'),
        onPressed: _openAddLine,
        icon: const Icon(Icons.add_rounded, size: 16),
        label: const Text('添加线路'),
        style: TextButton.styleFrom(
          padding: const EdgeInsets.symmetric(horizontal: 6),
          minimumSize: const Size(0, 32),
          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        ),
      ),
    );
  }

  Future<void> _openAddLine() async {
    final picked = await showModalBottomSheet<RunPoolRow>(
      context: context,
      isScrollControlled: true,
      backgroundColor: AppColors.panel,
      shape: const RoundedRectangleBorder(
        borderRadius: BorderRadius.vertical(top: Radius.circular(18)),
      ),
      builder: (_) =>
          _AddLineSheet(pool: _pool, rows: _rows, available: _available, agyAccountId: widget.agyAccountId),
    );
    if (picked == null || !mounted) return;
    setState(() => _rows.add(picked));
  }

  // ── 更多 ──────────────────────────────────────────────────────────────

  Widget _autoMoreToggle() {
    return Align(
      alignment: Alignment.centerLeft,
      child: TextButton(
        key: const ValueKey('run-auto-more-toggle'),
        onPressed: () => setState(() => _autoMore = !_autoMore),
        style: TextButton.styleFrom(
          padding: const EdgeInsets.symmetric(horizontal: 4),
          minimumSize: const Size(0, 32),
          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        ),
        child: Text(
          '${_autoMore ? '▾' : '▸'} 更多',
          style: const TextStyle(color: AppColors.muted, fontSize: 12),
        ),
      ),
    );
  }

  List<Widget> _autoMoreSection() {
    final usable = _rows.where((row) => row.sendable).length;
    // The attempt budget is the number of sendable lines: the runtime keeps
    // switching until all of them have failed. It is not a user choice, so the
    // control is a single derived, non-interactive value.
    final attempts = usable < 2 ? 2 : usable;
    return [
      const SizedBox(height: 4),
      const Text(
        '最多尝试几条（按线路数自动）',
        style: TextStyle(color: AppColors.faint, fontSize: 12),
      ),
      const SizedBox(height: 5),
      Row(
        children: [
          Expanded(
            child: _segmentedButton(
              key: Key('run-max-attempts-$attempts'),
              label: '$attempts',
              selected: true,
              onTap: () {},
            ),
          ),
        ],
      ),
      const SizedBox(height: 8),
      SwitchListTile(
        key: const ValueKey('run-sticky'),
        value: _sticky,
        contentPadding: EdgeInsets.zero,
        title: const Text(
          '保持当前线路',
          style: TextStyle(color: AppColors.text, fontSize: 13),
        ),
        onChanged: (value) => setState(() => _sticky = value),
      ),
      SwitchListTile(
        key: const ValueKey('run-prefer-quota'),
        value: _preferQuota,
        contentPadding: EdgeInsets.zero,
        title: const Text(
          '额度不足时换用剩余最多的线路',
          style: TextStyle(color: AppColors.text, fontSize: 13),
        ),
        subtitle: const Text(
          '「额度不足」＝剩余额度低于 20%（用量超过 80%）。开启后，当前线路额度不足时自动换到'
          '剩余额度最多的线路，避免任务中途额度用尽被打断；其余时候按列表优先级选线。'
          '没有额度读数的线路不参与该判断。关闭后严格按列表优先级，只在额度用尽或请求失败时切换。',
          style: TextStyle(color: AppColors.muted, fontSize: 11, height: 1.35),
        ),
        onChanged: (value) => setState(() => _preferQuota = value),
      ),
    ];
  }
}

/// 「添加线路」选择器：可搜索、按 CLI 分组、只列能用的组合；已在池里的标 ✓ 且
/// 不可选。OpenCode 那一组只列它自己的原生线路 —— 别的协议它也能跑，但整份再抄
/// 一遍只是噪音，用一句说明带过。
class _AddLineSheet extends StatefulWidget {
  const _AddLineSheet({
    required this.pool,
    required this.rows,
    required this.available,
    this.agyAccountId,
  });

  final RunPoolService pool;
  final List<RunPoolRow> rows;
  final bool Function(SessionCli) available;
  final String? agyAccountId;

  @override
  State<_AddLineSheet> createState() => _AddLineSheetState();
}

class _AddLineSheetState extends State<_AddLineSheet> {
  final Map<String, List<Map<String, dynamic>>?> _pools = {};
  final Set<String> _failed = {};
  bool _loading = true;
  bool _allFailed = false;
  String _query = '';

  List<String> get _lanes => kAutoLanes.where((lane) {
    final cli = tryParseCli(lane);
    if (cli == null) return false;
    // 自持账号车道在自动池里有一条厂商原生线路。
    return (cli.supportsProvider || vendorOnlyClis.contains(cli.name)) &&
        widget.available(cli);
  }).toList();

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    setState(() {
      _loading = true;
      _allFailed = false;
      _failed.clear();
    });
    final lanes = _lanes;
    final results = await Future.wait([
      for (final lane in lanes) widget.pool.forCli(lane),
    ]);
    if (!mounted) return;
    var ok = 0;
    for (var i = 0; i < lanes.length; i += 1) {
      final result = results[i];
      if (result == null) {
        _failed.add(lanes[i]);
      } else {
        _pools[lanes[i]] = result;
        ok += 1;
      }
    }
    setState(() {
      _loading = false;
      _allFailed = ok == 0 && _failed.isNotEmpty;
    });
  }

  @override
  Widget build(BuildContext context) {
    final keyboardInset = MediaQuery.viewInsetsOf(context).bottom;
    final maxHeight = (MediaQuery.sizeOf(context).height - keyboardInset) * 0.9;
    return SafeArea(
      child: Padding(
        padding: EdgeInsets.only(bottom: keyboardInset),
        child: ConstrainedBox(
          constraints: BoxConstraints(maxHeight: maxHeight),
          child: Padding(
            padding: const EdgeInsets.fromLTRB(18, 16, 18, 18),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                const Text(
                  '添加线路',
                  style: TextStyle(
                    color: AppColors.text,
                    fontSize: 16,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 10),
                TextField(
                  key: const ValueKey('run-add-line-search'),
                  onChanged: (value) => setState(() => _query = value.trim()),
                  style: Theme.of(context).textTheme.bodyMedium?.copyWith(
                    color: AppColors.text,
                    fontSize: 13,
                  ),
                  decoration: runConfigInputDecoration(hint: '搜索线路'),
                ),
                const SizedBox(height: 10),
                Flexible(
                  child: ListView(
                    key: const ValueKey('run-add-line-list'),
                    shrinkWrap: true,
                    children: [
                      if (_loading)
                        const Padding(
                          padding: EdgeInsets.symmetric(vertical: 24),
                          child: Center(child: CircularProgressIndicator()),
                        )
                      else if (_allFailed)
                        Padding(
                          padding: const EdgeInsets.symmetric(vertical: 16),
                          child: Row(
                            children: [
                              const Expanded(
                                child: Text(
                                  '线路列表加载失败',
                                  style: TextStyle(
                                    color: AppColors.danger,
                                    fontSize: 12,
                                  ),
                                ),
                              ),
                              TextButton(
                                key: const ValueKey('run-add-line-retry'),
                                onPressed: _load,
                                child: const Text('重试'),
                              ),
                            ],
                          ),
                        )
                      else
                        ..._grouped(),
                    ],
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  List<Widget> _grouped() {
    final out = <Widget>[];
    final inPool = {
      for (final row in widget.rows) '${row.lane}\n${row.providerId}',
    };
    var groups = 0;
    for (final lane in _lanes) {
      final pool = _pools[lane];
      if (pool == null) continue;
      final nativeOnly = lane == 'opencode' || vendorNativeClis.contains(lane);
      final entries = pool.where((provider) {
        if (nativeOnly &&
            provider['nativeOpenCode'] != true &&
            provider['nativeVendor'] != true) {
          return false;
        }
        if (_query.isEmpty) return true;
        final name = (provider['name'] ?? provider['id'] ?? '').toString();
        return name.toLowerCase().contains(_query.toLowerCase());
      }).toList();
      if (entries.isEmpty) continue;
      // 分隔产品分组，让线路归属清晰可见。
      if (groups > 0) {
        out.add(
          const Divider(height: 13, thickness: 1, color: Color(0xFFe6eef7)),
        );
      }
      groups += 1;
      out.add(
        Padding(
          padding: const EdgeInsets.only(top: 10, bottom: 4),
          child: Row(
            children: [
              Text(
                cliChoiceLabel(lane),
                style: TextStyle(
                  color: cliBrandColor(tryParseCli(lane) ?? SessionCli.claude),
                  fontSize: 12,
                  fontWeight: FontWeight.w700,
                ),
              ),
              if (nativeOnly) ...[
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    lane == 'opencode'
                        ? '这里只列 OpenCode 自己的线路；上面的线路也都能跑'
                        : '这里只列 ${cliChoiceLabel(lane)} 自己的线路',
                    style: const TextStyle(
                      color: AppColors.faint,
                      fontSize: 10.5,
                    ),
                  ),
                ),
              ],
            ],
          ),
        ),
      );
      for (final provider in entries) {
        final id = provider['id']?.toString() ?? '';
        if (id.isEmpty) continue;
        final already = inPool.contains('$lane\n$id');
        // 额度/余额是「这条线路还值不值得选」的一部分，加线路时也摆出来；
        // 没有数据时整行和以前一模一样（不加副标题就不会变高）。
        final limitDetail = providerLimitDetail(provider);
        out.add(
          ListTile(
            key: Key('run-add-line-$lane-$id'),
            dense: true,
            contentPadding: EdgeInsets.zero,
            title: Text(
              (provider['name'] ?? id).toString(),
              style: TextStyle(
                color: already ? AppColors.faint : AppColors.text,
                fontSize: 13,
              ),
            ),
            subtitle: limitDetail.isEmpty
                ? null
                : Text(
                    limitDetail,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: AppColors.faint,
                      fontSize: 10.5,
                    ),
                  ),
            trailing: already
                ? const Text(
                    '✓ 已在池里',
                    style: TextStyle(color: AppColors.muted, fontSize: 11),
                  )
                : null,
            onTap: already
                ? null
                : () => Navigator.pop(
                    context,
                    RunPoolRow(lane: lane, providerId: id, agyAccountId: widget.agyAccountId),
                  ),
          ),
        );
      }
    }
    if (out.isEmpty) {
      out.add(
        const Padding(
          padding: EdgeInsets.symmetric(vertical: 16),
          child: Text(
            '没有可用线路',
            style: TextStyle(color: AppColors.muted, fontSize: 12),
          ),
        ),
      );
    }
    return out;
  }
}
