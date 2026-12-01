"""只有发布或交接需要会话处理时才输出匹配轮询的标记。"""
import os
from pathlib import Path

from batch_scripts import batch_number
from batch_wakeups import batch, read, release_handed_off, retire_receipt, retire_release


def observe():
    state = read(batch/'release-coordinator.json')
    if release_handed_off(state):
        retire_release(state)
        return
    gate = read(batch/'gate-operation.json')
    if gate.get('attempt'):
        retire_receipt(Path(gate['attempt']), gate['operationId'])
    stage = state.get('stage')
    if state.get('pid'):
        try:
            os.kill(state['pid'], 0)
            if stage not in ('needs-review', 'gate-failed', 'published'):
                return
        except ProcessLookupError:
            pass
    print(f'B{batch_number(batch)}_RELEASE_V2_ACTION', stage, state.get('op'),
          state.get('detail', '请核实发布及交接状态'))


if __name__ == '__main__':
    observe()
