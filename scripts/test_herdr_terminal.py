"""Exercise guidance, permission answers and local cancellation through a real Core PTY."""

import argparse
import json
import os
import shutil
import subprocess
import time
import unittest
from contextlib import contextmanager
from pathlib import Path

from test_herdr_background import (
    CALL_ID,
    CHILD,
    DONE,
    FINAL,
    NAME,
    PARENT,
    PARTIAL,
    WAIT,
    Background,
    outputs,
    user_text,
)
from test_herdr_task import ERROR, call, core_stream, isolated_core, request, require, rpc, sse, text

DESCRIPTION = '检查 PTY input'
GUIDANCE = 'Inspect the second sample'
BINARY = Path(__file__).resolve().parents[1] / 'target/debug/maki'
HC = shutil.which('hc')


class Terminal(Background):
    def screen(self, terminal):
        return rpc(self.env, 'terminal.read', {'terminal': terminal})['text']

    def keys(self, terminal, *keys):
        rpc(self.env, 'terminal.keys', {'terminal': terminal, 'keys': keys})

    def visible(self, terminal, marker):
        try:
            self.wait(f'{marker!r} on worker screen', lambda: marker in self.screen(terminal))
        except AssertionError as error:
            raise AssertionError(f'{error}\n{self.screen(terminal)}') from error

    def verify_exit(self, terminal, end, output):
        self.wait('worker exit', lambda: next(t for t in self.terminals() if t['address'] == terminal)['state'] != 'live')
        result = self.doc('-r')
        require(result['version'] == 1, result)
        value = result['value']
        require(value['call_id'] == CALL_ID and value['end'] == end and output in value['llm_output'], value)


@contextmanager
def report_stream(scenario):
    with core_stream(scenario.env, WAIT) as stream:
        snapshot = request(stream, 2, 'events.subscribe', {})
        require(not snapshot['terminals'], snapshot)
        yield stream


def verify_reports(stream, terminal, title, last_state, permission_requests=0):
    reports = []
    deadline = time.monotonic() + WAIT
    while time.monotonic() < deadline:
        message = json.loads(stream.readline())
        if message['method'] == 'heartbeat':
            continue
        require(message['method'] == 'event', message)
        event = message['params']
        require(event['type'] != 'missed', event)
        if event.get('terminal') != terminal:
            continue
        if event['type'] == 'status' and event['data']['reported']:
            reports.append(event['data']['status'])
        if event['type'] == 'finished':
            break
    else:
        raise AssertionError('worker never finished on the subscribed Core stream')

    require(reports and reports[-1] is None, ('missing final clear', reports))
    states = []
    for status in reports[:-1]:
        require(status and status.get('title') == title, reports)
        states.append((status['state'], status.get('kind')))
    working = ('working', None)
    permission = ('blocked', 'permission')
    require(states and states[0] == working and states[-1] == (last_state, None), states)
    remaining = iter(states)
    for expected in [permission, working] * permission_requests:
        require(expected in remaining, ('missing status transition', expected, states))


class Foreground(Terminal):
    def respond(self, body):
        if CHILD in user_text(body):
            self.children.append(list(outputs(body)))
            self.child_entered.set()
            assert self.child is not None
            return self.child(body)
        require(PARENT in user_text(body), 'unexpected parent prompt')
        results = [item['output'] for item in body['input'] if item.get('type') == 'function_call_output'
                   and item['call_id'] == CALL_ID]
        self.parents.append(results)
        if results:
            require(len(results) == 1 and results[0].split('\n\n')[-1] == FINAL, results)
            return text(DONE)
        return call('task', CALL_ID, {'name': NAME, 'description': DESCRIPTION,
                                     'prompt': CHILD, 'subagent_type': 'general'})


