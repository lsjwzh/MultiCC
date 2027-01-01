import 'dart:async';

import 'package:flutter/material.dart';

import '../i18n.dart';
import '../screens/voice_settings_screen.dart';
import '../services/manage_service.dart';
import '../services/settings_service.dart';
import '../services/voice_clip_recorder.dart';
import 'voice_setup_panel.dart';

/// Shared input-bar voice flow.
///
/// The composer deliberately uses one-shot recording for dictation. It records
/// locally, uploads the completed clip to `/api/voice/stt`, and waits for the
/// user to choose whether to discard, insert, or send the transcript. Realtime
/// voice calls use their own services and are outside this controller.
class VoiceComposerController extends ChangeNotifier {
  VoiceComposerController({
    required SettingsService settings,
    required TextEditingController target,
    @Deprecated('Input-bar dictation no longer uses this builder')
    VoiceDictationBuilder? buildDictation,
    VoiceClipBuilder? buildClip,
    FutureOr<void> Function()? onSend,
    this.showSendButton = true,
  }) : _settings = settings,
       _target = target,
       _buildClip = buildClip ?? debugClipBuilder ?? _defaultClip,
       _onSend = onSend {
    // Keep the old builder argument source-compatible for callers and tests.
    // It is intentionally ignored because input-bar dictation is clip based.
    _target.addListener(_onTargetChanged);
    _warmReadiness();
  }

  static VoiceClipRecording _defaultClip() => VoiceClipRecorder();

  /// Deprecated compatibility hook. Production input bars do not use it.
  @visibleForTesting
  static VoiceDictationBuilder? debugDictationBuilder;

  @visibleForTesting
  static VoiceClipBuilder? debugClipBuilder;

  final bool showSendButton;
  final FutureOr<void> Function()? _onSend;
  SettingsService _settings;
  final TextEditingController _target;
  final VoiceClipBuilder _buildClip;
  VoiceClipRecording? _clip;
  BuildContext? _host;
  String? _transcript;
  String? _pendingVoiceRaw;
  int _attempt = 0;

  VoiceClipRecording _ensureClip() => _clip ??= _buildClip();

  @visibleForTesting
  bool get hasInitializedClip => _clip != null;

  bool get isRecording => _clip?.isRecording ?? false;
  bool get isTranscribing => _clip?.isTranscribing ?? false;
  bool get hasTranscript => _transcript?.trim().isNotEmpty ?? false;

  /// Kept as a compatibility getter for hosts that used to render the HUD.
  bool get showHud => isRecording || isTranscribing || _transcript != null;

  /// Deprecated compatibility getters. Stream state is no longer used by the
  /// input-bar flow.
  Object? get dictation => null;
  bool get dictationBusy => false;
  bool get dictationFinalizing => isTranscribing;

  static final Map<String, bool> _globalConfirmedReady = <String, bool>{};
  static final Map<String, Future<Map<String, dynamic>?>> _inFlightReadiness =
      <String, Future<Map<String, dynamic>?>>{};

  @visibleForTesting
  static Future<Map<String, dynamic>> Function(SettingsService)?
  debugReadinessProbe;

  static String _readinessKey(SettingsService settings) =>
      '${settings.host}|${settings.token}';

  @visibleForTesting
  static void resetReadinessCache() {
    _globalConfirmedReady.clear();
    _inFlightReadiness.clear();
  }

  bool _confirmedReady = false;
  String? _warmAttemptedKey;

  void syncSettings(SettingsService settings) {
    final changed =
        _settings.host != settings.host || _settings.token != settings.token;
    _settings = settings;
    if (changed) _confirmedReady = false;
    _warmReadiness();
  }

  void _warmReadiness() {
    if (debugReadinessProbe != null || _settings.host.trim().isEmpty) return;
    final key = _readinessKey(_settings);
    if (_warmAttemptedKey == key) return;
    _warmAttemptedKey = key;
    unawaited(_startCachedProbe(_settings, key));
  }

  static Future<Map<String, dynamic>?> _startCachedProbe(
    SettingsService settings,
    String key,
  ) {
    final existing = _inFlightReadiness[key];
    if (existing != null) return existing;
    final future = () async {
      try {
        final result = await _defaultProbe(settings);
        if (result['ready'] == true) _globalConfirmedReady[key] = true;
        return result;
      } catch (_) {
        return null;
      }
    }();
    _inFlightReadiness[key] = future;
    future.whenComplete(() {
      if (identical(_inFlightReadiness[key], future)) {
        _inFlightReadiness.remove(key);
      }
    });
    return future;
  }

