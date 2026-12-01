"""批次工作已经接手时撤回提醒，只把需要会话处理的异常送进队列。"""
import fcntl
import json
import os
import shlex
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

batch = Path(__file__).resolve().parent


def read(path):
    try:
        return json.loads(path.read_text())
    except FileNotFoundError:
        return {}


def save(path, value):
    with tempfile.NamedTemporaryFile('w', dir=path.parent, delete=False) as f:
        json.dump(value, f, ensure_ascii=False)
        f.write('\n')
    os.replace(f.name, path)


def api():
    return os.environ.get('MULTICC_BASE_URL') or read(batch/'wait-host.json')['url']


def register(command, marker, key, interval, checks):
    base = api().rstrip('/')
    save(batch/'wait-host.json', {'url': base})
    url = base + '/api/sessions/' + os.environ['MULTICC_SESSION_ID'] + '/wait'
    body = dict(mode='poll', pollCmd=shlex.join(command), untilContains=marker,
                dedupeKey=key, intervalSec=interval, maxChecks=checks)
    with urllib.request.urlopen(url+'s', timeout=15) as resp:
        existing = json.load(resp)['waits']
    for wait in existing:
        if (wait.get('status') == 'pending' and wait.get('dedupeKey') == key
                and wait.get('untilContains') == marker and wait.get('pollCmd') == body['pollCmd']):
            return wait['id']
    req = urllib.request.Request(url, data=json.dumps(body).encode(),
                                 headers={'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=15) as resp:
        receipt = json.load(resp)
    if not receipt.get('id'):
        raise ValueError('宿主未返回等待编号')
    return receipt['id']


def withdraw(receipt):
    wid = receipt.get('id')
    if not wid:
        return True
    req = urllib.request.Request(api().rstrip('/') + '/api/wait/' + wid, method='DELETE')
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            return json.load(resp).get('ok') is True
    except urllib.error.HTTPError as exc:
        if exc.code == 404:
            return True
        if exc.code == 409 and json.load(exc).get('code') == 'not_pending':
            return True  # 宿主已经领取或结束了这一条。
        raise


def signed_ack(attempt, op):
    ack = read(attempt/'acknowledgment.json')
    if not ack.get('ok') or ack.get('operation_id') != op:
        return {}
    result = read(attempt/'terminal-result.json')
    archive = read(attempt/'archive-receipt.json')
    if (result.get('operation_id') == archive.get('operationId') == op
            and result.get('result_version') and
            result['result_version'] == ack.get('acknowledge_version') == archive.get('resultVersion')):
        return result
    return {}


def retire_receipt(attempt, op):
    monitor = read(attempt/'session-receipt-wait.json')
    if monitor.get('op') == op and signed_ack(attempt, op):
        try:
            return withdraw(monitor)
        except (OSError, ValueError) as exc:
            print('收件提醒撤回待重试：', exc, file=sys.stderr)
            return False
    return True


def release_handed_off(state):
    release = read(batch/'published-release.json')
    handoff = read(batch/'downstream-handoff.json')
    head = state.get('head')
    return bool(state.get('stage') == 'published' and head
                and head == release.get('head') == release.get('remote') == handoff.get('head')
                and handoff.get('monitor'))


def retire_release(state):
    if not release_handed_off(state):
        return
    gate = read(batch/'gate-operation.json')
    if gate.get('attempt') and not retire_receipt(Path(gate['attempt']), gate['operationId']):
        return
    try:
        withdraw(read(batch/'release-coordinator-wait.json'))
    except (OSError, ValueError) as exc:
        # 已写入发布和交接回执，仍在轮询的观察脚本可以重试撤回。
        print('发布提醒撤回待重试：', exc, file=sys.stderr)


def serial_running(directory):
    with (directory/'serial.lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        return False


def gate_monitored(directory):
    gate = read(directory/'gate-operation.json')
    release = read(directory/'release-coordinator.json')
    monitor = read(directory/'release-coordinator-wait.json')
    same_coordinator = monitor.get('pid') and monitor['pid'] == release.get('pid')
    same_operation = monitor.get('op', gate.get('operationId')) == gate.get('operationId')
    return bool(gate.get('operationId') and gate['operationId'] == release.get('op')
                and monitor.get('id') and (same_operation or same_coordinator))


def check_start(directory, head):
    launch = read(directory/'direct-launch.json')
    if launch.get('head') != head:
        raise RuntimeError('下一批基线与发布提交不同')
    deadline = time.monotonic() + 20
    while True:
        state = read(directory/'serial-state.json')
        if state.get('stage') == 'needs-review':
            raise RuntimeError('下一批启动后需要复核：' + str(state.get('reason', '')))
        if gate_monitored(directory):
            return
        module = state.get('module')
        targets = launch.get('targets', [])
        if (state.get('stage') == 'implementing' and serial_running(directory)
                and isinstance(module, int) and 1 <= module <= len(targets)
                and state.get('target') == targets[module - 1]):
            return
        if time.monotonic() >= deadline:
            raise RuntimeError('下一批执行进程未接手')
        time.sleep(.2)


def receipt_command():
    action, op, *args = sys.argv[1:]
    current = read(batch/'gate-operation.json')
    if current.get('operationId') != op:
        return
    attempt = Path(current['attempt'])
    if action == 'await-ack':
        deadline = time.monotonic() + float(args[0])
        while True:
            result = signed_ack(attempt, op)
            if result or time.monotonic() >= deadline:
                print(json.dumps({'status': result.get('status')}))
                return
            time.sleep(min(1, max(0, deadline - time.monotonic())))
    elif action == 'probe-receipt':
        if signed_ack(attempt, op):
            retire_receipt(attempt, op)
        elif len(args) == 1 or time.time() >= float(args[1]):
            # 已登记的老命令只有 marker，它们已经在收件客户端等过宽限期。
            print(args[0], op, '门禁结果仍待确认')


if __name__ == '__main__':
    receipt_command()
