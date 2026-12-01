"""Run python3 scripts/test_herdr_batch.py target/debug/maki."""

import argparse
import unittest
from pathlib import Path

from test_herdr_background import (
    BINARY,
    CALL_ID,
    DONE,
    FINAL,
    HC,
    IDLE,
    PARENT,
    RESUME,
    WAIT,
    Background,
    call,
    isolated_core,
    outputs,
    require,
    rpc,
    text,
    user_text,
)

EARLY_RESULT = 'persisted early child result #31e'
SUMMARY = 'outstanding batch operation'
NAMES = ('Swift', 'Hawk', 'Wren')


class Batch(Background):
    def respond(self, body):
        prompts = user_text(body)
        for name in NAMES:
            if f'Child marker {name}' in prompts:
                self.children.append(name)
                if name == 'Swift':
                    self.wait('parent holds batch receipt', self.parents_idle.is_set)
                    return text(EARLY_RESULT)
                require(name == 'Hawk', 'dependent child was started')
                return self.held_result(body)
        require(PARENT in prompts or RESUME in prompts, 'unexpected parent request')
        self.parents.append(prompts)
        if CALL_ID not in outputs(body):
            require(len(self.parents) == 1, 'batch was replayed')
            tasks: list[dict[str, str | list[str]]] = [
                {'tool': 'task', 'name': n, 'description': n, 'prompt': f'Child marker {n}', 'subagent_type': 'general'}
                for n in NAMES
            ]
            tasks[-1]['after'] = ['Hawk']
            return call('batch', CALL_ID, {'tool_calls': tasks})
        return text(DONE if SUMMARY in prompts else IDLE)

    def requests(self):
        return [rpc(self.env, 'doc.get', {'name': t['argv'][2] + '-q'})['value']
                for t in self.terminals() if t['argv'][:2] == [str(self.binary), '--herdr-task']]


class BatchTests(unittest.TestCase):
    def test_crash_after_delivering_one_part(self):
        s = self.enterContext(isolated_core(BINARY, HC, 'herdr-core', Batch))
        self.addCleanup(s.release.set)
        with s.process() as (first, _):
            requests = s.wait('two launched Core workers', lambda: (q if len(q := s.requests()) == 2 else None))
            session = requests[0]['session_id']
            self.assertCountEqual([q['input']['name'] for q in requests], NAMES[:2])
            s.wait('parent has received early part', lambda: any(EARLY_RESULT in p for p in s.parents))
            s.wait('early part saved in parent history', lambda: any(
                msg.get('partial', {}).get('task') == CALL_ID and EARLY_RESULT in msg['content'][0]['text']
                for msg in s.messages(session)))
            first.kill()
            first.wait(timeout=WAIT)
        with s.process(session) as run:
            s.wait('resumed parent reads the dependent child loss', lambda: any(
                RESUME in p and 'Wren' in p and 'lost:' in p for p in s.parents))
            s.release.set()
            s.finish(*run)
        for attempt in range(2):
            if attempt:
                with s.process(session) as run:
                    s.finish(*run)
            messages = s.messages(session)
            parts = [m for m in messages if m.get('partial', {}).get('task') == CALL_ID]
            self.assertCountEqual([m['partial']['end'] for m in parts], ['finished', 'finished', 'lost'])
            bodies = [m['content'][0]['text'] for m in parts]
            self.assertEqual(sum(EARLY_RESULT in body for body in bodies), 1)
            self.assertEqual(sum(FINAL in body for body in bodies), 1)
            self.assertIn('Wren', next(body for body in bodies if 'lost:' in body))
            s.verify_settlement(session, 'failed', SUMMARY)
            self.assertCountEqual(s.children, NAMES[:2])
            self.assertEqual(len(s.requests()), 2)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('maki', type=Path)
    args, cases = parser.parse_known_args()
    BINARY = args.maki.resolve(strict=True)
    if not HC:
        parser.error('Unix herdr-core CLI (hc) required')
    unittest.main(argv=[__file__, *cases], verbosity=2)