  static Future<Map<String, dynamic>> _defaultProbe(SettingsService settings) =>
      ManageService(settings: settings).fetchVoiceReadiness();

  Future<bool> _voiceReady(BuildContext context) async {
    final probe = debugReadinessProbe;
    if (probe != null) {
      if (_confirmedReady) return true;
      Map<String, dynamic> result;
      try {
        result = await probe(_settings);
      } catch (_) {
        return true;
      }
      if (result['ready'] != false) {
        _confirmedReady = result['ready'] == true;
        return true;
      }
      if (context.mounted) {
        await showVoiceSetupSheet(context, _settings, readiness: result);
      }
      return false;
    }

    final key = _readinessKey(_settings);
    if (_confirmedReady || _globalConfirmedReady[key] == true) {
      _confirmedReady = true;
      return true;
    }
    final result = await _startCachedProbe(_settings, key);
    if (result == null || result['ready'] != false) {
      _confirmedReady = result?['ready'] == true;
      return true;
    }
    if (context.mounted) {
      await showVoiceSetupSheet(context, _settings, readiness: result);
    }
    return false;
  }

  Future<void> toggleMic(BuildContext context) async {
    _host = context;
    if (isTranscribing) return;
    if (isRecording) {
      await _stopAndTranscribe(context);
      return;
    }
    if (_transcript != null) return;
    if (!await _voiceReady(context) || !context.mounted) return;
    final attempt = ++_attempt;
    final started = await _ensureClip().start();
    if (!context.mounted || attempt != _attempt) return;
    if (!started) {
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(SnackBar(content: Text(t('voiceStreamStopped'))));
      return;
    }
    notifyListeners();
  }

  Future<void> _stopAndTranscribe(BuildContext context) async {
    final clip = _clip;
    if (clip == null || !clip.isRecording) return;
    final attempt = ++_attempt;
    notifyListeners();
    try {
      final text = (await clip.stopAndTranscribe(_settings)).trim();
      if (!context.mounted || attempt != _attempt) return;
      if (text.isEmpty) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(t('voiceEmpty')),
            backgroundColor: const Color(0xFF8b9cae),
          ),
        );
      } else {
        _transcript = text;
      }
    } on VoiceClipException catch (error) {
      if (!context.mounted || attempt != _attempt) return;
      if (error.code == 'voice_not_ready' || error.statusCode == 503) {
        _offerSetup(context);
      } else {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(
            content: Text(error.toString()),
            backgroundColor: const Color(0xFFb64e43),
            action: SnackBarAction(
              label: t('voiceSettings'),
              onPressed: () {
                if (!context.mounted) return;
                Navigator.of(context).push(
                  MaterialPageRoute<void>(
                    builder: (_) => VoiceSettingsScreen(settings: _settings),
                  ),
                );
              },
            ),
          ),
        );
      }
    } finally {
      if (_host?.mounted == true) notifyListeners();
    }
  }

  void _offerSetup(BuildContext context) {
    _confirmedReady = false;
    _globalConfirmedReady.remove(_readinessKey(_settings));
    unawaited(showVoiceSetupSheet(context, _settings));
  }

  /// Discard the active recording or the transcript waiting for a choice.
  Future<void> cancel() async {
    _attempt++;
    _transcript = null;
    if (_clip?.isRecording == true) await _clip!.cancel();
    if (_host?.mounted == true) notifyListeners();
  }

  /// Insert the completed transcript into the host input and leave it editable.
  void insertTranscript() {
    final text = _transcript?.trim();
    if (text == null || text.isEmpty) return;
    final current = _target.text.trimRight();
    _target.text = current.isEmpty ? text : '$current\n$text';
    _target.selection = TextSelection.collapsed(offset: _target.text.length);
    _pendingVoiceRaw = _pendingVoiceRaw == null
        ? text
        : '${_pendingVoiceRaw!}\n$text';
    _transcript = null;
    notifyListeners();
  }

  /// Insert then invoke the host's normal send pipeline. Terminal hosts omit
  /// the callback, so their HUD has no send action.
  Future<void> sendTranscript() async {
    if (!showSendButton || _onSend == null || !hasTranscript) return;
    insertTranscript();
    await _onSend();
  }

  String? get pendingVoiceRaw => _pendingVoiceRaw;

  /// Retained for the existing chat send pipeline. One-shot STT has no feedback
  /// endpoint, so there is deliberately no background realtime call here.
  void reportVoiceFeedback(String sentText) {}

  void clearPendingVoice() {
    _pendingVoiceRaw = null;
    _transcript = null;
    if (_host?.mounted == true) notifyListeners();
  }

  void _onTargetChanged() {
    if (_target.text.trim().isEmpty) {
      _pendingVoiceRaw = null;
    }
  }

  @override
  void dispose() {
    _attempt++;
    _host = null;
    _target.removeListener(_onTargetChanged);
    _clip?.dispose();
    super.dispose();
  }
}

