import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:multicc_app/models/message.dart';
import 'package:multicc_app/theme.dart';
import 'package:multicc_app/utils/cli_display.dart';
import 'package:multicc_app/widgets/run_config/run_config_lanes.dart';

// App 侧的 CLI 展示表（app/lib/utils/cli_display.dart）就是 SessionCli.displayName /
// .color 的唯一来源。三端（服务端 cli-capability.js / Web provider-catalog.js / 这里）
// 的一致性由 tests/test-cli-display-parity.js 在 node 侧锁；这个文件守 App 自己的两条
// 规矩：未知 id 不冒充别的产品，以及每个枚举档位都能在这张表里查到。
void main() {
  test('Antigravity and Gemini are both available in automatic routing', () {
    expect(kAutoLanes, contains('agy'));
    expect(kAutoLanes, contains('gemini'));
    expect(kLaneProtocols['agy'], containsAll(['anthropic', 'openai_responses']));
    expect(kLaneProtocols['gemini'], containsAll(['anthropic', 'openai_responses']));
  });

  test('every SessionCli tier resolves through the shared display table', () {
    for (final cli in SessionCli.values) {
      if (canonicalCliLane(cli.name) != cli.name) {
        // 退役别名：没有自己的展示行，但解析到接替它的车道。
        expect(kCliDisplays[cli.name], isNull);
        expect(cli.displayName, kCliDisplays[canonicalCliLane(cli.name)]!.name);
        continue;
      }
      final entry = kCliDisplays[cli.name];
      expect(entry, isNotNull, reason: '${cli.name} 不在 kCliDisplays 里');
      expect(cli.displayName, entry!.name);
      expect(cli.color, entry.color);
      expect(cli.supportsProvider, !entry.providerless);
    }
  });

  test('unknown ids keep their own name instead of falling back to Claude', () {
    // 旧代码在这里回落成 'Claude'（dashboard 的两处 switch）：一个没见过的 CLI 会
    // 被显示成完全不同的产品，比露出内部 id 更难查。
    expect(cliDisplayName('mystery-cli'), 'mystery-cli');
    expect(cliDisplayName('claude-next'), 'claude-next');
    expect(cliDisplayName(''), '');
    expect(cliDisplayName(null), '');
    expect(cliDisplayColor('mystery-cli'), AppColors.faint);
    expect(cliShortMark('mystery-cli'), 'M');
    expect(cliShortMark(''), '?');
    expect(cliProviderless('mystery-cli'), isFalse);
  });

  test('ids are matched regardless of casing and padding', () {
    expect(cliDisplayName(' CODEX '), 'Codex');
    expect(cliDisplayName('ZCode'), 'ZCode');
    expect(cliDisplayColor('codebuddy'), AppColors.codebuddy);
  });

  test('the app names match the server adapter label for the same id', () {
    expect(cliDisplayName('claude'), 'Claude');
    // 2026-12：每个家族只剩一条 id（claude = Agent SDK，codex = App Server），
    // 退役的 claude-exp / codex-exp 只作为输入别名折叠回家族。
    expect(cliDisplayName('claude-exp'), 'Claude');
    expect(cliDisplayName('codex'), 'Codex');
    expect(cliDisplayName('codex-exp'), 'Codex');
    expect(cliShortMark('claude-exp'), 'C');
    expect(cliShortMark('codex'), 'X');
    expect(cliShortMark('codex-exp'), 'X');
    expect(cliDisplayName('opencode'), 'OpenCode');
    expect(cliDisplayName('zcode'), 'ZCode');
    expect(cliDisplayName('qoder'), 'Qoder CN');
    expect(cliDisplayName('kimi'), 'Kimi Code');
    expect(cliDisplayName('codebuddy'), 'WorkBuddy');
    expect(cliDisplayName('dsh'), 'DSH');
    expect(cliDisplayName('pi'), 'Pi');
    expect(cliEngine('pi'), 'pi --mode json');
    expect(cliProviderless('pi'), isTrue);
    expect(cliOffersIn('pi', 'chat'), isTrue);
    expect(cliOffersIn('pi', 'terminal'), isTrue);
    expect(cliDisplayName('gemini'), 'Gemini');
    expect(cliDisplayName('grok'), 'Grok');
  });

  test('the small line names the engine under the two promoted lanes', () {
    // 小字：扶正的常驻车道写它底下的引擎，其余车道写自己的 id —— 终端里那行
    // 小字指的就是要跑的命令。
    expect(cliEngine('claude'), 'Claude Agent SDK');
    expect(cliEngine('claude-exp'), 'Claude Agent SDK', reason: '退役 id 折叠到 claude');
    expect(cliEngine('codex-exp'), 'Codex App Server');
    expect(cliEngine('codex'), 'Codex App Server');
    // ACP 三家的 chat 小字是桥的形态，终端仍是原生命令。
    expect(cliEngine('opencode'), 'opencode acp');
    expect(cliEngine('gemini'), 'gemini acp');
    expect(cliEngine('grok'), 'grok acp');
    expect(cliEngine('mystery-cli'), 'mystery-cli');
    expect(cliEngine(null), '');
    expect(kCliDisplays['claude-exp'], isNull, reason: '退役 id 没有自己的行');
    expect(kCliDisplays['codex-exp'], isNull, reason: '退役 id 没有自己的行');
    expect(kCliDisplays['codex']!.engine, 'Codex App Server');
  });

  test('one id per family runs both kinds; aliases fold into it', () {
    // `claude` / `codex` 都是同一 id 两场景：chat 走常驻引擎，终端跑同名可执行
    // 文件。旧的一次性 chat 车道已删除。
    expect(cliOffersIn('claude', 'chat'), isTrue);
    expect(cliOffersIn('claude', 'terminal'), isTrue);
    expect(cliOffersIn('codex', 'chat'), isTrue);
    expect(cliOffersIn('codex', 'terminal'), isTrue);
    expect(cliOffersIn('claude-exp', 'chat'), isTrue, reason: '退役 id 折叠到 claude');
    expect(cliOffersIn('claude-exp', 'terminal'), isTrue);
    expect(cliOffersIn('codex-exp', 'chat'), isTrue, reason: '退役 id 折叠到 codex');
    expect(cliOffersIn('codex-exp', 'terminal'), isTrue);
    // 两条车道都给的（如 opencode）与没听说过的 id 一样，两种会话都给。
    expect(cliOffersIn('opencode', 'chat'), isTrue);
    expect(cliOffersIn('opencode', 'terminal'), isTrue);
    expect(cliOffersIn('mystery-cli', 'chat'), isTrue);
    expect(cliOffersIn('mystery-cli', 'terminal'), isTrue);
    // 记录里的空格与大小写不改变答案。
    expect(cliOffersIn(' CLAUDE ', ' Terminal '), isTrue);
    expect(kCliDisplays['claude']!.offersIn('chat'), isTrue);
    expect(kCliDisplays['claude']!.offersIn('terminal'), isTrue);
  });

  test('no live lane reports a replacement', () {
    // 与 Web / 服务端同一条事实（native/core/src/cli_capability.rs 的 deprecated
    // 列），由三端一致性测试钉住。旧的一次性 codex 车道已删除。
    expect(cliDeprecated('codex'), isFalse);
    expect(cliReplacedBy('codex'), isNull);
    expect(cliDeprecated('codex-exp'), isFalse);
    expect(cliReplacedBy('codex-exp'), isNull);
    expect(cliDeprecated('gemini'), isFalse);
    expect(cliReplacedBy('gemini'), isNull);
    expect(cliOffersIn('gemini', 'chat'), isTrue);
    expect(cliOffersIn('gemini', 'terminal'), isTrue);
    expect(cliOffersIn('agy', 'chat'), isTrue);
    expect(cliOffersIn('agy', 'terminal'), isTrue);
    for (final id in kCliDisplays.keys.where((id) => id != 'codex')) {
      expect(cliDeprecated(id), isFalse, reason: '$id is not on the way out');
      expect(cliReplacedBy(id), isNull);
    }
    // 没听说过的 id 与退役无关，也不该抛错。
    expect(cliDeprecated('mystery-cli'), isFalse);
    expect(cliReplacedBy('mystery-cli'), isNull);
  });

  test('native-account CLIs are the providerless set', () {
    final providerless = kCliDisplays.entries
        .where((e) => e.value.providerless)
        .map((e) => e.key)
        .toList()
      ..sort();
    expect(providerless, ['agy', 'codebuddy', 'commandcode', 'gemini', 'pi', 'qoder']);
  });

  test('a lane answers its family name, and the family table is the only structure', () {
    // 一个 CLI 是**家族**：claude 在 chat 里那行叫 Claude（小字 Claude Agent SDK），
    // 在终端里那行也叫 Claude（小字 `claude`），**对外**只有一个名字。
    expect(cliFamilyOf('claude'), 'claude');
    expect(cliFamilyOf('claude-exp'), 'claude');
    expect(cliFamilyName('claude'), 'Claude');
    expect(cliFamilyName('claude-exp'), 'Claude');
    expect(cliDisplayName('claude'), 'Claude', reason: '终端那行照实写家族名');
    expect(cliFamilyOf(' CODEX '), 'codex');
    expect(cliFamilyOf('mystery-cli'), isNull);
    expect(cliFamilyName('mystery-cli'), 'mystery-cli');
    expect(cliFamilyName(null), '');
    // 家族在每个场景里给的衍生：claude 的 chat 现在只有一条常驻车道（`claude -p`
    // 已删除），terminal 就是 claude 命令本身。
    expect(
      cliLanesOf('claude', 'chat').map((l) => '${l.lane}/${l.label}/${l.engine}/${l.offered}').toList(),
      <String>['claude/Claude/Claude Agent SDK/true'],
    );
    expect(
      cliLanesOf('claude', 'terminal').map((l) => '${l.lane}/${l.label}/${l.engine}/${l.offered}').toList(),
      <String>['claude/Claude/claude/true'],
    );
    // 没写 lanes 的家族：两种场景各一条自身，两边都提供。
    for (final id in <String>['zcode', 'kimi']) {
      expect(cliLanesOf(id, 'chat').single.lane, id);
      expect(cliLanesOf(id, 'terminal').single.lane, id);
      expect(cliLanesOf(id, 'chat').single.offered, isTrue);
      expect(cliLanesOf(id, 'chat').single.label, cliFamilyName(id));
    }
    // ACP 三家：同一个 id，两种场景的小字不同（chat 是桥，terminal 是原生命令），
    // 所以它们必须逐场景写衍生，而不能靠「没写 lanes」那条默认规则。
    for (final id in <String>['opencode', 'gemini', 'grok']) {
      expect(cliLanesOf(id, 'chat').single.engine, '$id acp');
      expect(cliLanesOf(id, 'terminal').single.engine, id);
      expect(cliLanesOf(id, 'chat').single.label, cliFamilyName(id));
    }
    // 摊平的车道表不多不少，正好是家族表投影出来的那些车道。
    final declared = <String>[];
    for (final kind in kCliKinds) {
      for (final id in kCliFamilies.keys) {
        for (final lane in cliLanesOf(id, kind)) {
          if (!declared.contains(lane.lane)) declared.add(lane.lane);
        }
      }
    }
    expect(declared..sort(), kCliDisplays.keys.toList()..sort());
    // 场景名与家族名都容忍空格大小写；不认识的场景答空，不抛错。
    expect(cliLanesOf(' CLAUDE ', ' Chat ').first.lane, 'claude');
    expect(cliLanesOf('claude', 'nowhere'), isEmpty);
    expect(cliLanesOf('mystery-cli', 'chat'), isEmpty);
    expect(cliFamiliesFor('chat'), contains('claude'));
    expect(cliFamiliesFor('nowhere'), isEmpty);
  });

  test('the upgrade unit is the family, and a bundled engine says so', () {
    // 「CLI 更新」列出的是 CLI 制品，而制品是家族的：按 codex 或 codex-exp 问，答的
    // 是同一条命令；claude 的 chat 引擎（Agent SDK）随 MultiCC 走，装不到它，但同一
    // id 的终端制品仍归家族升级。
    expect(cliUpdateOf('codex-exp')!.command, cliUpdateOf('codex')!.command);
    expect(cliUpdateOf('claude-exp')!.package, '@anthropic-ai/claude-code');
    expect(cliUpdateOf('claude-exp')!.auto, isTrue);
    expect(cliUpdateOf('zcode')!.auto, isFalse);
    expect(cliUpdateOf('zcode')!.manual, isNotEmpty);
    expect(cliUpdateOf('mystery-cli'), isNull);
    expect(cliUpdateOf('gemini')!.package, '@google/gemini-cli');
    expect(cliUpdateSpecs().keys.toSet(), kCliFamilies.keys.toSet());
    expect(cliIsBundled('claude-exp'), isTrue);
    expect(cliIsBundled('claude'), isTrue);
    expect(cliHasOwnArtifact('claude'), isTrue, reason: 'claude 还有终端制品');
    expect(cliIsBundled('mystery-cli'), isFalse);
    final bundled = cliBundledEnginesOf('claude');
    expect(bundled.single.lane, 'claude');
    expect(bundled.single.engine, 'Claude Agent SDK');
    expect(bundled.single.kind, 'chat');
    expect(cliBundledEnginesOf('codex'), isEmpty);
    expect(cliBundledEnginesOf('mystery-cli'), isEmpty);
    // 一条车道是不是 bundled，逐场景问都答同一个值（它挂在车道上，不是场景上）。
    for (final id in kCliDisplays.keys) {
      expect(cliIsBundled(id), cliBundledEnginesOf(id).any((e) => e.lane == id));
    }
  });

  test('brand colours stay distinguishable per product family', () {
    // 每个 id 都有颜色，且同一家族的两档（claude/claude-exp、codex/codex-exp）共享
    // 品牌色是有意的 —— 名字分开，颜色不另造一个。
    for (final id in kCliDisplays.keys) {
      expect(cliDisplayColor(id), isA<Color>());
      expect(cliDisplayColor(id), isNot(AppColors.faint), reason: '$id 缺品牌色');
    }
    expect(cliDisplayColor('claude'), cliDisplayColor('claude-exp'));
    expect(cliDisplayColor('codex'), cliDisplayColor('codex-exp'));
    expect(cliDisplayColor('kimi'), isNot(cliDisplayColor('zcode')));
  });
}
