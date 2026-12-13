#!/usr/bin/env python3
"""macOS gateway A/B probe. Pass two gateway binaries in measurement order.

Each run uses a new isolated store. Warm up for 23s, measure 60s with no
clients, then exercise a fixed schedule of 720 verified requests over 60s.
Main process metrics match the original idle baseline. For idle/load also
report sums including persistent same-binary workers (shared RSS can overlap).
A final 16-client burst runs separately, after the cooldown measurement.
"""
import argparse
import ctypes
import gzip
import hashlib
import http.client
import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import secrets
import socket
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import threading
import time


def sample(pid):
    # rusage_info_v0 and proc_taskinfo from the Darwin SDK.
    usage = (ctypes.c_uint64 * 12)()
    task = (ctypes.c_int32 * 24)()
    if lib.proc_pid_rusage(pid, 0, ctypes.byref(usage)) != 0:
        raise RuntimeError("gateway unavailable")
    if lib.proc_pidinfo(pid, 4, 0, task, ctypes.sizeof(task)) != ctypes.sizeof(task):
        raise RuntimeError("cannot read gateway task info")
    return dict(time=time.monotonic(), cpu=(usage[2] + usage[3]) / 1e9,
                rss=usage[8] / 2**20, footprint=usage[9] / 2**20,
                wakes=usage[5], switches=task[20], threads=task[21])


def gateway_workers(pid):
    table = subprocess.check_output(['/bin/ps', '-axo', 'pid=,ppid=,comm='], text=True)
    rows = [line.split(None, 2) for line in table.splitlines()]
    binary = next(row[2] for row in rows if len(row) == 3 and row[0] == str(pid))
    family = {str(pid)}
    while True:
        children = {row[0] for row in rows if len(row) == 3 and row[1] in family
                    and row[2] == binary}
        if children <= family:
            return sorted(int(child) for child in children if child != str(pid))
        family |= children


def measure(pid, phase, work, interval=0.05):
    workers = gateway_workers(pid) if phase in ('idle', 'load') else []

    def read():
        main = sample(pid)
        if workers:
            stats = [main] + [sample(child) for child in workers]
            for key in ('rss', 'footprint', 'cpu'):
                main['family_' + key] = sum(row[key] for row in stats)
        return main

    samples = [read()]
    done = threading.Event()
    errors = []

    def monitor():
        while not done.wait(interval):
            try:
                samples.append(read())
            except Exception as error:
                errors.append(error)
                break

    thread = threading.Thread(target=monitor)
    thread.start()
    try:
        latencies = work()
    finally:
        done.set()
        thread.join()
    if errors:
        raise errors[0]
    samples.append(read())
    start, end = samples[0], samples[-1]
    elapsed = end['time'] - start['time']
    cpu = end['cpu'] - start['cpu']
    result = dict(phase=phase, seconds=elapsed, cpu_s=cpu, cpu_pct=100 * cpu / elapsed,
                  interrupt_wakes_s=(end['wakes'] - start['wakes']) / elapsed,
                  context_switches_s=(end['switches'] - start['switches']) / elapsed)
    for key in ('rss', 'footprint', 'threads'):
        values = [s[key] for s in samples]
        result[key] = statistics.median(values)
        result[key + '_peak'] = max(values)
        result[key + '_increase'] = max(values) - values[0]
    if workers:
        if gateway_workers(pid) != workers:
            raise RuntimeError('gateway worker set changed during measurement')
        result['workers'] = len(workers)
        result['family_cpu_pct'] = 100 * (end['family_cpu'] - start['family_cpu']) / elapsed
        for key in ('family_rss', 'family_footprint'):
            result[key] = statistics.median(s[key] for s in samples)
    if latencies:
        result['requests'] = len(latencies)
        result['p95_ms'] = sorted(latencies)[int(len(latencies) * .95) - 1]
    print(json.dumps({k: round(v, 5) if isinstance(v, float) else v for k, v in result.items()}), flush=True)


def fixtures(data, repo):
    (data / 'directories.json').write_text(json.dumps([dict(id='d', path=str(repo), name='Test')]))
    rows = [dict(id=f's{i}', dirId='d', kind='chat', cli='codex', label=f'Chat {i}',
                 taskState=dict(phase='idle', note='a' * 6144),
                 **{f'meta{j}': j for j in range(28)}) for i in range(209)]
    (data / 'sessions.json').write_text(json.dumps(rows))


def operations(data):
    db = sqlite3.connect(data / 'orchestration.sqlite')
    try:
        with db:
            for i in range(1188):
                row = dict(id=f'op{i}', ownerSessionId='s0',
                           kind='dispatch' if i < 927 else 'detached', status='completed',
                           spec={'description': 'a' * 1050}, updatedAt=1782000000000)
                db.execute("INSERT INTO orchestration_operations"
                           "(id,data_json,kind,owner_session_id,status,updated_at) VALUES(?,?,?,?,?,?)",
                           (row['id'], json.dumps(row), row['kind'], 's0', 'completed', row['updatedAt']))
    finally:
        db.close()


