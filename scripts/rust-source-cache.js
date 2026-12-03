'use strict';

// Development/build tooling only. Packaged applications use their own addon.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { createHash } = require('node:crypto');
const { spawnSync } = require('node:child_process');

// include_str! inputs are executable source dependencies, not test fixtures.
const COMPILED_ASSETS = new Set([
  'native/addon/src/environment_doctor_prompt.txt',
  'native/addon/src/environment_doctor_tools.json',
  'native/addon/src/agent_resources/commander.json',
  'native/addon/src/doctor_tools_schema.json',
  'native/addon/src/provider_binding_catalog.json',
  'native/addon/src/router_tool_runtime/receipt.txt',
  'native/core/src/quota_bar_view/messages.json',
  'native/core/src/cli_efforts.json',
  'native/core/src/task_planning_status.json',
]);

function cacheRoot(repoRoot) {
  const result = spawnSync('git', ['-C', repoRoot, 'worktree', 'list', '--porcelain', '-z'],
    { encoding: 'utf8', timeout: 10_000 });
  const main = result.status === 0 && result.stdout.split('\0').find(item => item.startsWith('worktree '));
  if (main) return path.join(main.slice(9), 'data', 'rust-source');
  // Source archives have no primary worktree. Keep their cache outside the tree.
  const id = createHash('sha256').update(repoRoot).digest('hex').slice(0, 16);
  return path.join(os.homedir(), '.cache', 'multicc', 'rust-source', id);
}

