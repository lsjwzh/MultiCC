"""验证迁移批次的收件、发布与下游交接使用同一个等待编号撤回提醒。"""
import contextlib
import fcntl
import importlib.util
import io
import os
from pathlib import Path
from subprocess import CompletedProcess
import sys
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / 'scripts' / 'migration-batch'
sys.path.insert(0, str(SCRIPTS))

import batch_scripts
import batch_wakeups as waits


def load(name):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


release = load('release-on-terminal')
observer = load('observe-release')
launcher = load('launch-next')


class BatchWakeupTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.batch = Path(self.temp.name) / 'multicc-batch42-test'
        self.attempt = self.batch / 'attempt'
        self.attempt.mkdir(parents=True)
        self.state = self.batch / 'release-coordinator.json'
        self.gate = self.batch / 'gate-operation.json'
        waits.save(self.gate, dict(operationId='gate', sourceTree='tree', attempt=str(self.attempt)))
        for module in (waits, release, observer):
            self.replace(module, 'batch', self.batch)
        self.replace(release, 'state_path', self.state)
        self.withdraw = self.replace(waits, 'withdraw', return_value=True)

    def replace(self, obj, name, *args, **kwargs):
        item = patch.object(obj, name, *args, **kwargs)
        self.addCleanup(item.stop)
        return item.start()

    def ack(self, version=3, op='gate', exit_code=0):
        status = 'failed' if exit_code else 'completed'
        waits.save(self.attempt/'terminal-result.json', dict(operation_id='gate', result_version=3,
                                                             status=status, exitCode=exit_code))
        waits.save(self.attempt/'archive-receipt.json', dict(operationId='gate', resultVersion=3,
                                                             exitCode=exit_code, url='archive'))
        waits.save(self.attempt/'acknowledgment.json', dict(ok=True, operation_id=op, acknowledge_version=version))

    def probe(self, due=100, now=100):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), patch.object(waits.time, 'time', return_value=now), \
                patch.object(sys, 'argv', ['probe', 'probe-receipt', 'gate', 'B42_RECEIPT_ACTION', str(due)]):
            waits.receipt_command()
        return out.getvalue().strip()

    def publish(self, downstream=True):
        state = dict(stage='published', head='release', op='gate', pid=os.getpid())
        waits.save(self.state, state)
        waits.save(self.batch/'published-release.json', dict(head='release', remote='release'))
        waits.save(self.batch/'release-coordinator-wait.json', dict(id='release-wait'))
        if downstream:
            waits.save(self.batch/'downstream-handoff.json', dict(head='release', monitor='serial-wait'))
        return state

    def observe(self):
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            observer.observe()
        return output.getvalue().strip()

    def test_receipt_deadline_and_version(self):
        self.assertEqual(self.probe(now=99), '')
        self.assertIn('B42_RECEIPT_ACTION gate', self.probe(now=100))
        waits.save(self.attempt/'session-receipt-wait.json', {'id': 'receipt-wait', 'op': 'gate'})
        for version, op in [(2, 'gate'), (3, 'other')]:
            self.ack(version, op)
            self.assertIn('B42_RECEIPT_ACTION gate', self.probe())
        self.withdraw.assert_not_called()
        self.ack()
        self.assertEqual(self.probe(), '')
        self.withdraw.assert_called_once_with({'id': 'receipt-wait', 'op': 'gate'})

    def test_ack_before_register(self):
        self.ack()
        register = self.replace(release, 'register')
        release.request_session_receipt('gate', self.attempt, 100)
        register.assert_not_called()

    def test_ack_during_registration_is_withdrawn_before_repair(self):
        def register(*args):
            self.ack(exit_code=1)
            return 'receipt-wait'

        self.replace(release, 'register', side_effect=register)
        self.replace(release, 'wait_for', side_effect=lambda path, ready: self.assertTrue(ready()))

        def receive_or_repair(command, **kwargs):
            if command[0] == 'node':
                return CompletedProcess(command, 1, '', 'MCP 收件失败')
            self.assertEqual(Path(command[1]).name, 'repair-gate.py')
            self.assertEqual(self.withdraw.call_args.args[0]['id'], 'receipt-wait')

        (self.attempt/'exit-code').write_text('1')
        self.replace(release.subprocess, 'run', side_effect=receive_or_repair)
        self.assertFalse(release.process('gate', self.attempt))

    def test_publisher_withdraws_even_when_observer_has_stopped(self):
        self.publish()
        (self.attempt/'exit-code').write_text('0')
        following = self.batch.parent/'multicc-batch43-test'
        following.mkdir()
        waits.save(following/'direct-launch.json', dict(head='release', targets=list(range(10)), target='first'))
        waits.save(self.batch/'published-release.json', dict(head='release', remote='release', reachable=20))
        self.replace(release, 'process', return_value=True)
        self.replace(release, 'wait_for', side_effect=lambda path, ready: self.assertTrue(ready()))
        self.replace(release, 'next_directory', return_value=following)
        release.main('gate')
        self.withdraw.assert_called_once_with({'id': 'release-wait'})
        self.assertEqual(self.observe(), '')

    def test_missing_handoff_and_failure_each_emit_one_action(self):
        self.publish(downstream=False)
        self.assertEqual(self.observe().count('B42_RELEASE_V2_ACTION'), 1)
        waits.save(self.state, dict(stage='needs-review', pid=os.getpid(), op='gate', detail='启动失败'))
        self.assertEqual(self.observe(), 'B42_RELEASE_V2_ACTION needs-review gate 启动失败')
        self.withdraw.assert_not_called()

    def test_preexisting_monitor_and_verified_worker_complete_handoff(self):
        prior = self.batch.parent
        waits.save(self.batch/'direct-launch.json', dict(head='release', target='first', targets=['first']))
        waits.save(self.batch/'serial-state.json', dict(stage='implementing', module=1, target='first'))
        waits.save(self.batch/'serial-wait.json', {'id': 'serial-wait'})
        waits.save(self.batch/'implementation-wait.json', dict(id='old-ready', head='release'))
        withdraw = self.replace(launcher, 'withdraw')
        self.replace(launcher.subprocess, 'run')
        with (self.batch/'serial.lock').open('a') as lock, contextlib.redirect_stdout(io.StringIO()):
            fcntl.flock(lock, fcntl.LOCK_EX)
            launcher.start_worker(prior, self.batch, self.batch, 'release')
        withdraw.assert_called_once_with(dict(id='old-ready', head='release'))
        self.assertEqual(waits.read(prior/'downstream-handoff.json'), dict(head='release', monitor='serial-wait'))

    def test_baseline_without_worker_cannot_complete_handoff(self):
        waits.save(self.batch/'direct-launch.json', dict(head='release', target='first', targets=['first']))
        waits.save(self.batch/'serial-launch.json', {'pid': 1})
        self.replace(waits.time, 'monotonic', side_effect=[0, 21])
        with self.assertRaisesRegex(RuntimeError, '未接手'):
            launcher.start_worker(self.batch.parent, self.batch, self.batch, 'release')
        self.assertFalse((self.batch.parent/'downstream-handoff.json').exists())

    def test_install_is_idempotent_and_carries_the_next_launcher(self):
        batch_scripts.install(self.batch, SCRIPTS)
        following = self.batch.parent/'multicc-batch43-test'
        following.mkdir()
        batch_scripts.install(following, self.batch)
        stamp = (following/'launch-next.py').stat().st_mtime_ns
        batch_scripts.install(following, self.batch)
        self.assertEqual((following/'launch-next.py').stat().st_mtime_ns, stamp)
        for name in batch_scripts.SCRIPTS:
            self.assertEqual((following/name).read_bytes(), (SCRIPTS/name).read_bytes())


if __name__ == '__main__':
    unittest.main()