/// Deprecated compatibility type for old test/integration injection points.
/// The returned object is intentionally opaque and is never invoked.
typedef VoiceDictationBuilder = Object Function(SettingsService settings);

typedef VoiceClipBuilder = VoiceClipRecording Function();

class VoiceMicButton extends StatelessWidget {
  const VoiceMicButton({
    super.key,
    required this.controller,
    this.enabled = true,
    this.color = const Color(0xFF6f8096),
    this.iconSize = 20,
  });

  final VoiceComposerController controller;
  final bool enabled;
  final Color color;
  final double iconSize;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        final active = controller.isRecording;
        final busy = controller.isTranscribing;
        final onTap = enabled && !busy && !controller.hasTranscript
            ? () => controller.toggleMic(context)
            : null;
        return GestureDetector(
          onTap: onTap,
          child: SizedBox(
            width: 34,
            height: 40,
            child: Icon(
              busy
                  ? Icons.hourglass_top_rounded
                  : active
                  ? Icons.stop_circle_rounded
                  : Icons.mic_rounded,
              color: active || busy
                  ? const Color(0xFF0965cf)
                  : onTap != null
                  ? color
                  : const Color(0xFF8b9cae),
              size: iconSize,
            ),
          ),
        );
      },
    );
  }
}

/// One-shot recording HUD. It intentionally contains no partial transcript or
/// refine action. The terminal uses the same widget with its send action hidden.
class VoiceDictationHud extends StatelessWidget {
  const VoiceDictationHud({super.key, required this.controller});

  final VoiceComposerController controller;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: controller,
      builder: (ctx, _) {
        final transcript = controller._transcript;
        final accent = controller.isTranscribing
            ? const Color(0xFF0965cf)
            : const Color(0xFF6f8096);
        return Container(
          padding: const EdgeInsets.all(10),
          decoration: BoxDecoration(
            color: const Color(0xFFf4f8fd),
            border: Border.all(color: accent),
            borderRadius: BorderRadius.circular(10),
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                children: [
                  Icon(
                    controller.isTranscribing
                        ? Icons.hourglass_top_rounded
                        : controller.isRecording
                        ? Icons.mic_rounded
                        : Icons.check_circle_outline_rounded,
                    size: 15,
                    color: accent,
                  ),
                  const SizedBox(width: 6),
                  Expanded(
                    child: Text(
                      controller.isRecording
                          ? t('voiceListening')
                          : controller.isTranscribing
                          ? t('voiceFinalizing')
                          : t('voiceRecognition'),
                      style: const TextStyle(
                        color: Color(0xFF6f8096),
                        fontSize: 11,
                      ),
                    ),
                  ),
                ],
              ),
              if (transcript != null) ...[
                const SizedBox(height: 8),
                Row(
                  mainAxisAlignment: MainAxisAlignment.end,
                  children: [
                    TextButton(
                      onPressed: () => unawaited(controller.cancel()),
                      child: Text(t('cancel')),
                    ),
                    const SizedBox(width: 4),
                    OutlinedButton(
                      onPressed: controller.insertTranscript,
                      child: Text(t('useOriginalText')),
                    ),
                    if (controller.showSendButton &&
                        controller._onSend != null) ...[
                      const SizedBox(width: 4),
                      FilledButton.icon(
                        onPressed: () => unawaited(controller.sendTranscript()),
                        icon: const Icon(Icons.send_rounded, size: 16),
                        label: Text(t('voiceSubmit')),
                        style: FilledButton.styleFrom(
                          backgroundColor: const Color(0xFF0965cf),
                          foregroundColor: Colors.white,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 12,
                            vertical: 4,
                          ),
                        ),
                      ),
                    ],
                  ],
                ),
              ] else if (controller.isRecording || controller.isTranscribing)
                Align(
                  alignment: Alignment.centerRight,
                  child: TextButton(
                    onPressed: () => unawaited(controller.cancel()),
                    child: Text(t('cancel')),
                  ),
                ),
            ],
          ),
        );
      },
    );
  }
}
