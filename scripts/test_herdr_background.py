"""Real Core background integration tests. Run python3 scripts/test_herdr_background.py target/debug/maki."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import threading
import time
import unittest
from collections.abc import Callable
from contextlib import contextmanager
from pathlib import Path

from test_herdr_task import Scenario, call, isolated_core, require, rpc, sse, text

PARENT = 'fixture parent starts the mailbox case'
CHILD = 'fixture child operates in its own terminal'
IDLE = 'fixture parent parked after receipt'
RESUME = 'fixture parent resumed session'
DONE = 'fixture parent observed expected outcome'
FINAL = 'fixture child final result #8fd'
NORMAL = 'fixture steering after the current step'
INTERRUPT = 'fixture interrupt the active step'
REPORT = 'fixture child finding for idle parent'
PARTIAL = 'fixture partial answer before tool #201'
TOOL_OUTPUT = 'fixture bash output #790'
CALL_ID = 'call_fixture_task'
NAME = 'Lynx'
WAIT = 18
BINARY = Path(__file__).resolve().parents[1] / 'target/debug/maki'
HC = shutil.which('hc')


def until(description, probe, timeout=WAIT):
    deadline = time.monotonic() + timeout
    while True:
        value = probe()
        if value:
            return value
        if time.monotonic() >= deadline:
            raise AssertionError('timed out waiting for ' + description)
        time.sleep(0.05)


def user_text(body):
    return '\n'.join(part['text'] for msg in body['input'] if msg.get('role') == 'user'
                     for part in msg['content'] if part['type'] == 'input_text')


def outputs(body):
    return {item['call_id']: item['output'] for item in body['input'] if item['type'] == 'function_call_output'}


class Background(Scenario):
    def __init__(self, *args):
        super().__init__(*args)
        self.parent: Callable[[dict], bytes | None] | None = None
        self.child: Callable[[dict], bytes | None] | None = None
        self.parents = []
        self.release = threading.Event()
        self.child_entered = threading.Event()
        self.parents_idle = threading.Event()

    def respond(self, body):
        prompts = user_text(body)
        if CHILD in prompts:
            self.child_entered.set()
            assert self.child is not None
            return self.child(body)
        require(PARENT in prompts or RESUME in prompts, ('unrecognized model request', prompts[:260], prompts[-350:]))
        self.parents.append(prompts)
        if RESUME not in prompts and CALL_ID not in outputs(body):
            require(len(self.parents) == 1, 'parent attempted a second launch')
            return call('task', CALL_ID, {'name': NAME, 'description': 'test background task',
                                         'prompt': CHILD, 'subagent_type': 'general'})
        if RESUME not in prompts:
            require('background' in outputs(body)[CALL_ID].lower(), outputs(body)[CALL_ID])
        assert self.parent is not None
        return self.parent(body)

    def check(self):
        require(not self.errors, self.errors)

    def wait(self, note, probe, timeout=WAIT):
        def checked():
            self.check()
            return probe()
        return until(note, checked, timeout)

    def held_result(self, body):
        require(self.release.wait(WAIT * 2), 'child was never released')
        return text(FINAL)

    def idle_then_final(self, body):
        return text(DONE if FINAL in user_text(body) else IDLE)

    def worker(self):
        self.wait('child provider request', self.child_entered.is_set)
        workers = [w for w in self.terminals() if w['argv'][:2] == [str(self.binary), '--herdr-task']
                   and rpc(self.env, 'doc.get', {'name': w['argv'][2] + '-q'})['value']['call_id'] == CALL_ID]
        require(len(workers) == 1, ('expected one original child terminal', workers))
        return workers[0]

    def doc(self, suffix):
        return rpc(self.env, 'doc.get', {'name': self.worker()['argv'][2] + suffix})

    def session(self):
        return self.doc('-q')['value']['session_id']

    def messages(self, session):
        proc = subprocess.run([self.binary, 'session', 'export', session], env=self.env, cwd=self.cwd,
                              capture_output=True, text=True, check=True, timeout=10)
        return json.loads(proc.stdout)['messages']

    @contextmanager
    def process(self, session=None):
        command = [self.binary, '-p', '--yolo', '-m', 'acmelua/acme-1', '--max-turns', '14',
                   '--background-timeout', str(WAIT * 2), '--output-format', 'stream-json']
        command += ['--resume', session, RESUME] if session else [PARENT]
        with subprocess.Popen(command, cwd=self.cwd, env=self.env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as proc:
            events = []

            def collect():
                try:
                    assert proc.stdout is not None
                    for line in proc.stdout:
                        event = json.loads(line)
                        events.append(event)
                        if event['type'] == 'assistant' and any(b.get('text') == IDLE
                                                                for b in event['message']['content']):
                            self.parents_idle.set()
                except Exception as error:  # noqa: BLE001 - propagate reader failures to the test thread.
                    self.errors.append(repr(error))

            reader = threading.Thread(target=collect)
            reader.start()
            try:
                yield proc, events
            finally:
                if proc.poll() is None:
                    proc.kill()
                proc.wait(timeout=5)
                reader.join(timeout=5)
                require(not reader.is_alive(), 'parent output stream stayed open')

    def finish(self, proc, events, timeout=WAIT):
        self.wait('parent exit after consuming its inbox', lambda: proc.poll() is not None, timeout)
        require(proc.returncode == 0, proc.stderr.read()[-1200:])
        self.wait('final parent result', lambda: events and events[-1]['type'] == 'result')
        require(events[-1]['result'] == DONE and not events[-1]['is_error'],
                (events[-1]['result'][:250], 'last parent input', self.parents[-1][-600:]))
        self.check()

    def verify_settlement(self, session, end, marker):
        messages = self.messages(session)
        receipts = [r for msg in messages for r in msg.get('receipts', []) if r == CALL_ID]
        require(receipts == [CALL_ID], ('background receipt', receipts))
        settles = [msg for msg in messages if msg.get('settles', {}).get('task') == CALL_ID]
        require(len(settles) == 1, ('settlement count', len(settles)))
        require(settles[0]['settles']['end'] == end, settles[0]['settles'])
        require(any(marker in block.get('text', '') for block in settles[0]['content']), 'settlement missing payload')


class MailboxTests(unittest.TestCase):
    def setUp(self):
        self.s = self.enterContext(isolated_core(BINARY, HC, 'herdr-core', Background))
        self.addCleanup(self.s.release.set)

    def test_report_wakes_idle_parent(self):
        s = self.s
        def child(body):
            if 'report' in outputs(body):
                require('queued' in outputs(body)['report'].lower(), outputs(body)['report'])
                return s.held_result(body)
            s.wait('completed idle parent turn', s.parents_idle.is_set)
            return call('task_message', 'report', {'message': REPORT})

        def parent(body):
            prompts = user_text(body)
            if FINAL in prompts:
                return text(DONE)
            if REPORT in prompts:
                require('[Report from Lynx]' in prompts, prompts[-650:])
                s.release.set()
                return text('fixture parent read the mid-task report')
            return text(IDLE)

        s.child, s.parent = child, parent
        with s.process() as run:
            s.finish(*run)
        self.assertTrue(s.release.is_set(), 'no report-only wake before result')
        s.verify_settlement(s.session(), 'finished', FINAL)

    def run_steer(self, mode):
        s = self.s
        # The shell publishes its PID only after printing, then blocks on a FIFO until released or cancelled.
        fifo = s.cwd / 'gate'
        os.mkfifo(fifo)
        pidfile = s.cwd / 'tool.pid'
        command = f"echo '{TOOL_OUTPUT}'; echo $$ > tool.pid; read value < gate; echo fixture-tool-finished"
        steer = NORMAL if mode == 'normal' else INTERRUPT
        def child(body):
            results = outputs(body)
            if 'tool' not in results and steer not in user_text(body):
                events = [('output_text.delta', {'delta': PARTIAL}),
                          ('output_item.added', {'item': {'type': 'function_call', 'name': 'bash', 'call_id': 'tool'}}),
                          ('function_call_arguments.delta', {'delta': json.dumps({'command': command})})]
                return sse(events)
            require(mode != 'stop', 'stopped child requested another model turn')
            require(steer in user_text(body), 'steering missing from next child model request')
            output = results.get('tool', '')
            require(('fixture-tool-finished' in output) == (mode == 'normal'), output[:400])
            if mode == 'normal':
                require(TOOL_OUTPUT in output, output[:400])
            return text(FINAL)

        def parent(body):
            results = outputs(body)
            if 'steer' not in results:
                s.wait('live bash PID after writing partial output', lambda: pidfile.exists() and pidfile.stat().st_size)
                os.kill(int(pidfile.read_text()), 0)
                if mode == 'stop':
                    return call('task_stop', 'steer', {'id': NAME})
                return call('task_message', 'steer', {'id': NAME, 'message': steer, 'interrupt': mode == 'interrupt'})
            if mode == 'stop':
                require(PARTIAL in results['steer'], 'task_stop reply lost partial text: ' + results['steer'][:350])
                return text(DONE)
            if mode == 'normal' and not s.release.is_set():
                require('queued' in results['steer'].lower(), results['steer'])
                outbox = s.worker()['argv'][2] + '-o'
                s.wait('child acknowledgement before releasing bash', lambda: (
                    rpc(s.env, 'doc.get', {'name': outbox})['value'] or {}).get('ack', 0) > 0)
                os.kill(int(pidfile.read_text()), 0)
                with os.fdopen(os.open(fifo, os.O_WRONLY | os.O_NONBLOCK), 'w') as gate:
                    gate.write('complete\n')
                s.release.set()
            if mode == 'interrupt':
                require('interrupt' in results['steer'].lower(), results['steer'])
            return s.idle_then_final(body)

        s.child, s.parent = child, parent
        with s.process() as run:
            s.finish(*run)
        def terminated():
            try:
                os.kill(int(pidfile.read_text()), 0)
            except ProcessLookupError:
                return True
        s.wait('original bash process to exit', terminated)
        if mode == 'stop':
            result = s.doc('-r')['value']
            require(result['end'] == 'cancelled' and PARTIAL in result['llm_output'], result)
            require(all(PARTIAL not in prompt for prompt in s.parents), 'stopped task also woke parent via its inbox')
        else:
            s.verify_settlement(s.session(), 'finished', FINAL)

    def test_normal_steering(self):
        self.run_steer('normal')

    def test_interrupt_running_tool(self):
        self.run_steer('interrupt')

    def test_model_stop_partial_result(self):
        self.run_steer('stop')

    def test_child_exits_without_result(self):
        s = self.s
        s.child = s.held_result
        def parent(body):
            prompts = user_text(body).lower()
            return text(DONE if 'without' in prompts and 'result' in prompts else IDLE)
        s.parent = parent
        with s.process() as run:
            worker = s.worker()
            s.wait('idle parent', s.parents_idle.is_set)
            rpc(s.env, 'terminal.kill', {'terminal': worker['address']})
            s.finish(*run, timeout=40)
        self.assertIsNone(s.doc('-r')['value'])
        s.verify_settlement(s.session(), 'failed', 'result')

    def test_oversize_result(self):
        s = self.s
        # Give the mock model room for the complete dependency without triggering a compaction turn.
        init = Path(s.env['XDG_CONFIG_HOME']) / 'maki/init.lua'
        source = init.read_text()
        self.assertIn('context_window = 200000,', source)
        init.write_text(source.replace('context_window = 200000,', 'context_window = 4000000,'))
        payload = 'fixture-large-start\n' + ('边界🙂\t' * 210000) + '\nfixture-large-end'
        followup = 'fixture child checks dependency byte for byte'

        def child(body):
            prompt = user_text(body)
            if followup in prompt:
                require(payload in prompt, 'dependent child did not receive original untruncated result')
                return text(FINAL)
            return sse([('output_text.delta', {'delta': payload[i:i + 4096]}) for i in range(0, len(payload), 4096)])

        def parent(body):
            prompt = user_text(body)
            if FINAL in prompt:
                return text(DONE)
            if 'fixture-large-start' in prompt and 'after' not in outputs(body):
                return call('task', 'after', {'name': 'Atlas', 'description': 'check large dependency',
                                              'prompt': CHILD + ' ' + followup, 'after': [NAME]})
            return text(IDLE)

        s.child, s.parent = child, parent
        with s.process() as run:
            s.finish(*run, timeout=45)
        s.verify_settlement(s.session(), 'finished', 'fixture-large-start')
        result = s.doc('-r')['value']
        self.assertEqual(result['end'], 'finished')
        self.assertEqual(result['call_id'], CALL_ID)
        chunks = result['chunks']
        digest = hashlib.sha256(payload.encode()).hexdigest()
        self.assertEqual(chunks['sha256'], digest)
        self.assertEqual(chunks['bytes'], len(payload.encode()))
        self.assertGreater(chunks['count'], 1)
        base = s.worker()['argv'][2].encode()
        data = []
        for i in range(chunks['count']):
            key = hashlib.sha256(len(base).to_bytes(8, 'big') + base + f'{digest}/{i}'.encode()).hexdigest()[:26]
            data.append(rpc(s.env, 'doc.get', {'name': key})['value'])
        self.assertTrue(''.join(data) == payload, 'reassembled result differs from original Unicode text')
        requests = [rpc(s.env, 'doc.get', {'name': term['argv'][2] + '-q'})['value'] for term in s.terminals()]
        after, = [q for q in requests if q['call_id'] == 'after']
        self.assertGreater(after['chunks']['bytes'], len(payload.encode()))
        self.assertTrue(after['claimed'])

    def restart(self, finish_offline, crash_after_delivery=False):
        s = self.s
        s.child = s.held_result
        s.parent = s.idle_then_final
        with s.process() as (first, _):
            worker = s.worker()
            session = s.session()
            s.wait('idle parent', s.parents_idle.is_set)
            s.wait('receipt and idle turn on disk', lambda: any(
                b.get('text') == IDLE for m in s.messages(session) for b in m['content']))
            first.kill()
            first.wait(timeout=5)
        self.assertEqual(s.worker()['state'], 'live')
        if finish_offline:
            s.release.set()
            s.wait('child result published while parent down', lambda: s.doc('-r')['version'])
        marker = (Path(s.env['XDG_STATE_HOME']) / 'maki/sessions/data' / session
                  / 'herdr-workers' / worker['argv'][2])
        if crash_after_delivery:
            delivered = threading.Event()
            finish_turn = threading.Event()
            self.addCleanup(finish_turn.set)

            def block_delivery(body):
                if FINAL in user_text(body):
                    delivered.set()
                    require(finish_turn.wait(WAIT * 2), 'second parent was never released')
                return s.idle_then_final(body)

            s.parent = block_delivery
            with s.process(session) as (second, _):
                s.wait('resumed provider received the result', delivered.is_set)
                self.assertTrue(marker.is_file())
                self.assertFalse(any(m.get('settles', {}).get('task') == CALL_ID for m in s.messages(session)))
                second.kill()
                second.wait(timeout=5)
            finish_turn.set()
            s.parent = s.idle_then_final
        with s.process(session) as run:
            if not finish_offline:
                s.wait('resumed parent request', lambda: any(RESUME in p for p in s.parents))
                s.release.set()
            s.finish(*run)
        self.assertEqual(s.worker()['address'], worker['address'])
        s.verify_settlement(session, 'finished', FINAL)
        self.assertFalse(marker.exists())

    def test_duplicate_result_event(self):
        s = self.s
        parent_read_result = threading.Event()
        finish_turn = threading.Event()
        self.addCleanup(finish_turn.set)
        s.child = s.held_result

        def parent(body):
            if FINAL not in user_text(body):
                return text(IDLE)
            if RESUME not in user_text(body):
                require(not parent_read_result.is_set(), 'second parent wake for a single result')
                parent_read_result.set()
                require(finish_turn.wait(WAIT), 'result replay never completed')
            return text(DONE)

        s.parent = parent
        with s.process() as run:
            s.wait('parent idle with receipt', s.parents_idle.is_set)
            s.release.set()
            s.wait('first result wakes parent', parent_read_result.is_set)
            result = s.doc('-r')
            key = s.worker()['argv'][2] + '-r'
            replay = rpc(s.env, 'doc.set', {'name': key, 'version': result['version'], 'value': result['value']})
            self.assertGreater(replay['version'], result['version'])
            finish_turn.set()
            s.finish(*run)
        session = s.session()
        s.verify_settlement(session, 'finished', FINAL)
        with s.process(session) as run:
            s.finish(*run)
        s.verify_settlement(session, 'finished', FINAL)
        self.assertEqual(s.parents[-1].count(FINAL), 1)

    def test_restart_live_child(self):
        self.restart(False)

    def test_restart_with_ready_result(self):
        self.restart(True)

    def test_restart_after_second_crash_during_delivery(self):
        self.restart(True, crash_after_delivery=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('maki', type=Path)
    args, cases = parser.parse_known_args()
    BINARY = args.maki.resolve(strict=True)
    if not HC:
        parser.error('Unix herdr-core CLI (hc) required')
    unittest.main(argv=[__file__, *cases], verbosity=2)
