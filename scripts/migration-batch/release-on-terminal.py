"""接收门禁结果，核实同一版本的回执，发布并将执行交给下一批。"""
from contextlib import closing
import fcntl
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import time

from batch_scripts import batch_number, next_directory
from batch_wakeups import (batch, read, register, retire_receipt, retire_release,
                           save, signed_ack)

state_path = batch / 'release-coordinator.json'


def record(stage, **fields):
    state = dict(stage=stage, pid=os.getpid(), time=time.time(), **fields)
    save(state_path, state)
    return state


def wait_for(directory, ready):
    fd = os.open(directory, os.O_RDONLY)
    try:
        with closing(select.kqueue()) as events:
            event = select.kevent(fd, filter=select.KQ_FILTER_VNODE,
                                  flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                                  fflags=select.KQ_NOTE_WRITE)
            events.control([event], 0, 0)
            while not ready():
                events.control(None, 1, None)
    finally:
        os.close(fd)


def request_session_receipt(op, attempt, due):
    if not signed_ack(attempt, op):
        record('awaiting-session-receipt', op=op, tree=read(batch/'gate-operation.json')['sourceTree'])
        number = batch_number(batch)
        marker = f'B{number}_RECEIPT_ACTION'
        old = read(attempt/'session-receipt-wait.json')
        if old.get('op') == op:
            due = old.get('due', due)
        wid = register([sys.executable, str(batch/'batch_wakeups.py'), 'probe-receipt',
                        op, marker, str(due)], f'{marker} {op}', f'b{number}-session-receipt-{op}', 15, 40)
        save(attempt/'session-receipt-wait.json', {'id': wid, 'op': op, 'due': due})
        wait_for(attempt, lambda: signed_ack(attempt, op))


def process(op, attempt):
    if not signed_ack(attempt, op):
        # 从首次收件起给主会话 90 秒，路由客户端等待 ACK 的时间也计入。
        due = time.time() + 90
        deadline = time.monotonic() + 120
        while True:
            reply = subprocess.run(['node', str(batch/'receive-via-router.cjs'), op],
                                   capture_output=True, text=True, timeout=150)
            if reply.returncode:
                if 'MCP 收件失败' not in reply.stderr:
                    raise RuntimeError(reply.stderr.strip()[-300:])
                request_session_receipt(op, attempt, due)
                break
            status = json.loads(reply.stdout)['status']
            if status in ('failed', 'completed', 'cancelled'):
                break
            if status != 'running' or time.monotonic() >= deadline:
                raise RuntimeError('等待宿主收件超时')
            time.sleep(2)

    result = signed_ack(attempt, op)
    if not result:
        raise ValueError('作业或结果版本与收件回执不一致')
    retire_receipt(attempt, op)
    receipt = read(attempt/'archive-receipt.json')
    code = int((attempt/'exit-code').read_text())
    if result['exitCode'] != code or receipt['exitCode'] != code:
        raise ValueError('门禁退出码与回执不一致')
    if code or result['status'] != 'completed':
        record('repairing-gate', op=op, exit=code, archive=receipt['url'])
        subprocess.run([sys.executable, str(batch/'repair-gate.py'), op], check=True)
        return False
    gates = read(attempt/'summary.json')['gates']
    assert len(gates) == 19 and all(gate['exit'] == 0 for gate in gates.values())
    record('publishing', op=op, tree=receipt['sourceTree'])
    subprocess.run([sys.executable, str(batch/'advance-verified.py')], check=True)
    return True


def main(op):
    while True:
        current = read(batch/'gate-operation.json')
        assert current['operationId'] == op
        attempt = Path(current['attempt'])
        record('waiting-for-gate', op=op, tree=current['sourceTree'])
        wait_for(attempt, lambda: (attempt/'exit-code').is_file())
        assert read(batch/'gate-operation.json')['operationId'] == op
        record('receiving', op=op)
        if not process(op, attempt):
            retry = read(batch/'gate-operation.json')
            assert retry['operationId'] != op and read(attempt/'repair-state.json')['nextTree'] == retry['sourceTree']
            op = retry['operationId']
            continue

        release = read(batch/'published-release.json')
        if release:
            following = next_directory(batch)
            launch = read(following/'direct-launch.json')
            assert release['head'] == release['remote'] == launch['head'] and len(launch['targets']) == 10
            state = record('published', op=op, head=release['head'], reachable=release['reachable'],
                           **{f'batch{batch_number(following)}': launch['target']})
            retire_release(state)
            return
        following = read(batch/'gate-operation.json')
        integrated = read(attempt/'integration.json')
        assert following['operationId'] != op and integrated['afterTree'] == following['sourceTree'] != current['sourceTree']
        op = following['operationId']


if __name__ == '__main__':
    with (batch/'release-coordinator.lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            sys.exit(0)
        try:
            main(sys.argv[1])
        except Exception as exc:
            record('needs-review', op=read(state_path).get('op', sys.argv[1]), detail=str(exc)[-500:])
            raise