def history(root, req, env):
    repo = root / 'history'
    repo.mkdir()
    for args in [['init', '-q'], ['-c', 'user.name=Fixture', '-c', 'user.email=test@example.org',
                                  'commit', '-qm', 'init', '--allow-empty']]:
        subprocess.run(['git', *args], cwd=repo, env=env, check=True)
    directory = req('/api/directories', dict(name='History', path=str(repo)))['id']
    sid = req(f'/api/directories/{directory}/sessions', dict(kind='chat', cli='claude', label='Shell'))['id']
    opened = req('/api/task-shells', dict(sessionId=sid))
    url = '/api/task-shells/' + opened.get('shell', opened)['id'] + '/task-index?includeEmpty=1'
    target = next(t['sessionId'] for t in req(url)['tasks'] if t['isTarget'])
    folder = root / 'data' / 'chat_history'
    blob = json.dumps([{'name': 'Read', 'result': 'x' * 65536}]).encode()
    key = hashlib.sha256(blob).hexdigest()
    dest = folder / 'blobs' / key[:2]
    dest.mkdir(parents=True, exist_ok=True)
    (dest / (key + '.json.gz')).write_bytes(gzip.compress(blob))
    with (folder / (target + '.json')).open('w') as out:
        for i in range(1000):
            print(json.dumps(dict(id=f'm{i}', ts=1700000000000 + i, role='assistant',
                                  content='Testing', tools={'$blob': key, 'bytes': len(blob)})), file=out)

    def check():
        task = next(t for t in req(url)['tasks'] if t['isTarget'])
        if (task['messageCount'], task['lastMessageAt']) != (1000, 1700000000999):
            raise RuntimeError('incorrect history summary')
    return check


def exercise(pid, root, req, env, seconds):
    check = history(root, req, env)
    time.sleep(5.5)
    measure(pid, 'task-index', check, .0005)

    def request(i):
        if i % 3 == 0:
            check()
        else:
            directory = next(d for d in req('/api/directories') if d['id'] == 'd')
            if directory['counts']['codex_chat'] != 209:
                raise RuntimeError('incorrect session counts')

    def load():
        start = time.monotonic()

        def issue(i):
            request(i)
            return (time.monotonic() - start - i / 12) * 1000

        futures = []
        with ThreadPoolExecutor(4) as pool:
            for i in range(12 * seconds):
                time.sleep(max(0, start + i / 12 - time.monotonic()))
                futures.append(pool.submit(issue, i))
            time.sleep(max(0, start + seconds - time.monotonic()))
        return [f.result() for f in futures]

    measure(pid, 'load', load)
    measure(pid, 'cooldown', lambda: time.sleep(12))

    def burst():
        def issue(i):
            started = time.monotonic()
            request(i)
            return (time.monotonic() - started) * 1000

        with ThreadPoolExecutor(16) as pool:
            return list(pool.map(issue, range(192)))

    measure(pid, 'burst', burst)


def run(binary, root, seconds):
    data, home, repo = (root / name for name in ('data', 'home', 'repo'))
    for folder in (data, home, repo):
        folder.mkdir()
    fixtures(data, repo)
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    env = dict(HOME=str(home), PATH='/usr/bin:/bin:/usr/sbin:/sbin', TMPDIR=str(root),
               MULTICC_DATA_DIR=str(data), MULTICC_GATEWAY_BIN=str(binary), HOST='127.0.0.1',
               PORT=str(port), ACCESS_TOKEN=secrets.token_hex(24), MULTICC_LAN_DISCOVERY='0',
               MULTICC_HIBERNATION_DISABLED='1', HTTPS_PROXY='http://127.0.0.1:1',
               HTTP_PROXY='http://127.0.0.1:1', NO_PROXY='127.0.0.1,localhost')

    def req(path, body=None):
        conn = http.client.HTTPConnection('127.0.0.1', port, timeout=120)
        try:
            conn.request('GET' if body is None else 'POST', path, None if body is None else json.dumps(body),
                         {'x-access-token': env['ACCESS_TOKEN'], 'Content-Type': 'application/json'})
            response = conn.getresponse()
            payload = response.read()
            if response.status != 200:
                raise RuntimeError(path, response.status, payload[:120])
            return json.loads(payload) if path != '/readyz' else {}
        finally:
            conn.close()

    with (root / 'gateway.log').open('wb') as log:
        p = subprocess.Popen([str(binary), 'serve', '--cwd', str(root), '--no-node', '--stdin-lifeline'],
                             cwd=root, env=env, stdin=subprocess.PIPE, stdout=log, stderr=log)
        print(json.dumps(dict(binary=str(binary), pid=p.pid)), flush=True)
        try:
            for _ in range(600):
                if p.poll() is not None:
                    raise RuntimeError('gateway exited', p.returncode)
                try:
                    req('/readyz')
                    break
                except (OSError, RuntimeError):
                    time.sleep(.05)
            else:
                raise RuntimeError('gateway not ready')
            operations(data)
            time.sleep(23)
            measure(p.pid, 'idle', lambda: time.sleep(seconds))
            exercise(p.pid, root, req, env, seconds)
        finally:
            p.stdin.close()
            try:
                p.wait(10)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()


if __name__ == '__main__':
    if sys.platform != 'darwin':
        raise SystemExit('macOS libproc required')
    lib = ctypes.CDLL('/usr/lib/libproc.dylib')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binaries', nargs='+', type=Path)
    parser.add_argument('--seconds', type=int, default=60)
    args = parser.parse_args()
    if args.seconds < 1:
        parser.error('--seconds must be positive')
    for binary_path in args.binaries:
        with tempfile.TemporaryDirectory(prefix='multicc-residency-') as tmp:
            run(binary_path.resolve(strict=True), Path(tmp), args.seconds)
