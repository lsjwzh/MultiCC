part of 'chat_provider.dart';

extension ProviderQuotaSync on ChatProvider {
  Future<void> _fetchArkQuota({bool force = false}) async {
    // Pinned to the baseUrl this query was issued for: a response that lands
    // after the provider moved on belongs to the previous plan/provider, and
    // writing it here used to repaint the old window under the new provider.
    final requestBaseUrl = _providerBaseUrl;
    if (_arkInFlightUrl == requestBaseUrl) return;
    if (!force &&
        _arkErrorAt != 0 &&
        _nowMs() - _arkErrorAt < ChatProvider._vendorQuotaBackoffMs) {
      return;
    }
    _arkInFlightUrl = requestBaseUrl;
    _arkLoading = true;
    _notifyQuotaChanged();
    final data = await _quota.fetchArkQuota(requestBaseUrl);
    // Only this query's own bookkeeping: if it was superseded by a query for
    // another host, that one owns the loading flag and will clear it.
    if (_arkInFlightUrl == requestBaseUrl) {
      _arkInFlightUrl = null;
      _arkLoading = false;
    }
    if (requestBaseUrl != _providerBaseUrl ||
        _providerSnapshotOwnsKind('ark', force: force, data: data)) {
      _notifyQuotaChanged();
      return;
    }
    if (data == null) {
      _arkErrorAt = _nowMs();
    } else {
      _arkErrorAt = 0;
      _arkQuota = data;
      if (data['status'] == 'ok') _persistRuntimeCache();
    }
    _notifyQuotaChanged();
  }

  Future<void> _fetchKimiQuota({bool force = false}) async {
    final requestBaseUrl = _providerBaseUrl;
    if (_kimiInFlightUrl == requestBaseUrl) return;
    if (!force &&
        _kimiErrorAt != 0 &&
        _nowMs() - _kimiErrorAt < ChatProvider._vendorQuotaBackoffMs) {
      return;
    }
    _kimiInFlightUrl = requestBaseUrl;
    _kimiLoading = true;
    _notifyQuotaChanged();
    final data = await _quota.fetchKimiQuota(
      kimiHostFromBaseUrl(requestBaseUrl),
    );
    if (_kimiInFlightUrl == requestBaseUrl) {
      _kimiInFlightUrl = null;
      _kimiLoading = false;
    }
    if (requestBaseUrl != _providerBaseUrl ||
        _providerSnapshotOwnsKind('kimi', force: force, data: data)) {
      _notifyQuotaChanged();
      return;
    }
    if (data == null) {
      _kimiErrorAt = _nowMs();
    } else {
      _kimiErrorAt = 0;
      _kimiQuota = data;
      if (data['status'] == 'ok') _persistRuntimeCache();
    }
    _notifyQuotaChanged();
  }

  /// provider 快照是否压制本槽取数（镜像 web 守卫）：自动刷新让位；用户点击
  /// (force) 的结果必须落槽，除非快照更新（WS 竞态）。
  bool _providerSnapshotOwnsKind(String kind, {required bool force, required Map<String, dynamic>? data}) {
    final s = _providerLimitSnapshot;
    if (s?['kind'] != kind) return false;
    if (!force) return true;
    final at = (s?['updatedAt'] as num?) ?? (s?['fetchedAt'] as num?) ?? 0;
    return data?['status'] == 'ok' && at > ((data?['fetchedAt'] as num?) ?? 0);
  }

  void _setAgyAccountId(String? accountId, {bool refreshIfChanged = true}) {
    final next = (accountId ?? '').trim();
    if (next == _agyAccountId) return;
    _agyAccountId = next;
    _agyRevision += 1;
    _agyInFlight = false;
    _agyLoading = false;
    _agyErrorAt = 0;
    _agyQuota = null;
    if (refreshIfChanged && _cli == SessionCli.agy) {
      unawaited(refreshAgyQuota());
    }
  }

  Future<void> _syncAgyAccountAndRefresh({bool onlyIfChanged = false}) async {
    final sid = executionSessionName;
    if (sid.isEmpty) {
      if (!onlyIfChanged) await refreshAgyQuota();
      return;
    }
    final prev = _agyAccountId;
    try {
      final acct = await _quota.fetchSessionAgyAccountId(sid);
      if (_disposed || sid != executionSessionName) return;
      _setAgyAccountId(acct, refreshIfChanged: false);
    } catch (_) {
      if (_disposed || sid != executionSessionName) return;
    }
    if (!onlyIfChanged || _agyAccountId != prev) {
      await refreshAgyQuota();
    }
  }

  /// 供应商快照属于账号，不属于一轮对话；只接受当前线路及更新的版本。
  bool applyProviderLimitSnapshot(Map<String, dynamic> data) {
    if (data['providerId'] != _providerLimitId ||
        data['appType'] != _providerLimitAppType || data['bar'] is! Map) {
      return false;
    }
    final previous = (_providerLimitSnapshot?['updatedAt'] as num?) ?? 0;
    final updated = (data['updatedAt'] as num?) ?? 0;
    if (updated < previous) return false;
    _providerLimitSnapshot = data;
    final response = <String, dynamic>{
      'status': 'ok', 'fetchedAt': data['fetchedAt'], 'bar': data['bar'],
    };
    if (data['kind'] == 'ark') {
      _arkQuota = response;
    } else if (data['kind'] == 'kimi') {
      _kimiQuota = response;
    } else if (_cli.isClaudeFamily && isClaudeProviderBaseUrl(_providerBaseUrl) &&
        (data['dto'] as Map?)?['kind'] == 'window') {
      _claudeUsage = response;
      _activeProviderLimit = null;
    } else {
      if (_claudeUsage != null && identical(_claudeUsage!['bar'], data['bar'])) {
        _claudeUsage = null;
      }
      _activeProviderLimit = data;
    }
    _notifyQuotaChanged();
    return true;
  }

  Future<void> _fetchActiveProviderLimit(
    int revision,
    String appType,
    String providerId,
  ) async {
    final inFlightKey = '$revision:$appType:$providerId';
    if (_providerLimitInFlightKey == inFlightKey) return;
    _providerLimitInFlightKey = inFlightKey;
    try {
      final cached = await _quota.fetchProviderLimitSnapshot(appType, providerId);
      if (revision != _providerLimitRevision) return;
      if (cached != null && cached['type'] == 'provider_limit_updated' &&
          applyProviderLimitSnapshot(cached) && cached['stale'] != true) {
        return;
      }
      final data = await _quota.fetchProviderBalance(appType, providerId);
      if (revision != _providerLimitRevision ||
          appType != _providerLimitAppType ||
          providerId != _providerLimitId) {
        return;
      }
      // A failed query must NOT erase a good bar. The web's refreshProviderLimit
      // returns on failure without touching the bars, and the server answers a
      // transient upstream failure with its cached last-known-good bar for
      // exactly this reason; nulling it here (the old behavior) meant one 20s
      // timeout hid the chip until the user switched provider or CLI again.
      // Nothing is kept across an identity change: that path clears the field.
      if (data == null || data['ok'] != true) return;
      final snapshot = data['snapshot'];
      if (snapshot is Map) { applyProviderLimitSnapshot(Map<String, dynamic>.from(snapshot)); return; }
      if (_providerLimitSnapshot != null) return;
      _activeProviderLimit = data;
      _notifyQuotaChanged();
    } finally {
      if (_providerLimitInFlightKey == inFlightKey) {
        _providerLimitInFlightKey = null;
      }
    }
  }

}
