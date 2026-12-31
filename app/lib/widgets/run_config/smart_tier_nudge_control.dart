import 'package:flutter/material.dart';

import '../../i18n.dart';
import '../../models/message.dart';

class SmartTierNudgeControl extends StatelessWidget {
  const SmartTierNudgeControl({
    super.key,
    required this.value,
    required this.onChanged,
  });

  final SmartTierNudge? value;
  final ValueChanged<SmartTierNudge?>? onChanged;

  @override
  Widget build(BuildContext context) {
    return Wrap(
      spacing: 4,
      children: [
        for (final (direction, label, title) in const [
          (SmartTierNudge.up, 'airTierNudgeUp', 'airTierNudgeUpTitle'),
          (SmartTierNudge.down, 'airTierNudgeDown', 'airTierNudgeDownTitle'),
        ])
          Tooltip(
            message: t(title),
            child: ChoiceChip(
              label: Text(t(label)),
              selected: value == direction,
              showCheckmark: false,
              onSelected: onChanged == null
                  ? null
                  : (selected) => onChanged!(selected ? direction : null),
            ),
          ),
      ],
    );
  }
}
