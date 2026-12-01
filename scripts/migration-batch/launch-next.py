"""在已发布的提交上启动下一批，确认执行进程和监控都已接手后写入回执。"""
import ast
import fcntl
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import time

from batch_scripts import batch_number, install, next_directory
from batch_wakeups import check_start, gate_monitored, read, save, serial_running, withdraw


def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()


def prepare_launch(prior, batch, workspace, head):
    recorded = read(batch/'direct-launch.json')
    if recorded:
        assert recorded['head'] == head
        return
    assert not git('status', '--porcelain')
    graph = read(batch/f'batch{batch_number(batch)}-caller-map.json')
    targets = (batch/'files').read_text().splitlines()
    assert graph['baseline'] == head and targets == [m['file'] for m in graph['modules']]
    assert len(targets) == len(set(targets)) == 10
    notes = read(prior/'next-module-contracts.json').get('modules', {})
    reviews = []
    for module in graph['modules']:
        path = module['file']
        blob = subprocess.check_output(['git', 'show', head + ':' + path])
        assert hashlib.sha256(blob).hexdigest() == module['sha256'] and Path(path).read_bytes() == blob
        callers = {}
        for group in ('entryAndTestCalls', 'repositoryRelativeLoads', 'sourceReads'):
            for row in module[group]:
                caller = row['file']
                if caller not in callers:
                    callers[caller] = Path(caller).read_text().splitlines()
                assert 1 <= row['line'] <= len(callers[caller])
        review = dict(path=path, source=module['sha256'], lines=module['lines'],
                      callers=sorted(callers), exports=module['exports'])
        note = notes.get(path)
        if note and note['sha256'] == module['sha256'] and Path(note['test']).is_file():
            review.update(contract=note['contract'], contractTest=note['test'])
        reviews.append(review)
    save(batch/'source-review.json', dict(head=head, modules=reviews))
    (batch/'record-direct.py').write_bytes((prior/'record-direct.py').read_bytes())
    subprocess.run([sys.executable, str(batch/'record-direct.py'), '1', 'begin'], check=True)
    save(batch/'direct-launch.json', dict(head=head, stage='implementation', worktree=str(workspace),
                                          target=targets[0], targets=targets, started=time.time()))


def prepare_scripts(prior, batch, workspace):
    # 优先使用本次发布源码中的脚本。旧基线从上一批继承已经安装的同一组文件。
    source = workspace/'scripts'/'migration-batch'
    install(batch, source if (source/'batch_scripts.py').is_file() else prior)
    number = batch_number(prior)

    def next_label(match):
        value = int(match[2])
        return match[1] + str(value + 1) if number - 1 <= value <= number + 1 else match[0]

    inherited = ('serial.py', 'implement.py', 'focused-prompt.txt', 'record-direct.py',
                 'observe-serial.py', 'ensure-serial-wait.py', 'prepare-gate.py', 'gate.py', 'rust.py',
                 'refresh.cjs', 'start-gate.py', 'archive-result.py', 'ensure-terminal-wait.py', 'mcp-receive.js',
                 'impact-tests.cjs', 'http-group.cjs', 'http-suite.py', 'network-isolation.sb', 'isolate-effects.cjs',
                 'guard-backend.cjs', 'probe-power.cjs', 'node-classify-fixture.py', 'launcher-ps.py',
                 'observe-gate-health.py', 'http-plan.json', 'http-oracles.json', 'review-imports.cjs',
                 'receive-via-router.cjs', 'repair-gate.py', 'advance-verified.py', 'verify-worker-graph.cjs',
                 'finish-release.py', 'ensure-release-runner.py', 'prepare-next.py')
    for filename in inherited:
        dest = batch/filename
        if dest.exists():
            continue
        content = re.sub(r'(batch|B|b|第)([0-9]+)', next_label, (prior/filename).read_text())
        if filename == 'review-imports.cjs':
            anchor = "    if (n.type === 'ImportExpression' || n.type === 'ImportDeclaration') importArg = n.source;"
            worker = "    if (n.type === 'NewExpression' && n.callee.name === 'Worker') importArg = n.arguments[0];"
            if worker not in content:
                assert content.count(anchor) == 1
                content = content.replace(anchor, worker + '\n' + anchor)
        if filename == 'focused-prompt.txt':
            content = content.split('第1项已经暂存。')[0]
            content += '\n从正式清单第一项顺序执行。核对写入清单和源码断言；禁止逐项编译或运行测试。\n'
        if filename.endswith('.py'):
            ast.parse(content)
        dest.write_text(content)


def start_worker(prior, batch, workspace, head):
    if not serial_running(batch) and not (batch/'serial-launch.json').exists():
        with (batch/'serial.log').open('a') as log:
            child = subprocess.Popen([sys.executable, '-u', str(batch/'serial.py')], cwd=workspace,
                                     stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
                                     start_new_session=True)
        save(batch/'serial-launch.json', dict(head=head, pid=child.pid, started=time.time()))
    check_start(batch, head)
    subprocess.run([sys.executable, str(batch/'ensure-serial-wait.py')], cwd=workspace, check=True)
    check_start(batch, head)
    monitor = 'release-coordinator-wait.json' if gate_monitored(batch) else 'serial-wait.json'
    wid = read(batch/monitor)['id']
    if not wid:
        raise RuntimeError('下一批缺少监控编号')
    save(prior/'downstream-handoff.json', dict(head=head, monitor=wid))
    old = read(batch/'implementation-wait.json')
    if old.get('head') == head:
        withdraw(old)
    print(head, read(batch/'direct-launch.json')['target'], wid)


def main():
    prior = Path(__file__).resolve().parent
    batch = next_directory(prior)
    number = batch_number(batch)
    with (batch/'launch.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        released = read(prior/'published-release.json')
        head = (batch/'baseline.sha').read_text().strip()
        assert head == released['head'] == released['remote'] == git('rev-parse', 'HEAD')
        task = Path((prior/'implementation-worktree').read_text().strip()).parent.parent
        assert task.name == os.environ['MULTICC_SESSION_ID']
        workspace = task/'.multicc-worktrees'/f'b{number}-implementation'
        branch = f'multicc/{task.name}-b{number}'
        if not workspace.exists():
            assert not git('status', '--porcelain')
            subprocess.run(['git', 'worktree', 'add', '-b', branch, str(workspace), head], check=True)
        os.chdir(workspace)
        assert git('rev-parse', 'HEAD') == head and git('branch', '--show-current') == branch
        (batch/'implementation-worktree').write_text(str(workspace) + '\n')
        prepare_launch(prior, batch, workspace, head)
        prepare_scripts(prior, batch, workspace)
        start_worker(prior, batch, workspace, head)


if __name__ == '__main__':
    main()
