"""Exercise guidance, permission answers and local cancellation through a real Core PTY."""

import argparse
import json
import os
import shutil
import subprocess
import unittest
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
from test_herdr_task import call, isolated_core, require, rpc, sse, text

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


class Foreground(Terminal):
    def respond(self, body):
        if CHILD in user_text(body):
            self.child_entered.set()
            assert self.child is not None
            return self.child(body)
        require(PARENT in user_text(body), 'unexpected parent prompt')
        if CALL_ID in outputs(body):
            require(outputs(body)[CALL_ID].split('\n\n')[-1] == FINAL, outputs(body)[CALL_ID])
            return text(DONE)
        return call('task', CALL_ID, {'name': NAME, 'description': 'PTY input test',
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
                require(GUIDANCE in user_text(body), 'PTY guidance missing from next child request')
                require(allowed.read_text() == 'allowed', results['allow'])
                if 'deny' not in results:
                    return call('write', 'deny', {'path': str(denied), 'content': 'denied'})
                require('denied' in results['deny'].lower() and not denied.exists(), results['deny'])
                return text(FINAL)

            s.child = child
            command = [BINARY, '-p', '--input-format', 'stream-json', '--output-format', 'stream-json',
                       '-m', 'acmelua/acme-1']
            with subprocess.Popen(command, cwd=s.cwd, env=s.env, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as proc:
                try:
                    assert proc.stdin is not None
                    proc.stdin.write(json.dumps({'type': 'user', 'message': {'content': PARENT}}) + '\n')
                    proc.stdin.flush()
                    term = s.worker()['address']
                    self.assertTrue(s.doc('-q')['value']['delegation']['can_ask'])
                    s.visible(term, 'Enter sends guidance')
                    s.core('send', '--force', term, GUIDANCE)
                    s.visible(term, 'You: ' + GUIDANCE)
                    s.release.set()
                    for path, answer in [(allowed, 'yes'), (denied, 'no')]:
                        s.visible(term, 'Allow write')
                        s.visible(term, path.name)
                        s.keys(term, *answer, 'enter')
                    s.wait('successful worker result', lambda: s.doc('-r')['value'])
                    stdout, stderr = proc.communicate(timeout=WAIT)
                    s.check()
                    self.assertEqual(proc.returncode, 0, stderr[-1000:])
                    self.assertIn(DONE, [event.get('result') for event in map(json.loads, stdout.splitlines())])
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
            with s.process() as run:
                term = s.worker()['address']
                s.visible(term, PARTIAL)
                pidfile = s.cwd / 'tool.pid'
                s.wait('running child tool', lambda: pidfile.exists() and pidfile.stat().st_size)
                pid = int(pidfile.read_text())
                s.keys(term, 'esc')
                s.finish(*run)
                with self.assertRaises(ProcessLookupError):
                    os.kill(pid, 0)
            doc = s.doc('-r')['value']
            self.assertEqual(doc['end'], 'cancelled')
            self.assertIn(PARTIAL, doc['llm_output'])
            s.verify_settlement(s.session(), 'cancelled', PARTIAL)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('maki', type=Path)
    args, cases = parser.parse_known_args()
    BINARY = args.maki.resolve(strict=True)
    if not HC:
        parser.error('Unix herdr-core CLI (hc) required')
    unittest.main(argv=[__file__, *cases], verbosity=2)
