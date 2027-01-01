import 'package:flutter/material.dart';

import '../../i18n.dart';
import '../../models/message.dart';
import '../../theme.dart';

/// 智能池旁的一次性「升档 / 降档」紧凑微胶囊：
/// - 未选中时只展示极简双箭头 `↑ | ↓`，把最大宽度留给运行配置/模型名；
/// - 点中某一侧后该侧高亮并展开文字（如 `↑ 升档` / `↓ 降档`），明确提示已挂起
///   一次性调档；再次点击同一侧即取消。
///
/// [pill] 为 `false` 时对齐聊天页 `RunChip`（高 25px、圆角 6px）；
/// 为 `true` 时对齐 Air 新建任务卡片的 `_Pill`（高 30px、全胶囊圆角）。
class SmartTierNudgeControl extends StatelessWidget {
  const SmartTierNudgeControl({
    super.key,
    required this.value,
    required this.onChanged,
    this.pill = false,
  });

  static const upKey = Key('smart-tier-nudge-up');
  static const downKey = Key('smart-tier-nudge-down');

  static const _ink = Color(0xFF6B46B8);
  static const _bg = Color(0xFFF7F3FF);
  static const _hover = Color(0xFFEFE7FF);
  static const _armedBg = Color(0xFFE3D6FF);
  static const _border = Color(0xFFDDD2F4);
  static const _borderArmed = Color(0xFFB79EF0);
  static const _divider = Color(0xFFE2D9F7);

  final SmartTierNudge? value;
  final ValueChanged<SmartTierNudge?>? onChanged;
  final bool pill;

  @override
  Widget build(BuildContext context) {
    final radius = pill ? AppColors.radiusPill : 6.0;
    final height = pill ? 30.0 : 25.0;
    final armed = value != null;

    return AnimatedContainer(
      duration: const Duration(milliseconds: 150),
      curve: Curves.easeOutCubic,
      height: height,
      decoration: BoxDecoration(
        color: _bg,
        border: Border.all(color: armed ? _borderArmed : _border),
        borderRadius: BorderRadius.circular(radius),
      ),
      child: ClipRRect(
        borderRadius: BorderRadius.circular(
          pill ? AppColors.radiusPill : radius - 1,
        ),
        child: Material(
          type: MaterialType.transparency,
          child: Row(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              _NudgeHalf(
                buttonKey: upKey,
                arrow: '↑',
                label: t('airTierNudgeUp'),
                tooltip: t('airTierNudgeUpTitle'),
                selected: value == SmartTierNudge.up,
                pill: pill,
                onTap: onChanged == null
                    ? null
                    : () => onChanged!(
                        value == SmartTierNudge.up ? null : SmartTierNudge.up,
                      ),
              ),
              Container(
                width: 1,
                margin: const EdgeInsets.symmetric(vertical: 4),
                color: _divider,
              ),
              _NudgeHalf(
                buttonKey: downKey,
                arrow: '↓',
                label: t('airTierNudgeDown'),
                tooltip: t('airTierNudgeDownTitle'),
                selected: value == SmartTierNudge.down,
                pill: pill,
                onTap: onChanged == null
                    ? null
                    : () => onChanged!(
                        value == SmartTierNudge.down
                            ? null
                            : SmartTierNudge.down,
                      ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _NudgeHalf extends StatelessWidget {
  const _NudgeHalf({
    required this.buttonKey,
    required this.arrow,
    required this.label,
    required this.tooltip,
    required this.selected,
    required this.pill,
    required this.onTap,
  });

  final Key buttonKey;
  final String arrow;
  final String label;
  final String tooltip;
  final bool selected;
  final bool pill;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final enabled = onTap != null;
    final horizontalPadding = pill
        ? (selected ? 10.0 : 9.0)
        : (selected ? 7.5 : 7.0);
    return Tooltip(
      message: tooltip,
      child: Semantics(
        button: true,
        selected: selected,
        enabled: enabled,
        label: label,
        child: InkWell(
          key: buttonKey,
          onTap: onTap,
          hoverColor: SmartTierNudgeControl._hover,
          splashColor: SmartTierNudgeControl._armedBg,
          highlightColor: SmartTierNudgeControl._hover,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 150),
            curve: Curves.easeOutCubic,
            color: selected
                ? SmartTierNudgeControl._armedBg
                : Colors.transparent,
            padding: EdgeInsets.symmetric(horizontal: horizontalPadding),
            alignment: Alignment.center,
            child: AnimatedSize(
              duration: const Duration(milliseconds: 150),
              curve: Curves.easeOutCubic,
              alignment: Alignment.center,
              child: Text(
                selected ? label : arrow,
                maxLines: 1,
                softWrap: false,
                style: TextStyle(
                  fontSize: pill ? 12 : 11,
                  height: 1.1,
                  fontWeight: selected ? FontWeight.w700 : FontWeight.w600,
                  color: enabled
                      ? SmartTierNudgeControl._ink
                      : SmartTierNudgeControl._ink.withValues(alpha: 0.45),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
