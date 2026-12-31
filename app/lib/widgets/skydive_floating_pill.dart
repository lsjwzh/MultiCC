import 'dart:async';

import 'package:flutter/material.dart';

import '../services/settings_service.dart';
import '../services/skydive_service.dart';
import '../screens/skydive_settings_screen.dart';
import 'skydive_onboarding_sheet.dart';

class SkydiveFloatingPill extends StatefulWidget {
  const SkydiveFloatingPill({
    super.key,
    required this.settings,
    required this.service,
    this.viewedPtsUs,
  });

  final SettingsService settings;
  final SkydiveService service;
  final int? viewedPtsUs;

  @override
  State<SkydiveFloatingPill> createState() => _SkydiveFloatingPillState();
}

class _SkydiveFloatingPillState extends State<SkydiveFloatingPill> {
  bool _expanded = true;
  bool _muted = false;
  bool _opening = false;
  Timer? _heartbeat;
  final _text = TextEditingController();

  @override
  void initState() {
    super.initState();
    _heartbeat = Timer.periodic(const Duration(milliseconds: 500), (_) {
      final pts = widget.viewedPtsUs;
      if (pts != null && widget.service.state == SkydiveSessionState.active) {
        widget.service.syncPts(pts);
      }
    });
  }

  @override
  void dispose() {
    _heartbeat?.cancel();
    _text.dispose();
    super.dispose();
  }

  Future<void> _toggle() async {
    if (widget.service.state == SkydiveSessionState.active ||
        widget.service.state == SkydiveSessionState.connecting) {
      await widget.service.disconnect();
      return;
    }
    if (_opening) return;
    setState(() => _opening = true);
    try {
      final readiness = await widget.service.fetchReadiness();
      if (!mounted) return;
      if (readiness.ready) {
        await widget.service.connect(viewedPtsUs: widget.viewedPtsUs);
      } else {
        await SkydiveOnboardingSheet.show(context, service: widget.service);
      }
    } catch (_) {
      if (mounted) {
        await SkydiveOnboardingSheet.show(context, service: widget.service);
      }
    } finally {
      if (mounted) setState(() => _opening = false);
    }
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: widget.service,
    builder: (context, _) {
      final service = widget.service;
      final active = service.state == SkydiveSessionState.active;
      final label = service.state == SkydiveSessionState.connecting
          ? '连接中…'
          : service.state == SkydiveSessionState.error
          ? '共驾出错'
          : service.micOwner != null && !active
          ? '被 ${service.micOwner} 夺麦'
          : active
          ? (service.userTranscript.isNotEmpty ? '正在聆听' : '活跃聆听')
          : '💤 待机 · 0 计费';
      return Positioned(
        top: MediaQuery.paddingOf(context).top + 54,
        left: 12,
        right: 12,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (service.confirmId != null) _confirmBanner(service),
            Align(
              alignment: Alignment.topLeft,
              child: Material(
                color: const Color(0xe8172331),
                borderRadius: BorderRadius.circular(22),
                child: InkWell(
                  borderRadius: BorderRadius.circular(22),
                  onTap: _toggle,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 8,
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(
                          active ? Icons.graphic_eq : Icons.mic_none,
                          color: Colors.lightBlueAccent,
                          size: 18,
                        ),
                        const SizedBox(width: 6),
                        Flexible(
                          child: Text(
                            'Skydive · $label',
                            overflow: TextOverflow.ellipsis,
                            maxLines: 1,
                            style: const TextStyle(
                              color: Colors.white,
                              fontSize: 12,
                            ),
                          ),
                        ),
                        if (active) ...[
                          const SizedBox(width: 8),
                          SizedBox(
                            width: 24,
                            child: LinearProgressIndicator(
                              value: service.level.clamp(0.0, 1.0),
                            ),
                          ),
                        ],
                        IconButton(
                          icon: Icon(
                            _expanded ? Icons.expand_less : Icons.expand_more,
                            size: 18,
                          ),
                          color: Colors.white70,
                          onPressed: () =>
                              setState(() => _expanded = !_expanded),
                        ),
                        IconButton(
                          icon: Icon(
                            _muted ? Icons.mic_off : Icons.mic,
                            size: 18,
                          ),
                          color: Colors.white70,
                          onPressed: () {
                            setState(() => _muted = !_muted);
                            service.muted = _muted;
                          },
                        ),
                        IconButton(
                          icon: const Icon(Icons.settings_outlined, size: 18),
                          color: Colors.white70,
                          onPressed: () {
                            unawaited(
                              Navigator.of(context).push(
                                MaterialPageRoute<void>(
                                  builder: (_) => SkydiveSettingsScreen(
                                    settings: widget.settings,
                                    service: service,
                                  ),
                                ),
                              ),
                            );
                          },
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
            if (_expanded && active)
              Container(
                margin: const EdgeInsets.only(top: 4),
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 6,
                ),
                decoration: BoxDecoration(
                  color: const Color(0xd9172331),
                  borderRadius: BorderRadius.circular(12),
                ),
                child: Row(
                  children: [
                    Expanded(
                      child: Text(
                        service.userTranscript.isNotEmpty
                            ? '你：${service.userTranscript}'
                            : service.assistantTranscript.isNotEmpty
                            ? 'AI：${service.assistantTranscript}'
                            : '说出指令，或输入文字',
                        style: const TextStyle(
                          color: Colors.white70,
                          fontSize: 12,
                        ),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    SizedBox(
                      width: 120,
                      height: 32,
                      child: TextField(
                        controller: _text,
                        style: const TextStyle(
                          color: Colors.white,
                          fontSize: 12,
                        ),
                        decoration: const InputDecoration(
                          hintText: '文字指令',
                          isDense: true,
                        ),
                        onSubmitted: (v) {
                          widget.service.sendText(
                            v,
                            viewedPtsUs: widget.viewedPtsUs,
                          );
                          _text.clear();
                        },
                      ),
                    ),
                  ],
                ),
              ),
          ],
        ),
      );
    },
  );

  Widget _confirmBanner(SkydiveService service) {
    final remaining = service.confirmExpiresAt?.difference(DateTime.now());
    final duration = remaining == null || remaining.isNegative
        ? Duration.zero
        : remaining > const Duration(minutes: 5)
        ? const Duration(minutes: 5)
        : remaining;
    return Material(
      color: const Color(0xff9a5415),
      borderRadius: BorderRadius.circular(12),
      child: Padding(
        padding: const EdgeInsets.all(8),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                const Icon(Icons.warning_amber_rounded, color: Colors.white),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    service.confirmLabel ?? '确认执行高危操作？',
                    style: const TextStyle(color: Colors.white, fontSize: 12),
                  ),
                ),
                TextButton(
                  onPressed: service.confirmAction,
                  child: const Text(
                    '确认执行',
                    style: TextStyle(color: Colors.white),
                  ),
                ),
                TextButton(
                  onPressed: service.abortAction,
                  child: const Text(
                    '取消',
                    style: TextStyle(color: Colors.white70),
                  ),
                ),
              ],
            ),
            if (service.confirmExpiresAt != null)
              TweenAnimationBuilder<double>(
                tween: Tween(begin: 1, end: 0),
                duration: duration,
                builder: (_, value, __) =>
                    LinearProgressIndicator(value: value),
              ),
          ],
        ),
      ),
    );
  }
}