class TerminalTests(unittest.TestCase):
    def test_guidance_and_permissions(self):
        with isolated_core(BINARY, HC, 'herdr-core', Foreground) as s:
            allowed = s.cwd.parent / 'allowed.txt'
            denied = s.cwd.parent / 'denied.txt'

            def child(body):
                results = outputs(body)
                if 'allow' not in results:
                    require(s.release.wait(WAIT), 'worker did not receive guidance')
                    return call('write', 'allow', {'path': str(allowed), 'content': 'allowed'})
                require(user_text(body).count(GUIDANCE) == 1, 'expected one PTY message in the child request')
                require(allowed.read_text() == 'allowed', results['allow'])
                if 'deny' not in results:
                    return call('write', 'deny', {'path': str(denied), 'content': 'denied'})
                require('denied' in results['deny'].lower() and not denied.exists(), results['deny'])
                return text(FINAL)

            s.child = child
            command = [BINARY, '-p', '--input-format', 'stream-json', '--output-format', 'stream-json',
                       '-m', 'acmelua/acme-1']
            with report_stream(s) as stream, subprocess.Popen(
                command, cwd=s.cwd, env=s.env, stdin=subprocess.PIPE,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            ) as proc:
                try:
                    assert proc.stdin is not None
                    proc.stdin.write(json.dumps({'type': 'user', 'message': {'content': PARENT}}) + '\n')
                    proc.stdin.flush()
                    term = s.worker()['address']
                    self.assertTrue(s.doc('-q')['value']['delegation']['can_ask'])
                    s.wait('worker ready', lambda: (s.doc('-o')['value'] or {}).get('ready'))
                    s.core('send', '--force', term, GUIDANCE)
                    s.visible(term, GUIDANCE)
                    s.release.set()
                    for path, keys in [(allowed, ('y',)), (denied, ('n', 'enter'))]:
                        s.wait('permission request', lambda: any(
                            t['address'] == term and (t.get('status') or {}).get('kind') == 'permission'
                            for t in s.terminals()))
                        s.visible(term, path.name)
                        s.keys(term, *keys)
                    s.verify_exit(term, 'finished', FINAL)
                    verify_reports(stream, term, f'{NAME}: {DESCRIPTION}', 'done', permission_requests=2)
                    stdout, stderr = proc.communicate(timeout=WAIT)
                    s.check()
                    self.assertEqual(proc.returncode, 0, stderr[-1000:])
                    self.assertEqual([event['result'] for event in map(json.loads, stdout.splitlines())
                                      if event['type'] == 'result'], [DONE])
                    self.assertEqual(s.children, [[], ['allow'], ['allow', 'deny']])
                    self.assertEqual([len(results) for results in s.parents], [0, 1])
                    sessions = subprocess.check_output([BINARY, 'session', 'list', '--global', '--json'],
                                                       cwd=s.cwd, env=s.env, timeout=WAIT)
                    self.assertEqual([item['id'] for item in json.loads(sessions)], [s.session()])
                finally:
                    s.release.set()
                    if proc.poll() is None:
                        proc.kill()

    def test_escape_preserves_partial_result(self):
        with isolated_core(BINARY, HC, 'herdr-core', Terminal) as s:
            os.mkfifo(s.cwd / 'gate')

            def child(body):
                require(not outputs(body), 'cancelled worker made another model request')
                return sse([('output_text.delta', {'delta': PARTIAL}),
                            ('output_item.added', {'item': {'type': 'function_call', 'name': 'bash',
                                                            'call_id': 'hold'}}),
                            ('function_call_arguments.delta', {'delta': json.dumps({
                                'command': 'echo $$ > tool.pid; read value < gate'})})])

            s.child = child
            s.parent = lambda body: text(DONE)
            with report_stream(s) as stream, s.process() as run:
                term = s.worker()['address']
                s.visible(term, PARTIAL)
                pidfile = s.cwd / 'tool.pid'
                s.wait('running child tool', lambda: pidfile.exists() and pidfile.stat().st_size)
                pid = int(pidfile.read_text())
                s.keys(term, 'esc')
                s.visible(term, 'Press esc again to stop...')
                os.kill(pid, 0)
                s.keys(term, 'esc')
                s.finish(*run)
                with self.assertRaises(ProcessLookupError):
                    os.kill(pid, 0)
                s.verify_exit(term, 'cancelled', PARTIAL)
                task = s.doc('-q')['value']['input']
                verify_reports(stream, term, f"{task['name']}: {task['description']}", 'idle')
            s.verify_settlement(s.session(), 'cancelled', PARTIAL)

    def test_provider_failure_reports_error_before_exit(self):
        with isolated_core(BINARY, HC, 'herdr-core', Terminal) as s:
            s.child = lambda body: None
            s.parent = lambda body: text(DONE)
            with report_stream(s) as stream, s.process() as run:
                term = s.worker()['address']
                s.finish(*run)
                s.verify_exit(term, 'failed', ERROR)
                task = s.doc('-q')['value']['input']
                verify_reports(stream, term, f"{task['name']}: {task['description']}", 'error')
            s.verify_settlement(s.session(), 'failed', ERROR)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('maki', type=Path)
    args, cases = parser.parse_known_args()
    BINARY = args.maki.resolve(strict=True)
    if not HC:
        parser.error('Unix herdr-core CLI (hc) required')
    unittest.main(argv=[__file__, *cases], verbosity=2)