function sourceFingerprint(repoRoot, env = process.env) {
  const hash = createHash('sha256').update('multicc-source-rust-v1\0');
  function walk(relative) {
    for (const entry of fs.readdirSync(path.join(repoRoot, relative), { withFileTypes: true })
      .sort((a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0)) {
      const rel = path.join(relative, entry.name);
      if (entry.isDirectory() && !['target', 'prebuilt'].includes(entry.name)) walk(rel);
      else if (entry.isFile() && (/\.rs$/.test(entry.name) || ['Cargo.toml', 'Cargo.lock', 'config.toml'].includes(entry.name)
        || COMPILED_ASSETS.has(rel.split(path.sep).join('/')))) {
        const body = fs.readFileSync(path.join(repoRoot, rel));
        hash.update(rel.split(path.sep).join('/') + '\0' + body.length + '\0').update(body);
      }
    }
  }
  walk('native');
  const cargoConfig = path.join(repoRoot, '.cargo/config.toml');
  hash.update('.cargo/config.toml\0');
  if (fs.existsSync(cargoConfig)) hash.update(fs.readFileSync(cargoConfig));
  for (const name of ['build-rust-kernels.js', 'rust-source-cache.js']) {
    hash.update(name + '\0').update(fs.readFileSync(path.join(repoRoot, 'scripts', name)));
  }
  const compilerEnv = new Set(['RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'MACOSX_DEPLOYMENT_TARGET',
    'CC', 'CXX', 'CFLAGS', 'CXXFLAGS', 'HOST_CFLAGS', 'HOST_CXXFLAGS', 'TARGET_CFLAGS', 'TARGET_CXXFLAGS']);
  for (const key of Object.keys(env)) {
    if (/^(?:CC|CXX|CFLAGS|CXXFLAGS)_/.test(key) || /^CARGO_TARGET_.*_(?:RUSTFLAGS|LINKER)$/.test(key)) compilerEnv.add(key);
  }
  for (const key of [...compilerEnv].sort()) {
    hash.update(key + '\0' + (env[key] || '') + '\0');
  }
  const profile = String(env.MULTICC_RUST_PROFILE || '').trim().toLowerCase();
  if (profile && profile !== 'release') {
    hash.update('MULTICC_RUST_PROFILE\0' + profile + '\0');
  }
  return hash.digest('hex').slice(0, 24);
}

function sourcePaths(repoRoot, env = process.env) {
  repoRoot = path.resolve(repoRoot);
  const fingerprint = sourceFingerprint(repoRoot, env);
  const root = cacheRoot(repoRoot);
  // One target directory per checkout keeps worktrees from replacing each
  // other's Cargo output. The final addon path is immutable per source hash.
  const checkout = createHash('sha256').update(repoRoot).digest('hex').slice(0, 16);
  return { fingerprint, prebuiltDir: path.join(root, fingerprint),
    targetDir: env.CARGO_TARGET_DIR || path.join(os.tmpdir(), 'multicc-rust-source-target', checkout) };
}

// Which source produced an addon: `<addon>.source.json` holds the source
// fingerprint and the sha256 of the exact bytes. A shared output directory can
// be overwritten by a build from another checkout, so a reader must check both
// that the record describes the file on disk and that it names today's source.
function provenancePath(file) {
  return `${file}.source.json`;
}

function fileSha256(file) {
  return createHash('sha256').update(fs.readFileSync(file)).digest('hex');
}

function writeProvenance(file, fingerprint) {
  const record = provenancePath(file);
  const temporary = `${record}.${process.pid}.tmp`;
  fs.writeFileSync(temporary, `${JSON.stringify({ fingerprint, sha256: fileSha256(file) })}\n`);
  fs.renameSync(temporary, record);
}

function builtFromSource(file, fingerprint) {
  try {
    const record = JSON.parse(fs.readFileSync(provenancePath(file), 'utf8'));
    return !!record && record.fingerprint === fingerprint && record.sha256 === fileSha256(file);
  } catch (_) {
    return false;
  }
}

function probeAddon(file, node = process.execPath, timeoutMs = 15_000) {
  if (!fs.existsSync(file)) return false;
  // A separate process avoids require() caching and contains invalid binaries.
  // The path rides an env var: the script is written to a temp file (see below),
  // so argv[1] is the script itself, not the addon.
  const script = `const a=require(process.env.MULTICC_PROBE_ADDON);
    if(['autoProviderRoutingHostApi','streamRouterApi','claudeSdkStreamApi','codexAppStreamApi','turnLedgerOwnerApi','turnHookInstallerApi','sessionAdminRouteApi','taskGoalApi','handoffEnvApi','serverProcessesApi'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['runtimeBridgePortsApi','secretsVaultApi','auxHttpApi','codexUsageApi','taskShellPortsApi','taskShellCodePath','eventPushPortsApi','signalPortsApi','signalLogTail','providerRouterRuntimeApi','providerRouterPortApi','providerOauthRecoveryApi','providerProxyGuardApi','providerStallWatchApi','cliKeyAccountsApi','cprHostApi','sessionPolicyApi','cliSwitchPortsApi','nativeSessionProbeAsync','lifecycleApi','sessionHibernationApi','cliSwitchStateApi','routerHostApi','routerToolRuntimeApi','secretToolsApi','memoRuntimeApi'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if([
      'skillConverterApi', 'providerManagementApi', 'officialAccountRoutesApi',
      'chatTurnDriver', 'createOrchestrationRouteHandlers', 'tuiHistoryApi', 'TuiRolloutReader', 'tuiProject',
      'sessionGitRuntimeApi', 'capturedRoutesApi', 'cliAuthRoutesApi', 'claudeOauthRoutesApi', 'accountCredentialReaderApi', 'quotaRoutesHostApi', 'balanceRoutesHostApi',
      'agentResourcesApi', 'vaultRoutesHostApi', 'sessionCreateRoutesApi',
      'sessionMemoryRoutesApi','sessionMemoryRuntimeApi','memoryBrowserApi',
      'taskReadModelHostApi','macosAgentProvisionApi','airSyncHostApi','airIndexHostApi','claudeEgressHost',
      'claudeOauthRefreshHost','orchestrationServicesApi','chatLifecycleApi','chatCoordinatorApi','chatRuntimeApi',
      'tailscaleFunnelHealthApi','sakuraFrpApi','apiErrorHostApi','channelHostApi','channelRegistryApi','pluginsRoutesApi','pluginCatalogApi','pluginInstallerApi',
      'docsRegistryHost','workspaceNotesApi','docsMemoryHostApi','folderMemoryHost','artifactIdFromRegistryUrl','retainedArtifactIds','retainedArtifactIdsAsync','claudeSdkFingerprint','claudeSdkLaneOptions',
      'officialImageBridgeRuntimeApi','sessionRecordListByDir','chatTableOperations','directoryRecordsApi','processProbeApi','batteryGuardApi','missingResumeRecoveryApi',
      'workspaceResidencyApi','egressIpPolicyApi','outboundSystemProxy','outboundPolicyInstance','outboundBypassUrl','modelConnectTimers',
      'usageLimitWiringApi','claudeBarState','quotaBarCacheApi','cliUsageHost','officialUsageApi','roleTokenHost',
      'limitRecorderApi','providerCacheApi','quotaGuardApi','quotaHistoryApi','virtualProviderHost',
      'observeProxyResponse','claudeQuotaHeaderHooks','accountCacheHost','claudeUsageQueueApi','gatewayProxyPeer','GatewayProxyReader','gatewayInternalPort','gatewayLifeline','startGatewayChatBridge','taskMigrationGate',
      'auditedSecretCall','replayHub','chatReplayRuntime','recordOwnerFacade','publicOrchestrationStore','createSqliteHostStore',
      'providerBindingMethods','providerDefaultsApi','providerErrorFields','secureRuntimePaths','runtimePrivatePath','runtimeAtomicText','hostEnvApi','globalProxyApi','authTicketProjection',
      'jsonCompressionHost','deliveryViewApi','orchestrationCorruptErrorClass','orchestrationSqliteErrorClasses','taskDistillHost',
      'providerQuotaRuntime','taskMemoryRecorder','refreshHealthStore','accountReaderApi','quotaSelfHealApi',
      'taskBoardDomainFacades','taskSearchApi','boardSearchSnapshot','boardLifecycleApi','boardRelocateApi','boardRetentionApi',
      'taskPlanningRoutesApi','taskBoardRuntimeCreate','taskBoardCoreApi','taskBoardStateApi','taskBoardProjectionApi','taskBoardLifecycleApi','taskBoardRoutePorts','taskBoardWorktreePorts','repoActorApi','gitServiceApi','tunnelMonitorApi','appPathsApi','sessionWorkHostApi','sessionWorkSchedulerApi','orchestrationRuntimeApi','orchestrationJsonApi','createNativeQueue','createOpencodeLimitResolver','openCodeCatalogApi','eventPolicyApi',
      'contextSelectionApi','monitorAdmissionApi','cliAdaptersApi','createCliProviderRegistry','providerSelectionDtoValue',
      'commandEnvelope','orchestrationCommandSync','codexMaterializeValue','codexStripOfficialEnv',
      'normalizeNativeError','turnStateApi','postTurnApi','finalizationApi',
      'quotaSourcesApi','quotaInitializeChromeError','taskOrchestrationApi','sessionQueriesApi','unattendedAdapterApi','priceTableApi','cliUpstreamHostApi','egressFetchHostApi','windowsUpdateHostApi','codexOfficialOauthApi','serverRestartHostApi','updateRunnerHostApi','shareRoutesHostApi','environmentDoctorApi','sessionGitHostApi',
      'adapterCompletionApi','createProviderInvocationFactory','createClaudeAdapter','createCodexAdapter',
      'createCodexExpAdapter','createAutoProviderHandoff','taskRelationsApi','taskStoreProgressApi',
      'turnLedgerApi','createCodexBackgroundEvents','accountSubscriptionValue','providerCredentialValue',
      'readProviderCliValue','wakeSyncResult','hostPromptsApi','pushNotificationApi','searchRankLive','RustNativeCounters',
      'openCodeModelsApi','agyModelsApi','agyCliCatalogRead','modelCatalogsHostApi','providerModelsApi',
      'providerRouterAdapterApi','nativeVendorApi','codexAccountCatalogApi','claudeModelListApi','officialProviderCatalogApi','relayModelCatalogApi',
      'voiceAsrApi','asrLocalApi','ttsServiceApi','voiceWordsScan','voiceConfigApi','voiceCorrectorApi','voiceLearnerApi','voiceMinerApi','voiceLaunchRegistryApi',
      'voiceGatewayDomainApi','voiceGatewayHostApi','voiceRuntimeHostApi','voiceSettingsHostApi','asrModelInstallerApi',
      'voiceSpeechValue','switchRouteResult','taskShellReferenceValue','taskShellContextApi',
      'openCodeFallbackLimit','createClassifyStateMachine'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['hostMessageSearchRuntime','hostRouterActiveTurn','hostHeartbeatWarning','hostReportProviderRouter','hostDirectoryMutationPorts','hostUserInputResolved',
      'hostTaskShellNotifications','providerLimitSyncApi',
      'hostClassifyWorkspacePorts','hostClassifyTurnPorts','hostClassifyTaskPorts','hostWorkspaceTaskViewPorts',
      'hostSessionProviderConfigPorts','hostAutoCliSwitchPorts','hostSessionProfilePorts',
      'hostShutdownStatus','hostPushMonitorCleanup',
      'hostSessionDeliveryPorts','hostFleetDirectoryPorts','hostConfigurationPorts',
      'hostTaskDeletionPorts','hostTaskBoardPorts',
      'hostTaskSessionPorts','hostTaskGraphPorts','hostSkillSyncDetached','createHostTaskHistoryRetention',
      'hostChatPostTurnPorts','hostDispatchProgressPorts','hostProductionQuestionPorts','hostUnattendedDelivery',
      'hostBackgroundRuntimePorts','hostServerCorePorts','hostAirCurrentTask',
      'hostCliAvailable','hostHeldTurnPorts','hostWatchdogPorts','hostWaitRuntimePorts',
      'proxyOutcomeApi','readCodexAuthFile','requestCodexUsageWithOptions','openCodeLimitResolverHost'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['turnProgressApi','monitorControlApi','processCloserApi','autoProviderPricingApi',
      'autoProviderPolicyApi','retryPolicyApi','sessionNoticesApi','networkPolicyApi',
      'sessionDtoApi','apiContractApi','subscribeProviderLimits','providerFindReferences',
      'RustDeliveryClassifier','codexProviderOfficialHome','codexProviderSanitizeHome','codexProxyConfigRequired',
      'assertCodexProxyConfigApplied','claudeRoutingEnv','claudeSettingsOverride','opencodeProcessError',
      'applyPreparedCliRelay','processSpawnArgs','isZcodeSessionId','repairZcodeSessionState',
      'createModelDefaultResolver','claudeQuotaValue','decodeSchedulerRecoveryEvents','providerInvocationProtocol',
      'providerRetryRouteOptions','codexAdapterCall','codexAppAdapterValue','codexBackgroundText'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(a.protocolVersion?.()!==1 || a.AIR_TODO_IGNORE_LIMIT!==500 || a.cprProtocolVersion?.()!==1 || typeof a.cprClaudeQuota!=='function' || typeof a.cprCreateExchange!=='function'
      || typeof a.voiceReadiness!=='function' || a.VOICE_NOT_READY!=='voice_not_ready' || typeof a.RustDatabase!=='function'
      || typeof a.buildSearchIndex!=='function' || typeof a.computeUsage!=='function'
      || typeof a.observeCodeFiles!=='function' || typeof a.RustWorkspaceRelease!=='function'
      || typeof a.windowsToolsDiscover!=='function' || typeof a.cliCatalog!=='function'
      || ['cliSupportsEffort','cliKnownEffort','cliCodexReasoningLevel','cliEffortCatalog','cliReloadEffortCatalog'].some(key=>typeof a[key]!=='function')
      || ['autoProviderLimitState','autoProviderChooseCandidate','autoProviderFailoverSafety','autoProviderPolicyFacts','providerErrorFacts','autoProviderFacts'].some(key=>typeof a[key]!=='function')
    || ['networkPolicyResolve','networkPolicyEnvEnabled','networkPolicyIsLoopbackHost','networkPolicyFindAvailablePort'].some(key=>typeof a[key]!=='function')
    || ['classifyVocabCatalog','parseClassifyResult','classifyVocabRequest','sessionWorkSelect',
      'scheduleSettleLive','scheduleLifecycleLive','scheduleFreezeLive','scheduleResolveLive',
      'scheduleCancelQueuedLive','scheduleEditQueuedLive','scheduleClaimLive',
      'scheduleInsertQueuedLive','scheduleNoteQueuedLive','operationAdmitLive',
      'waitCancelLive','waitResolveLive','outboxClaimLive',
      'orchestrationCanonicalize'].some(key=>typeof a[key]!=='function')
    || ['unattendedTag','unattendedNormalizeConfig','unattendedVerdictPrompt','unattendedParseVerdict','unattendedDecide','unattendedDecideFault','unattendedDecideClear','unattendedDeliveryRetryDecision','unattendedDecideTurnEnd','unattendedSelectQueued','unattendedDeferEvaluation','unattendedFaultInstruction'].some(key=>typeof a[key]!=='function')
    || ['turnStateCatalog','resolveTurnState','taskRoutingCatalog','taskRoutingRequest','eventsCatalog','eventsRequest','eventHostRequest','eventPatternString',
      'normalizeHostAttributionMode','planHostAttributionAction','taskCodeMint','taskCodeRestore','taskCodeLookup','taskCodeLabel'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['pushNotificationTables','pushNotificationKey','pushNotificationCopy','historyFrameApi','taskFramesApi','chatFitHistoryFrame','chatTaskStateFrame','auxVerdictStaleness','fanOutAuxVerdictStaleness','providerStore','providerRegistryService','providerAnthropicRoutingKeys','ccSwitchDatabaseApi','providerCredential','requestCodexUsage','readProviderCliCredential','accountSubscriptionPlan',
      'accountSubscriptionResult','queryAccountSubscription','RustProviderRequest','authorizeProviderRequest',
      'codexOfficialError','codexFindSessionIdJson','recordSecretAudit'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['turnLedgerVocabulary', 'turnLedgerNormalize', 'turnLedgerTransitionId', 'turnLedgerLiveness',
      'airDescribeIssue','airRecordStorageNotice','airTodoIgnoreKinds','airNormalizeIgnores','airTodoIgnoreRun',
      'airTaskListSpec','airNormalizeTaskIds','airStoredPins','RustAirTaskList',
      'searchDiversityCandidate','searchDiversityPick','confirmTurnEnd','searchNormalizeText','searchTokenize','searchBoardQueryTerms','searchIndexTokens','searchMatchGroups','searchMatchExpression']
      .some(key=>typeof a[key]!=='function') || a.SEARCH_MAX_MATCH_TERMS!==24 || a.SEARCH_MAX_PHRASE_BIGRAMS!==3
      || a.searchMatchExpression('缓存层')!=='("缓存" AND "存层")' || a.searchTokenize('缓存').get('缓')!==0.5) process.exit(1);
    if(['contextSelectionValue','contextSelectionTerms','contextSelectionRelevance','contextSelectionMinRelevance',
      'contextSelectionClipTokens','contextSelectionSelect','usageObservedCatalog',
      'usageObservedRequestValue'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(typeof a.sessionDtoRedactText!=='function' || a.sessionDtoRedactText('token=sample')!=='token=[redacted]') process.exit(1);
    if(['artifactReferenceIsArtifactId','artifactReferenceNormalizeRelativePath','artifactReferenceExtract'].some(key=>typeof a[key]!=='function')
      || a.artifactReferenceIsArtifactId('ab_CD-1')!==true || a.artifactReferenceIsArtifactId('a.b')!==false
      || a.artifactReferenceNormalizeRelativePath('a//')!=='a' || a.artifactReferenceNormalizeRelativePath('/a')!==null) process.exit(1);
    { const refs=a.artifactReferenceExtract(['/artifacts/ab_CD-1/a.png?x=1','https://h.test/artifacts/other']);
      if(refs.length!==1 || refs[0].artifactId!=='ab_CD-1' || refs[0].relativePath!=='a.png') process.exit(1); }
    if(['apiErrorFacts','apiErrorSignaturesQuoted','apiErrorPrepare','apiErrorNormalize',
      'apiErrorDecide','apiPolicyDecision','apiPolicyNormalized','apiErrorRetryNotice','apiErrorMetricToken','apiErrorIsErrorOnlyText',
      'apiErrorSplitTrailingEnvelope','apiErrorDetectEnvelope','apiErrorClaudeEnvelope',
      'apiErrorEnvelopeSourceFor','apiErrorIsKnownHarmlessStderrLine','apiErrorParseRetryAfter',
      'apiErrorResetAfterFromText'].some(key=>typeof a[key]!=='function')) process.exit(1);
    // An exported function is insufficient: Windows must be able to lock,
    // append and flush an audit record before this addon can run chat turns.
    const fs=require('node:fs'),os=require('node:os'),path=require('node:path');
    const auditRoot=fs.mkdtempSync(path.join(os.tmpdir(),'multicc-addon-audit-'));
    try {
      const file=path.join(auditRoot,'logs','audit.jsonl');
      const started=JSON.parse(a.recordSecretAudit(file,JSON.stringify({operation:'env_inject',phase:'started'})));
      a.recordSecretAudit(file,JSON.stringify({operation:'env_inject',phase:'completed',callId:started.callId}));
      const rows=fs.readFileSync(file,'utf8').trim().split('\\n').map(line=>JSON.parse(line));
      if(rows.length!==2 || rows[0].callId!==started.callId || rows[1].callId!==started.callId
        || rows[0].outcome!=='started' || rows[1].outcome!=='succeeded') throw Error('audit_preflight_failed');
    } finally { fs.rmSync(auditRoot,{recursive:true,force:true}); }
    if(a.taskStoreProtocolVersion?.()!==1 || a.taskDomainProtocolVersion?.()!==1
      || ['RustTaskStore','RustAirCardCache','RustTaskBoard','taskShellReference','taskShellInput','taskShellHostCall','taskDomain','taskDomainAsync','buildTaskRunContext','jsBridgeRoundTrip','jsBridgeJsonView','jsBridgeJsonRoundTrip'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(typeof a.RustAirCardCache.prototype.prepareAsync!=='function' || typeof a.RustAirCardCache.prototype.prepareBoardAsync!=='function') process.exit(1);
    const store=new a.RustTaskStore(':memory:');
    store.run(JSON.stringify({op:'set',kind:'task',id:'smoke',body:JSON.stringify({id:'smoke'})}));
    if(JSON.parse(store.run('{"op":"get","kind":"task","id":"smoke"}')).id!=='smoke') process.exit(1);
    store.run('{"op":"close"}');
    if(JSON.parse(a.taskDomain('{"op":"normalize","action":"createEmptyBoard"}')).result.schemaVersion!==2) process.exit(1);
    const db=new a.RustDatabase(':memory:',false,false,5000);
    db.exec('CREATE TABLE smoke(x); CREATE VIRTUAL TABLE f USING fts5(x)');db.close();
    if(typeof a.syncWorktreeOnWake!=='function' || typeof a.materializePlannedWorktree!=='function' || typeof a.quickCommitMessage!=='function'
      || typeof a.planTaskContextRead!=='function' || typeof a.selectTaskContextRecords!=='function'
      || typeof a.rankTaskContextCandidates!=='function' || typeof a.RustTaskReadModel!=='function' || a.taskReadModelProtocolVersion?.()!==1) process.exit(1);
    if(['quotaGuardRequestValue','RustQuotaGuard'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(typeof a.quotaRejectionRequestValue!=='function') process.exit(1);
    if(typeof a.modelRequestPolicyValue!=='function') process.exit(1);
    if(typeof a.resolveModelRequestPolicy!=='function') process.exit(1);
    if(['messageCompose','messageRenderPrompt','messageValidateEnvelope','messageAutoCommitPrompt','messageNormalizeVoice','messageVoicePrompt'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['stateIsNewSchema','stateHasMigratableOldSessions','stateMigrateOldSchema','stateBootstrap'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['pathSafetyRealPath','pathSafetyHomeOrAbove'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(typeof a.RustModelDefaults!=='function') process.exit(1);
    if(new a.RustModelDefaults(0).resolve({appType:'claude',models:['probe']},()=>[],()=>0)!=='probe') process.exit(1);
    if(['transcriptPruningApi', 'boundedContextExcerpt', 'agyTerminal', 'agyHostInvocation', 'homebrewResolveOwner',
      'claudeRefreshDecision', 'orchestrationCommand', 'doctorHttpTarget', 'accountSubscriptionStart',
      'RustVendorModelCatalog','turnEventReplayApi','candidateStore','taskCandidatePropose','taskCandidateLatest',
      'wakeSyncRequest','prepareHostSwitchRoute','codexProfileRouteFailure'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['turnRuntimeStore','resolveTurnStateValue','cliStepTracker','quickCommitMessageValue','directoryRepository',
      'taskBoardRepository','providerRepository','relatedTaskHistory'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['RustPlanPromptState','hostCodexConstraint','hostPromptBundle','hostHumanAssist','hostSubagentHint',
      'residentPoolBlocker','taskRelationKinds','taskRelationList','taskRelationChange','taskRelationPublicTitle'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['acpLaunchArgs','acpLaunchTerminal','managedContextOpen','managedContextPrepare','managedContextRole','managedContextAttempt',
      'managedContextSent','managedContextCompleted'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['resolveCliRelayTarget','applyCliRelaySpawn'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(typeof a.retryPolicyValue!=='function') process.exit(1);
    if(typeof a.resolveNotifySettingsUpdates !== 'function') process.exit(1);
    if(typeof a.AssistSnapshotRetention?.prototype?.stop!=='function') process.exit(1);
    if(typeof a.RustRequestTimer!=='function' || typeof a.scheduleRequestTimer!=='function') process.exit(1);
    if(typeof a.requestLocality!=='function' || !a.requestLocality('local',{socket:{remoteAddress:'127.0.0.1'},headers:{host:'localhost'}})
      || a.requestLocality('local',{socket:{remoteAddress:'127.0.0.1'},headers:{host:'localhost',Forwarded:''}})) process.exit(1);
    if(a.RustWorkspaceAccess || a.RustWorkspaceAccessReservation) process.exit(1);
    if(typeof a.RustExternalWorkspaces!=='function' || ['run','query'].some(key=>typeof a.RustExternalWorkspaces.prototype[key]!=='function') || a.RustWorkspaceRemote) process.exit(1);
    if(typeof a.RustWorkspaceSharing!=='function' || typeof a.workspaceSharingParse!=='function'
      || ['run','query','connectGateway','importShare'].some(key=>typeof a.RustWorkspaceSharing.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustRelayShares!=='function' || typeof a.RustRelayShares.prototype.run!=='function'
      || typeof a.relayShareParse!=='function') process.exit(1);
    if(typeof a.RustRequestWatch!=='function') process.exit(1);
    if(a.cprRequestLifecycleVersion?.()!==3 || typeof a.RustCprExchange!=='function'
      || ['startStreamWatch','stopStreamWatch','finishStreamWatch','noteStreamProgress','streamProgressed','streamTimeoutCode'].some(key=>typeof a.RustCprExchange.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustModelStreamProgress!=='function') process.exit(1);
    if(typeof a.createModelStreamProgress!=='function') process.exit(1);
    if(['zcodeDefaultEngine','zcodeEngineCandidates','zcodeBuiltinProviderConfig','zcodeEngineEnv'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(typeof a.RustCliProviderRegistryFactory!=='function'
      || ['create','resolve'].some(key=>typeof a.RustCliProviderRegistryFactory.prototype[key]!=='function')) process.exit(1);
    if(['taskDirectoryCapacityLimit','taskDirectoryCapacity'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(typeof a.RustProviderAttemptLifecycle!=='function') process.exit(1);
    if(typeof a.RustClaudeLane!=='function'
      || ['start','sendUser','interrupt','setModel','getTaskOutput','stopTask','respondControl','respondControlError','closeInput','kill','stderrTail'].some(key=>typeof a.RustClaudeLane.prototype[key]!=='function')) process.exit(1);
    if(['providerEventFence','providerHostTextEnvelope'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['providerRequiredIdentity','providerPositiveInteger','providerTimeoutBudget','providerAttemptFields',
      'providerBeginAttempt','providerAttemptSnapshot','providerFinishAttempt','providerMintPrefixedId',
  'dispatchTerminalForRecord', 'dispatchIsTerminalGateway',
  'dispatchExplicitlyNamesTerminal','providerRevision','providerEncodeProxySession','providerDecodeProxySession','providerValidateAttemptTransition', 'providerBackgroundLingers', 'providerAuthorizeProxyRequest', 'providerTerminalValidate', 'providerTerminalSessionSegment', 'providerTerminalLookup', 'claudeProxyEnvRequired', 'assertClaudeProxyEnvApplied',
      'providerNonMainProducerKey', 'providerProxyActivity', 'providerBoundProxyAttempt',
      'providerForceReleaseProducers', 'providerDrainStaleProducers'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['httpParseCookies','writerGroupApi','chatRecoverDispatchFromHistory','chatDeriveCloseTurnFacts','chatApplyClaudeEvent','chatClaudeBoundaryEnvelope','chatApplyAdapterEvent','chatCommitFinalPersist','chatCommitHeldAnswer',
      'chatRoutePostTurn','chatCreateDeliveryProof','chatAcknowledgeDeliveredEffect',
      'chatOwnsCurrentRunner','chatAssignKillReason','chatClearSucceededErrors','chatRecordResultEvent',
      'chatRecordCloseResult','chatRecordPartialCheckpoint','chatHasPartialCheckpoint'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(typeof a.chatWsControlAction!=='function' || a.chatWsControlAction('ping','view')!=='pong'
      || a.chatWsControlAction('clear_history','operate')!=='ignore') process.exit(1);
    if(typeof a.RustChatHistory!=='function' || typeof a.RustChatHistory.prototype.run!=='function'
      || typeof a.chatHistoryCleanThinkingBlocks!=='function') process.exit(1);
    if(typeof a.RustChatHistoryRepository!=='function' || typeof a.RustChatHistoryRepository.prototype.run!=='function'
      || typeof a.RustChatHistoryRepository.prototype.hasPersistedDeliveryAsync!=='function'
      || typeof a.RustChatHistoryRepository.prototype.writeVisibilityAsync!=='function'
      || typeof a.chatHistorySafeSessionName!=='function' || a.chatHistorySafeSessionName('../a')!=='___a') process.exit(1);
    if(typeof a.RustChatHistoryRuntime!=='function' || typeof a.RustChatHistoryRuntime.prototype.run!=='function'
      || typeof a.chatContextRotationRequest!=='function'
      || typeof a.chatHistoryPublicCommittedMessage!=='function' || typeof a.chatHistoryBuildReplayMessages!=='function'
      || a.chatHistoryPublicCommittedMessage({role:'assistant',id:'x'})!==null
      || a.chatHistoryPublicCommittedMessage({role:'user',id:'u',content:'c'}).role!=='user') process.exit(1);
    if(['openCodeModelLimit','openCodeCachedModelLimit','chatLostNotice','chatQueuedNotice','chatHeldNotice','chatHoldCapNotice','monitorAdmissionEvents','monitorDeliveryStep','monitorHandoffResult','openCodeCatalogSpec','openCodeCatalogId','openCodeCatalogName','openCodeCatalogEntry','voiceSpeechText','taskStoreProgressSteps','describeTaskStoreMigration','HostAttributionSettings','recoverModelTimeout','voiceHotwordMatch','voiceHotwordList','VoiceTypedVocabulary','voiceMineHotwordPairs','taskBoardPlanningResult','taskBoardSessionFact','prepareOpencodeRotationHandoff','chatFrozenFinalization','chatValidateFinalizationPorts','chatPlanTurnFinalization','chatPlanRetryBlockedFinalization','chatResolveTurnFinalization',
      'chatClassifyProcessExit','chatNormalizeHandoff','chatIsGuardedHandoffFailure','chatExecuteTurnFinalization',
      'chatCommitTurnFinalization'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['voiceRankTypedHotwords','voiceHistoryTemplateMask'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['turnEventToolTiming','turnEventDiffTiming','turnEventOpenTasks'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(a.turnEventOpenTasks([{seq:1,ts:1000,event:{type:'monitor_started',task_id:'p'}},{seq:2,ts:1500,event:{type:'monitor_progress',task_id:'p'}}])[0].lastTs!==1500) process.exit(1);
    if(['transcriptPruneDefaults','transcriptProjectDir','transcriptFind','transcriptPruneFile',
      'transcriptPruneMaybe','transcriptMeasureFile','transcriptMeasure','transcriptRealUserTurn',
      'transcriptSubstantiveTurn','transcriptUserVisibleText','transcriptTriggersFor',
      'transcriptCompactCutIndex'].some(key=>typeof a[key]!=='function')) process.exit(1);
    const transcriptHome=path.join(os.tmpdir(),'multicc-transcript-probe');
    if(a.transcriptPruneDefaults().maxBytes!==2*1024*1024
      || a.transcriptProjectDir('/p/q',transcriptHome)!==path.join(transcriptHome,'.claude','projects','-p-q')
      || a.transcriptUserVisibleText('[gateway end]\\nhello')!=='hello') process.exit(1);
    if(['codexRolloutGuardDefaults','nativeSessionGuardDefaults','RustCodexRolloutGuard','RustNativeSessionGuard'].some(key=>typeof a[key]!=='function')
      || ['enforce','sweep'].some(key=>typeof a.RustCodexRolloutGuard.prototype[key]!=='function')
      || ['enforce','sweep','handles','storeTruthy'].some(key=>typeof a.RustNativeSessionGuard.prototype[key]!=='function')
      || ['maxBytes','archiveTtlMs'].some(key=>typeof Object.getOwnPropertyDescriptor(a.RustCodexRolloutGuard.prototype,key)?.get!=='function')
      || ['maxBytes','archiveTtlMs'].some(key=>typeof Object.getOwnPropertyDescriptor(a.RustNativeSessionGuard.prototype,key)?.get!=='function')) process.exit(1);
    const nsgHome=fs.mkdtempSync(path.join(os.tmpdir(),'multicc-nsg-probe-'));
    try {
      const cg=new a.RustCodexRolloutGuard({homeDir:nsgHome});
      if(cg.maxBytes!==10*1024*1024 || cg.archiveTtlMs!==30*24*60*60*1000) process.exit(1);
      const skipped=cg.enforce({cli:'claude',cliSessionId:'probe'},false,{});
      if(skipped.result.action!=='skipped' || !Array.isArray(skipped.logs)) process.exit(1);
      const ng=new a.RustNativeSessionGuard({homeDir:nsgHome});
      if(!ng.handles('dsh') || ng.handles('constructor') || ng.maxBytes!==10*1024*1024) process.exit(1);
    } finally { fs.rmSync(nsgHome,{recursive:true,force:true}); }
    if(['cliCompletion','cliIsCompleted','cliIsMainResult','cliResultCompletion','cliProtocolCompletion',
      'cliSettleAdapterCompletion','cliSettleCompletionStream','cliFailCompletionStream',
      'cliProxyFailureCompatible','cliCanPersistCompletion'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(typeof a.RustCliCompletionTracker!=='function'
      || ['acceptsRaw','observeDecoded','observeProtocol','finish'].some(key=>typeof a.RustCliCompletionTracker.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustStepCompletionTracker!=='function'
      || ['observe','close'].some(key=>typeof a.RustStepCompletionTracker.prototype[key]!=='function')) process.exit(1);
    for(const name of ['RustKimiCompletionTracker','RustPiCompletionTracker']) {
      if(typeof a[name]!=='function' || ['observe','close'].some(key=>typeof a[name].prototype[key]!=='function')) process.exit(1);
    }
    if(typeof a.evaluateChatPostTurn!=='function' || typeof a.decideChatRunnerFinality!=='function' || typeof a.RustChatTurnLifecycle!=='function'
      || ['resultDurable','resultRunnerId','postTurnClaimed','setResultDurable','setResultRunnerId',
        'setPostTurnClaimed','claimPostTurn','beginResultAppend','endResultAppend',
        'recordConfirmedResult','hasConfirmedResult','confirmedResultOwner'].some(key=>typeof a.RustChatTurnLifecycle.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustChatRunnerLifecycle!=='function'
      || ['usageRecorded','setUsageRecorded','claimUsage','beginUsage','endUsage'].some(key=>typeof a.RustChatRunnerLifecycle.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustWorkspaceState!=='function'
      || ['sessionStateCatalog','sessionStateInitial','sessionStateIsRunning','sessionStateTransition','sessionStateApi'].some(key=>typeof a[key]!=='function')
      || ['status','summary','hydrate','setStatus','setSummary','delete'].some(key=>typeof a.RustWorkspaceState.prototype[key]!=='function')) process.exit(1);
    const stateApi=a.sessionStateApi();
    if(!(stateApi.RUNNING_STATUSES instanceof Set) || !(stateApi.SESSION_STATUSES instanceof Set)
      || typeof stateApi.createSessionStateService!=='function' || !Object.isFrozen(stateApi.createSessionStateService())) process.exit(1);
    if(['handoffZipCreate','handoffZipRead','handoffZipLooksLike','handoffZipCrc32','handoffZipApi'].some(key=>typeof a[key]!=='function')) process.exit(1);
    const zipApi=a.handoffZipApi();
    if(['createZip','readZip','looksLikeZip','crc32','createHandoffZipService'].some(key=>typeof zipApi[key]!=='function')
      || zipApi.crc32(Buffer.from('123456789'))!==0xcbf43926
      || !zipApi.looksLikeZip(zipApi.createZip([{name:'p.txt',data:'ok'}]))) process.exit(1);
    if(['sessionSubagentNormalize','sessionSubagentWithSource','sessionSubagentFamilyDefault','sessionForkConfiguration','sessionSubagentApi','sessionForkConfigurationApi','sessionIsInternalExecutionSlot','sessionPublicAccessApi'].some(key=>typeof a[key]!=='function')) process.exit(1);
    const subApi=a.sessionSubagentApi(), forkApi=a.sessionForkConfigurationApi(), pubApi=a.sessionPublicAccessApi();
    if(['normalizeSubagentInput','withSubagentSource','familyDefaultSubagent'].some(key=>typeof subApi[key]!=='function')
      || typeof forkApi.forkConfiguration!=='function'
      || ['isInternalExecutionSlot','createPublicSessionAccessGuard','mountPublicSessionAccessGuard'].some(key=>typeof pubApi[key]!=='function')
      || !a.sessionIsInternalExecutionSlot({taskExecutionSlot:true})
      || a.sessionIsInternalExecutionSlot({taskExecutionSlot:false})) process.exit(1);
    if(['sessionAssertSessionRecordsPort','sessionAssertSessionRuntimePort','sessionAssertWorkspaceFactsPort','sessionAssertDirectoryRecordsPort','sessionAssertChatHistoryPort','sessionPortsApi','createTaskHistoryRetention','taskHistoryRefusal','taskHistoryRetentionApi','claudeExpHasNativeHistory','chatHistoryFileRepositoryCreate','sessionCreateRecordFactory','sessionSharedWorkspace','vendorLoginApi','cliCatalogViews','cliBundledClaudeBinary','cliAvailabilitySummary','sessionRuntimeIsChatStateBusy','sessionRuntimeProcessAlive','sessionPendingConfigurationFields','sessionPendingReadConfiguration','sessionPendingDesiredSession','sessionPendingConfigurationBusy','sessionPendingStageConfiguration','sessionLoginTerminalDisposer','sessionDeliveryApi','sessionHibernationReclaimerCreate','sessionHibernationStartupUpdate','sessionPersistenceCreate','sessionPersistenceErrorClass','sessionPersistenceJsonClone','acpBridgeKernel','taskBoardQueueRunState'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(a.taskBoardQueueRunState('completed',{turnOutcome:'failed'},null,()=>{throw new Error('unexpected classify');})!=='error'
      || a.taskBoardQueueRunState('completed',{turnOutcome:'waiting_background'},null,x=>x)!=='B'
      || a.taskBoardQueueRunState('completed',{},null,x=>x)!=='D'
      || a.taskBoardQueueRunState('claim_released',{queuedItems:['i']},null,x=>x)!=='queued'
      || a.taskBoardQueueRunState('claim_released',{queuedItems:[],queueSummary:{classifyState:'B'}},null,x=>x)!=='B'
      || a.taskBoardQueueRunState('frozen',{freezeReason:'x'},value=>'frozen:'+value,null)!=='frozen:x'
      || a.taskBoardQueueRunState('mystery',{},null,x=>x)!==null) process.exit(1);
    if (typeof a.grokProviderModelConfig !== 'function') process.exit(1);
    if(['taskDisplayFields', 'taskDisplayMessages', 'taskDisplayTask', 'taskBoardAssertDeps', 'taskBoardLinkRelated', 'taskBoardStableTaskId','taskBoardCanonicalMessages','taskBoardCanonicalTaskBody'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(a.taskBoardStableTaskId('board-send:dir-1','client-7')!=='tsk-c0f07d4d4b9f10225f2c1edc608a681a') process.exit(1);
    const transcriptHistories={s1:[{id:'a',role:'user',taskId:'t1',ts:20}],s2:[{id:'b',role:'user',taskId:'t1',taskStart:true,ts:10,taskText:'正文'}]};
    const transcriptCalls=[];
    const transcriptLoad=sid=>{transcriptCalls.push(sid);return transcriptHistories[sid];};
    const transcriptMembers=[{refs:[{sessionId:'s1'}],routing:null},{refs:[],routing:{workerSessionId:'s2'}}];
    const projected=a.taskBoardCanonicalMessages(transcriptMembers,['t1'],transcriptLoad);
    if(transcriptCalls.join(',')!=='s1,s2' || projected.length!==2
      || projected[0].message!==transcriptHistories.s2[0] || projected[0].sessionId!=='s2'
      || projected[1].message!==transcriptHistories.s1[0] || projected[1].sessionId!=='s1') process.exit(1);
    const projectedBody=a.taskBoardCanonicalTaskBody(transcriptMembers,['t1'],{},transcriptLoad,()=>'fallback');
    if(projectedBody.text!=='正文' || projectedBody.messageId!=='b' || projectedBody.sessionId!=='s2'
      || projectedBody.legacy!==false) process.exit(1);
    const plannedBody=a.taskBoardCanonicalTaskBody([],['t1'],{recordType:'planned',description:'  计划  ',chatSessionId:'s9'},()=>[],()=>'x');
    if(plannedBody.text!=='计划' || plannedBody.messageId!==null || plannedBody.sessionId!=='s9'
      || plannedBody.legacy!==false) process.exit(1);
    const legacyBody=a.taskBoardCanonicalTaskBody([],['t1'],{refs:[{sessionId:'s1',userMsgId:'a'}]},transcriptLoad,m=>m.id+':text');
    if(legacyBody.text!=='a:text' || legacyBody.messageId!=='a' || legacyBody.sessionId!=='s1'
      || legacyBody.legacy!==true) process.exit(1);
    const emptyBody=a.taskBoardCanonicalTaskBody([],['t1'],{},()=>[],()=>'x');
    if(emptyBody.text!=='' || emptyBody.messageId!==null || emptyBody.sessionId!==null
      || emptyBody.legacy!==true) process.exit(1);
    if (['TaskBoardClassification','taskBoardTurnEnd','taskBoardClassifyGoal','taskBoardSystemPrompt','taskBoardUserPrompt']
      .some(key => typeof a[key] !== 'function')) process.exit(1);
    const followup = a.TaskBoardFollowup;
    if (typeof followup !== 'function' || ['prepare','bound','send','sent'].some(k=>typeof followup[k]!=='function')
      || followup.prepare({records:new Map(),resolvedTask:()=>null},'missing','id','',{}).code!=='commander_not_found'
      || typeof a.taskBoardRunContext!=='function' || !a.taskBoardRunContext({task:{id:'t'},includeCurrent:false}).text.includes('Task ID: t')) process.exit(1);
    const start = a.TaskBoardStart;
    if (typeof start !== 'function' || ['prepare','route','bound','sent','worker','receipt','failure','complete']
      .some(key => typeof start[key] !== 'function')
      || start.prepare({records:new Map()},'missing','text',{}).code !== 'commander_not_found'
      || start.failure({code:'OPERATION_CONFLICT'}).code !== 'idempotency_conflict') process.exit(1);
    const classifier = new a.TaskBoardClassification();
    if (classifier.scan({board:{tasks:{}}},0) !== 0
      || classifier.settled({board:{tasks:{}}},'s','missing',[],{}).error !== 'task_not_found') process.exit(1);
    if(['taskBoardLegacyImportMessages','taskBoardContextMessages'].some(key=>typeof a[key]!=='function')) process.exit(1);
    const legacyImport=a.taskBoardLegacyImportMessages([{refs:[{sessionId:'s1'}],routing:null}],['t1'],{refs:[{sessionId:'s1',userMsgId:'u1'}]},sid=>[{id:'u1',role:'user',content:'正文',taskId:'t1',ts:7}],m=>m.content);
    if(legacyImport.length!==1 || legacyImport[0].messageId!=='legacy:014de01aab7cfabe87461cea77382ba3bbc10225'
      || legacyImport[0].role!=='user' || legacyImport[0].kind!=='legacy_import'
      || legacyImport[0].content!=='正文' || legacyImport[0].createdAt!==7
      || legacyImport[0].metadata.canonicalBody!==true || legacyImport[0].metadata.lost!==false
      || legacyImport[0].metadata.sourceSessionId!=='s1' || legacyImport[0].metadata.sourceMessageId!=='u1') process.exit(1);
    const legacyContext=a.taskBoardContextMessages(legacyImport,m=>m.content);
    if(legacyContext.length!==1 || legacyContext[0].id!=='legacy:014de01aab7cfabe87461cea77382ba3bbc10225'
      || legacyContext[0].role!=='user' || legacyContext[0].ts!==7 || legacyContext[0].text!=='正文') process.exit(1);
    const acpProbe=JSON.parse(a.acpBridgeKernel(JSON.stringify({operation:'pickPermissionOption',options:[{kind:'allow_once',optionId:'ok'}]})));
    if(!acpProbe.ok || acpProbe.value.optionId!=='ok') process.exit(1);
    if(a.sessionPersistenceJsonClone(undefined)!==undefined || a.sessionPersistenceJsonClone({x:1}).x!==1) process.exit(1);
    const persistenceError=a.sessionPersistenceErrorClass();
    if(typeof persistenceError!=='function' || a.sessionPersistenceErrorClass()!==persistenceError
      || new persistenceError('probe').code!=='SESSION_PERSISTENCE_FAILED') process.exit(1);
    let configured; const owner={configure(p){configured=p;},status(){return {dirty:false,retryAttempt:0,retryScheduled:false,lastFailure:null};},stop(){}};
    const persistence=a.sessionPersistenceCreate(()=>owner,{records:new Map(),store:{save(){}}});
    if(!Object.isFrozen(persistence) || typeof persistence.mutate!=='function' || persistence.status().dirty!==false
      || typeof configured.storeSave!=='function') process.exit(1);
    const recordsPort={list(){},get(){}};
    if(a.sessionAssertSessionRecordsPort(recordsPort)!==recordsPort
      || a.taskHistoryRefusal({}).code!=='history_check_failed'
      || a.taskHistoryRefusal({}).blocked!==true
      || a.claudeExpHasNativeHistory({cli:'claude',cliSessionId:'x'})!==true) process.exit(1);
    if(a.sessionRuntimeIsChatStateBusy({isStreaming:true})!==true || a.sessionRuntimeIsChatStateBusy()!==false
      || a.sessionRuntimeProcessAlive({exitCode:0})!==false || a.sessionRuntimeProcessAlive()!==false) process.exit(1);
    const pendingFields=a.sessionPendingConfigurationFields();
    const expectedPendingFields=['provider','providerSelection','model','effort','agent','subagent','rolePrompt','claudeWorkflow','preferSubtasks'];
    if(!Object.isFrozen(pendingFields) || pendingFields.join(',')!==expectedPendingFields.join(',')) {
      console.error('sessionPendingConfigurationFields mismatch:', pendingFields);
      process.exit(1);
    }
    const strictSet=(o,k,v)=>{o[k]=v;};
    const stagedTarget={};
    const staged=a.sessionPendingStageConfiguration(stagedTarget,{cli:'codex'},undefined,strictSet);
    if(stagedTarget.pendingConfiguration!==staged || staged.cli!=='codex' || staged.profile.model!==null
      || a.sessionPendingDesiredSession(stagedTarget,strictSet).cli!=='codex') process.exit(1);
    const deliveryApi=a.sessionDeliveryApi();
    if(deliveryApi.SYSTEM_PREFIX!=='🔇' || !(deliveryApi.DELIVERY_KINDS instanceof Set)
      || !deliveryApi.DELIVERY_KINDS.has('continuation') || typeof deliveryApi.createSessionDelivery!=='function') process.exit(1);
    let admitted=null;
    const delivery=deliveryApi.createSessionDelivery({admit:(id,text,options)=>{admitted={id,text,options};return {ok:true};}});
    if(typeof delivery.deliverSystem!=='function') process.exit(1);
    const loginRecords=new Map([['probe',{id:'probe',loginFlow:'probe'}]]);
    const disposeLogin=a.sessionLoginTerminalDisposer({persistedSessions:loginRecords,tmuxKillSession(){}});
    if(typeof disposeLogin!=='function' || disposeLogin.length!==1) process.exit(1);
    const createSession=a.sessionCreateRecordFactory({isResidentSession(){}},require('node:path'));
    if(typeof createSession!=='function' || createSession.length!==1) process.exit(1);
    const historyFacade=a.chatHistoryFileRepositoryCreate({root:'/__multicc_probe__/chat_history',appendEnabled:false,reportFailure(){}});
    if(!Object.isFrozen(historyFacade) || historyFacade.root!=='/__multicc_probe__/chat_history' || historyFacade.writeAsync.length!==2
      || historyFacade.readStrict.length!==1 || historyFacade.readPhysicalRangeAsync.length!==4 || typeof historyFacade.hasPersistedDeliveryAsync!=='function') process.exit(1);
    const reclaimer=a.sessionHibernationReclaimerCreate({records:new Map(),now:()=>0,idleMs:1,batchSize:1,eligible(){},hibernate(){},publish(){},isStopped(){}});
    if(!Object.isFrozen(reclaimer) || Object.keys(reclaimer).join(',')!=='candidatesFor,pendingCapacity,reclaimForCapacity,runCandidates,settleCapacity'
      || reclaimer.candidatesFor.length!==0 || reclaimer.runCandidates.length!==1 || reclaimer.pendingCapacity()!==0
      || !Array.isArray(reclaimer.candidatesFor()) || typeof reclaimer.settleCapacity()?.then!=='function') process.exit(1);
    if(typeof a.RustSessionRecords!=='function' || a.sessionRecordsProtocolVersion?.()!==1 || typeof a.sessionRecordsTaskStateDefaults!=='function'
      || ['init','configure','get','set','has','delete','clear','size','entriesSnapshot','listByDir',
        'mutate','begin','commit','rollback','bestEffort','retryTick','status','stop',
        'getTaskState','setTaskState','appendClassifyHistory','resetTaskState',
        'initDirectories','loadDirectories','directoryGet','directorySet','directoryHas',
        'directoryDelete','directoryClear','directorySize','directoryEntries','saveDirectories',
        'commitCrossFileWrite','replayJournals',
        'chatGet','chatSet','chatHas','chatDelete','chatClear','chatSize','chatEntries',
        'turnConfigure','turnClaim','turnMarkMessageDurable','turnMarkProviderRouteResolved',
        'turnProviderRouteFailed','turnAbortPreparation','turnSettle','turnStart',
        'turnBeginCleanup','turnCleanup','turnClaimProof','turnSnapshot','turnList']
      .some(key=>typeof a.RustSessionRecords.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustWorkspaceQueues!=='function'
      || ['get','has','update','project','view'].some(key=>typeof a.RustWorkspaceQueues.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustWorkspaceSockets!=='function'
      || ['attachWorkspace','attachMeta','detach','onPong','tickHeartbeat','publish','subscribe',
        'unsubscribe','recentEvents','hydrateEvents','appendEvent','hasEvents','clientCount',
        'hasClient','directoryCount','fleetLen','socketStats','flushClient',
        'backpressureResult','close'].some(key=>typeof a.RustWorkspaceSockets.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustProviderAttemptGenerations!=='function'
      || typeof a.RustProviderAttemptGenerations.prototype.next!=='function') process.exit(1);
    if(typeof a.RustBackgroundTasks!=='function'
      || ['handleEvent','recordMainToolUseId','markTaskOutputAwaiting','hasLiveBackgroundTasks',
        'hasProcessBackgroundTasks','backgroundSilenceMs','listActiveBackgroundTasks',
        'reapSessionShadows','stopForInsert','takeStoppedNote','stopSession','stopAll',
        'nextDue','tick','applyControlOutput'].some(key=>typeof a.RustBackgroundTasks.prototype[key]!=='function')) process.exit(1);
    {
      const seen=[];const bgPorts={now:()=>1000,broadcast:(s,f)=>seen.push(f),observe:()=>{},noteBgResultInjected:()=>{},
        deliverSystem:()=>{},logWarn:()=>{},safeText:v=>String(v||''),readFile:()=>'',
        redactEvent:v=>v,redactText:t=>t,tmpdir:()=>'/tmp',realpath:p=>p,getuid:()=>0,
        requestEnrich:()=>{},requestStopTask:()=>{}};
      const bg=new a.RustBackgroundTasks({});
      const started=bg.handleEvent(bgPorts,'smoke',null,{subtype:'codex_task_started',task_id:'codex_probe',description:'child'});
      if(!started||!started.handled||!started.changed) process.exit(1);
      const done=bg.handleEvent(bgPorts,'smoke',null,{subtype:'codex_task_done',task_id:'codex_probe',description:'child',status:'completed'});
      if(!done||!done.handled||!seen.some(frame=>frame&&frame.type==='monitor_done')) process.exit(1);
    }
    if(['turnFinalizationExecutorApi','bridgeConfigApi','bridgeGatewayApi','voiceAcpBridgeApi',
      'wechatBridgeApi','feishuBridgeApi','chatPlatformBridgeApi'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(typeof a.chatAssistantSameQuery!=='function'||typeof a.RustBackgroundHold!=='function'
      || ['start','observe','tick','flush','beginInjection','confirmInjection','acknowledgeHistory','historyPending','historyWritten','interruptInjections','requireAnswerHistory','pendingBoundaries','acknowledgeAnswer','abortInjection','capReached','dispose']
        .some(key=>typeof a.RustBackgroundHold.prototype[key]!=='function')
      || ['held','injections','maxMs'].some(key=>typeof Object.getOwnPropertyDescriptor(a.RustBackgroundHold.prototype,key)?.get!=='function')
      || ['backgroundHoldApi','zcodeAppServerApi','backgroundHoldMaxMs','backgroundHoldMayInject','backgroundHoldUserTyped',
        'backgroundHoldProcessStale','backgroundHoldSpawnContract'].some(key=>typeof a[key]!=='function')) process.exit(1);
    {
      if(a.backgroundHoldMaxMs(undefined)!==3600000 || a.backgroundHoldMaxMs('0')!==0) process.exit(1);
      const digest=a.backgroundHoldSpawnContract({cli:'claude',model:'probe'});
      if(!/^[0-9a-f]{64}$/.test(digest) || digest!==a.backgroundHoldSpawnContract({model:'probe',cli:'claude'})) process.exit(1);
      const decision=a.backgroundHoldMayInject({held:true,userTyped:true,attributable:true,turnActive:true,processAlive:true,
        processStale:false,processContract:digest,wantedContract:digest});
      if(!decision||decision.inject!==true||decision.reason!=='held') process.exit(1);
      const stale=a.backgroundHoldMayInject({held:true,userTyped:true,attributable:true,turnActive:true,processAlive:true,
        processStale:true,processContract:digest,wantedContract:digest});
      if(!stale||stale.inject!==false||stale.reason!=='process_changed') process.exit(1);
      const unattributed=a.backgroundHoldMayInject({held:true,userTyped:true,attributable:false,turnActive:true,processAlive:true,
        processStale:false,processContract:digest,wantedContract:digest});
      if(!unattributed||unattributed.inject!==false||unattributed.reason!=='unattributable_lane') process.exit(1);
      if(a.backgroundHoldUserTyped({payload:{type:'session.work',source:'direct'}},{})!==true) process.exit(1);
      if(a.backgroundHoldUserTyped({payload:{type:'dispatch'}},{})!==false) process.exit(1);
      const same=a.backgroundHoldProcessStale({routeUrl:'https://a',routeToken:'t',fingerprint:'f',vaultDigest:'v'},
        {routeUrl:'https://a',routeToken:'t',fingerprint:'f',vaultDigest:'v'});
      if(!same||same.stale!==false) process.exit(1);
      const moved=a.backgroundHoldProcessStale({routeUrl:'https://a',routeToken:'t'},{routeUrl:'https://b',routeToken:'t'});
      if(!moved||moved.routeChanged!==true||moved.stale!==true) process.exit(1);
      const hold=new a.RustBackgroundHold({quietMs:50,maxMs:1000});
      const main={type:'result',subtype:'success',is_error:false,result:'main',usage:{input_tokens:1}};
      if(!hold.start(main,{mainResult:true,backgroundActive:true})||!hold.held||hold.maxMs!==1000) process.exit(1);
      if(hold.tick({now:0,backgroundActive:true})!==null||!hold.capReached(true)||hold.capReached(true)) process.exit(1);
      const uuid='11111111-1111-1111-1111-111111111111';
      const registration=hold.beginInjection('probe-identity',uuid);
      if(!registration||registration.action!=='write'||registration.uuid!==uuid||hold.injections!==1) process.exit(1);
      if(hold.beginInjection('probe-identity','other').reason!=='injection_in_flight') process.exit(1);
      if(!hold.confirmInjection('probe-identity',uuid)||!hold.acknowledgeHistory('probe-identity',uuid)) process.exit(1);
      if(hold.beginInjection('probe-identity','22222222-2222-2222-2222-222222222222').action!=='append_only') process.exit(1);
      const answered={type:'result',subtype:'success',is_error:false,result:'typed',
        user_message_uuid:uuid,user_message_uuids:[uuid],usage:{input_tokens:3}};
      if(!hold.observe(answered)||hold.injections!==0) process.exit(1);
      if(hold.tick({now:0,backgroundActive:false})!==null) process.exit(1);
      const released=hold.tick({now:50,backgroundActive:false});
      if(!released||released.result!=='main'||!Array.isArray(released.injected_exchanges)
        ||released.injected_exchanges.length!==1||released.injected_exchanges[0].uuid!==uuid
        ||released.injected_usage.input_tokens!==3||hold.held||hold.flush()!==null) process.exit(1);
    }
    if(['providerAttributeProxyUsage','providerObserveProxyOutcome','providerProxyFailure',
      'apiSanitizeMessage','apiNormalizeRejection','redactionRedactText','redactionRouteCapability',
      'redactionSecretKey','redactionAnchors','redactionExactFragments',
      'RustAuthSecurity','authTimingSafeEqualText','authNormalizeRedirect','authNormalizeWsPath','authEscapeHtmlAttribute','httpAuthRoute','httpEntryGate','httpEntryAuthenticated','httpEntryCookie','httpEntryMakeRequestId','httpEntryCleanId','httpEntryRequestIds',
      'domainErrorKinds','domainErrorMessage','domainErrorInitialize','infrastructureErrorInitialize',
      'httpErrorTrustedStatus','httpErrorMessage','httpErrorInitialize','httpErrorDefinitions','httpErrorMap','providerScrubSemanticStructure','providerScrubSemanticJson','redactionRouteCapabilityValue'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(['createCookie','verifyCookie','verifyAccessToken','issueWsTicket','consumeWsTicket','pruneTickets','ticketCount','accessToken','setAccessToken','shuttingDown','setShuttingDown','connectGateway']
      .some(key=>typeof a.RustAuthSecurity.prototype[key]!=='function')) process.exit(1);
    const authAnchor={};
    const auth=new a.RustAuthSecurity({getSecret:()=> 'probe-auth',now:()=>1700000000000,randomBytes:n=>Buffer.alloc(n,7)},authAnchor);
    if(!auth.verifyCookie(auth.createCookie()) || !auth.verifyAccessToken('probe-auth')) process.exit(1);
    const wsTicket=auth.issueWsTicket('/probe',{});
    if(!auth.consumeWsTicket(wsTicket.ticket,'/probe') || auth.consumeWsTicket(wsTicket.ticket,'/probe')!==null || auth.ticketCount()!==0) process.exit(1);
    if(typeof a.RustExactSecretStreamRedactor!=='function'
      || ['push','setSecrets','flush','discard','pendingLength'].some(key=>typeof a.RustExactSecretStreamRedactor.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustCurrentAttempts!=='function'
      || ['get','set','beginAdmission','endAdmission'].some(key=>typeof a.RustCurrentAttempts.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustNonMainProducers!=='function'
      || ['start','end','hasActive','bindUsage'].some(key=>typeof a.RustNonMainProducers.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustMainProducers!=='function' || typeof a.RustMainProducer!=='function'
      || ['getActive','setActive','deleteActive','getEnded','setEnded','deleteEnded','hasEnded'].some(key=>typeof a.RustMainProducers.prototype[key]!=='function')
      || ['count','ambiguous','lastRequestAt','attempt','proxyRouteToken'].some(key=>typeof Object.getOwnPropertyDescriptor(a.RustMainProducer.prototype,key)?.get!=='function')
      || ['count','ambiguous','lastRequestAt'].some(key=>typeof Object.getOwnPropertyDescriptor(a.RustMainProducer.prototype,key)?.set!=='function')) process.exit(1);
    if(['snapshot','advance','reconcileHostError','budget','completed','observeFailure',
      'stallRetryExhausted','deadlineReached','retireIfStalled','status','running','succeeded',
      'setOutcome','setErrorCategory','setFinishedAt','matches'].some(key=>typeof a.RustProviderAttemptLifecycle.prototype[key]!=='function')) process.exit(1);
    if(['accepts','arm','progress','finish','isolateRetryBudget','armed','finished','progressed',
      'idleMs','connectMs','deadlineAt'].some(key=>typeof a.RustRequestWatch.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustRequestTimer.prototype.cancel!=='function'
      || ['feed','feedText'].some(key=>typeof a.RustModelStreamProgress.prototype[key]!=='function')) process.exit(1);
    if(typeof a.RustTurnProgress!=='function'
      || ['heartbeatStart','heartbeatTouchVisible','heartbeatTouchActivity','heartbeatUpdatePhase',
        'heartbeatStop','heartbeatStatus','heartbeatStopAll','heartbeatNextDue','heartbeatDue','heartbeatActiveTurns',
        'timingBegin','timingMark','timingMarkFirstByte','timingAbort','timingGet','timingField','timingDrop',
        'timelineStart','timelineObserveClaude','timelineObserveAdapter','timelineCurrentStage','timelineSnapshot',
        'timelineField','timelineForget','probeRecord','probeLookup','probeForget','probeSessionCount'].some(key=>typeof a.RustTurnProgress.prototype[key]!=='function')
      || ['turnProgressSanitizePhase','turnProgressSanitizeToolKind','turnProgressShouldReexecute'].some(key=>typeof a[key]!=='function')) process.exit(1);
    {
      const tp=new a.RustTurnProgress(1000,4);
      let clock=0; const seen=[];
      const livePorts={now:()=>clock,onHeartbeat:e=>seen.push(e)};
      tp.heartbeatStart('ps','pt',{phase:'thinking'},livePorts);
      if(tp.heartbeatNextDue()!==1000 || tp.heartbeatActiveTurns()!==1) process.exit(1);
      clock=1000; tp.heartbeatDue(1000,livePorts);
      if(seen.length!==1 || seen[0].phase!=='thinking') process.exit(1);
      if(tp.heartbeatStop('ps','pt')!==true || tp.heartbeatActiveTurns()!==0) process.exit(1);
      const ports={now:()=>clock};
      tp.timingBegin('ps','pt',{t0:100,cli:'codex'},ports);
      tp.timingMark('ps','pt','t1',110,ports); tp.timingMark('ps','pt','t2',120,ports);
      if(tp.timingField('ps','pt')!==undefined) process.exit(1);
      const lines=[]; clock=130;
      tp.timingMarkFirstByte('ps','pt',undefined,{now:()=>clock,emitTiming:plan=>lines.push(plan)});
      const field=tp.timingField('ps','pt');
      if(lines.length!==1 || !field || field.totalMs!==30 || field.spawnMs!==10) process.exit(1);
      tp.timelineStart('ps',{turnStartedAt:50},60);
      tp.timelineObserveClaude('ps',{turnStartedAt:50},{type:'stream_event',event:{type:'content_block_start',content_block:{type:'text'}}},70);
      const snap=tp.timelineField('ps',{turnStartedAt:50},80);
      if(!snap || !Array.isArray(snap.spans) || snap.spans.length!==2) process.exit(1);
      if(!tp.timelineForget('ps')) process.exit(1);
      tp.probeRecord('ps','cm','dl',{handedOff:false,turnId:'pt'},ports);
      if(tp.probeLookup('ps','cm').turnId!=='pt' || tp.probeLookup('ps','dl').at!==130) process.exit(1);
      if(a.turnProgressSanitizePhase('constructor')!=='running' || a.turnProgressSanitizeToolKind('')!==null) process.exit(1);
      if(!a.turnProgressShouldReexecute(true,true,{known:true,handedOff:false})) process.exit(1);
    }
    if(['cliSwitchCatalog','cliSwitchRequest','cliSwitchRuntimeRequest','prepareCliSwitchRoute',
      'nativeSessionGuardHost', 'voiceProxyHostApi', 'providerForceDetachApi', 'providerReassignApi', 'doctorToolsApi', 'doctorLlmLoopApi',
      'cliSwitchHostApi', 'cliToolsHostApi', 'detachedClientApi', 'iosUdidApi', 'RustCliToolsRuntime','cliToolsOfficialSpecs','turnRequestCatalog','turnRequestRequestValue']
      .some(key=>typeof a[key]!=='function')) process.exit(1);
    if(JSON.parse(a.cliSwitchRuntimeRequest('currentAllowed',JSON.stringify({reservation:true})))!==false) process.exit(1);
    const cliTools=new a.RustCliToolsRuntime({specs:{},supported:[],catalog:[],npmPackages:{}});
    if(cliTools.request('force',{query:{refresh:'1'}})!==true) process.exit(1);
    if(['publicSafetyApi','hostPowerPreferences','hostPowerSettingsStart','hostPowerSettingsResume',
      'releaseAssetMount','releaseAssetApkInfo','releaseAssetIosHandler',
      'sessionMetaValidate','sessionMetaPostNote','sessionMetaListNotes','sessionMetaAssessment',
      'memoFilePort','memoController','directoryModule','directoryLayoutStore','directoryEnsureSample',
      'systemHostFacts','systemHostOperation','relayHostOperation','commandcodeLoginStatus','codexLoginStatus',
      'officialCliLoginApi','claudeAccountRefreshApi','detachedApi','sessionShareApi',
      'taskLifecycleApi','taskGraphContextApi','taskShellOwnerApi','taskGraphRoutesApi','taskRoutesHostApi','doctorServiceApi',
      'loginTerminalDirectory','loginTerminalRecord','loginTerminalResult','cliAccountResponse',
      'unattendedRouteResult','unattendedRouteRequest','workspaceOverview','agentResourceOperation','tokenUsageOperation','scanHistoryResponse','turnLedgerOperation','turnLedgerTrust',
      'auxRunResponse','skillSyncResponse','taskStateStore','providerBalancePath','providerBalanceUrl',
      'homebrewTakeoverRequest','cliUpstreamVersionRequest','RustCliUpstreamFetch','cliUpstreamVersionFetch',
      'quotaBarViewRequest','quotaBarViewApi','providerLimitSnapshot','broadcastProviderLimit','providerLimitCandidateMatches','limitCacheRecorderRequestValue','providerBalanceStrategy'].some(key=>typeof a[key]!=='function')) process.exit(1);
    if(a.providerBalanceStrategy('https://relay.example.com/v1')!=='panel-auto') process.exit(1);
    if(a.homebrewTakeoverRequest('npmGlobal',{command:'npm install -g cli'})!==true) process.exit(1);
    if(a.cliUpstreamVersionRequest('compareSemver',{left:'3.0.0',right:'1.0.0'})!==2) process.exit(1);
    if(a.quotaBarViewRequest('compactBarText',{text:'5h 20% {cd:1700000000000|5h} · ⟳ 刷新'})!=='5h 20%') process.exit(1);
    if(a.limitCacheRecorderRequestValue('isRevokedCategory',{category:'authentication_permission'})!==true
      || a.limitCacheRecorderRequestValue('cachePolicyVersion',{})!==1
      || typeof a.RustProviderLimitStore!=='function' || typeof a.RustUsageLimitPoller!=='function') process.exit(1);
    if(a.orchestrationStoreProtocol?.()!==11 || typeof a.RustOrchestrationStore!=='function'
      || typeof a.RustIsolatedOrchestrationStore!=='function'
      || typeof a.RustIsolatedOrchestrationStore.prototype.request!=='function'
      || typeof a.RustIsolatedOrchestrationStore.prototype.requestAsync!=='function'
      || typeof a.RustIsolatedOrchestrationStore.prototype.requestAdmissionAsync!=='function'
      || typeof a.RustOrchestrationStore.prototype.requestAdmissionAsync!=='function'
      || typeof a.orchestrationStoreExport!=='function') process.exit(1);
    {
      const fs=require('node:fs'),path=require('node:path'),os=require('node:os');
      const dir=fs.mkdtempSync(path.join(os.tmpdir(),'multicc-orchestration-probe-'));
      let store;
      try {
        store=new a.RustOrchestrationStore(path.join(dir,'state.sqlite'),null,1,{});
        if(typeof store.requestAsync!=='function' || store.request('info',{}).state.revision!==0
          || store.request('count',{collection:'tasks',options:{where:{}}})!==0) throw Error('orchestration_protocol_mismatch');
      } finally {
        try { if(store) store.request('close',{}); } finally { fs.rmSync(dir,{recursive:true,force:true}); }
      }
    }
    (async()=>{ const delivered=await delivery.deliverSystem(' id ','payload',{retry:true});
      if(delivered.ok!==true || admitted.id!=='id' || admitted.text!=='🔇payload' || admitted.options.originContinue!==true || 'retry' in admitted.options) throw Error('session_delivery_protocol_mismatch');
      if(await disposeLogin('probe')!==1 || loginRecords.size!==0) throw Error('login_terminal_protocol_mismatch');
      const validation=await createSession({});
      if(validation.ok!==false || validation.error!=='directory not found') throw Error('session_create_protocol_mismatch');
      const model=new a.RustTaskReadModel();
      const run=async command=>JSON.parse((await model.run(JSON.stringify({op:'air',command}))).result);
      await run({op:'open',epoch:'preflight'});
      const published=await run({op:'publish',snapshot:{tasks:[]},dayStarts:[0]});
      if(!published.ready || !Array.isArray(published.stats)) throw Error('air_protocol_mismatch');
      const encoded=await run({op:'serialized'});
      if(typeof encoded.etag!=='string' || JSON.parse(encoded.body).tasks.length!==0) throw Error('air_protocol_mismatch');
      await model.run('{"op":"close"}');
    })().catch(()=>process.exit(1));`;
  // Windows caps a CreateProcess command line at 32767 characters and `-e`
  // spent it all on the probe itself, so an outgrown script failed to spawn and
  // looked exactly like a version mismatch. Hand the script over in a file.
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'multicc-addon-probe-'));
  const scriptFile = path.join(dir, 'probe.cjs');
  try {
    fs.writeFileSync(scriptFile, script);
    const result = spawnSync(node, [scriptFile], {
      encoding: 'utf8',
      timeout: timeoutMs,
      env: { ...process.env, MULTICC_PROBE_ADDON: path.resolve(file) },
    });
    if (result.status === 0) return true;
    // Distinguish "never ran" from "an assertion failed" in build logs.
    if (result.error || result.status === null) {
      process.stderr.write(`[addon probe] ${path.basename(file)} could not run: ${result.error?.message || `status ${result.status}`}\n`);
    } else {
      const detail = `${result.stderr || ''}`.trim().split('\n').slice(-3).join(' | ');
      process.stderr.write(`[addon probe] ${path.basename(file)} assertion failed (exit ${result.status})${detail ? `: ${detail}` : ''}\n`);
    }
    return false;
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

module.exports = { cacheRoot, sourceFingerprint, sourcePaths, probeAddon, provenancePath, writeProvenance, builtFromSource };
