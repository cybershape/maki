"""Run with cargo build --bin maki && python3 scripts/test_prompt_wire.py."""

import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path

from test_herdr_background import outputs, user_text
from test_herdr_task import Provider, ProviderServer, call, sse, text

BINARY = Path(__file__).resolve().parents[1] / 'target/debug/maki'
MODEL = 'gpt-6.2-wire'
MAIN = 'You are Maki'
RESEARCH = 'You are a research agent'
SUMMARY_ROLE = 'summarizing conversations'
ROOT = 'Run the wire fixture task.'
CHILD = 'Inspect the wire fixture.'
RESUME = 'Continue the saved wire fixture.'
SUMMARY = 'Saved facts from the wire fixture.'
ANSWER = 'Wire fixture finished.'


def serve_mcp():
    for line in sys.stdin:
        req = json.loads(line)
        if 'id' not in req:
            continue
        if req['method'] == 'initialize':
            result = {'protocolVersion': req['params']['protocolVersion'], 'capabilities': {'tools': {}},
                      'serverInfo': {'name': 'wirelib', 'version': '1'}}
        elif req['method'] == 'tools/list':
            result = {'tools': [{'name': 'fixture_lookup', 'description': 'Wire fixture lookup',
                                 'inputSchema': {'type': 'object', 'properties': {}}}]}
        else:
            result = {}
        print(json.dumps({'jsonrpc': '2.0', 'id': req['id'], 'result': result}), flush=True)


class PromptWire(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        config = self.root / 'config/maki'
        config.mkdir(parents=True)
        self.config = config
        self.server = self.enterContext(ProviderServer(('127.0.0.1', 0), Provider))
        self.errors = []
        self.requests = []
        self.server.scenario = self
        thread = threading.Thread(target=self.server.serve_forever)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(self.server.shutdown)
        (config / 'plugin.toml').write_text('providers = ["wire"]\n[permissions]\nnet = true\nnet_hosts = ["127.0.0.1"]\n')
        (config / 'init.lua').write_text(f'''
maki.provider.register({{
  slug = 'wire', display_name = 'Wire fixture', codec = 'openai-responses',
  base_url = 'http://127.0.0.1:{self.server.server_port}/v1',
  models = {{ {{ prefixes = {{ '{MODEL}' }}, context_window = 200000 }} }},
}})
maki.setup({{ plugins = {{ task = {{ backend = 'builtin' }} }} }})
''')

    def respond(self, body):
        self.requests.append(body)
        return self.reply(body)

    def prompt(self, prompt, *args):
        env = {'HOME': str(self.root), 'PATH': os.defpath, 'SHELL': '/bin/sh',
               'XDG_CONFIG_HOME': str(self.config.parent)}
        command = [BINARY, '-p', '--yolo', '-m', 'wire/' + MODEL, '--output-format', 'json',
                   '--max-turns', '8', *args, prompt]
        with subprocess.Popen(command, env=env, cwd=self.root, start_new_session=True, text=True,
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                stdout, stderr = proc.communicate(timeout=45)
            finally:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        self.assertFalse(self.errors, self.errors)
        self.assertEqual(proc.returncode, 0, (stdout[-1500:], stderr[-1500:]))
        result = json.loads(stdout)
        self.assertFalse(result['is_error'], result)
        self.assertTrue(result['result'].endswith(ANSWER), result)
        return result['session_id']

    def assert_role(self, body, identity):
        self.assertEqual(body['model'], MODEL)
        self.assertNotIn('instructions', body)
        roles = [msg.get('role') for msg in body['input']]
        self.assertEqual(roles[0], 'developer')
        self.assertEqual(roles.count('developer'), 1)
        self.assertIn(identity, body['input'][0]['content'][0]['text'])

    def delegate(self, background):
        def reply(body):
            if CHILD in user_text(body):
                return text('Child complete.')
            if not outputs(body):
                return call('task', 'delegate', {'name': 'Probe', 'description': 'Wire fixture',
                                                'subagent_type': 'research', 'prompt': CHILD})
            return text(ANSWER)

        self.reply = reply
        self.prompt(ROOT, '--background-timeout', '15' if background else '0')
        parent = self.requests[0]
        self.assert_role(parent, MAIN)
        self.assertIn(ROOT, user_text(parent))
        parent_tools = {t['name']: t for t in parent['tools']}
        for tool in parent_tools.values():
            description = tool['description']
            if 'Examples:' in description:
                self.assertEqual(description.count('Examples:'), 1, tool['name'])
                self.assertRegex(description.split('Examples:')[1], r'^\s*```(?:json)?\n\s*[^`\s]')
        for name in ('batch', 'task'):
            description = parent_tools[name]['description']
            self.assertIn('Examples:', description, name)
            section = description.split('Examples:')[1]
            examples = [json.loads(block) for block in re.findall(r'```json\n(.*?)\n```', section, re.DOTALL)]
            self.assertTrue(examples, name)
            for example in examples:
                if name == 'batch':
                    self.assertTrue(example['tool_calls'])
                    for entry in example['tool_calls']:
                        self.assertTrue(entry['tool'])
                        self.assertTrue(entry['parameters'])
                else:
                    for field in ('name', 'description', 'prompt'):
                        self.assertTrue(example[field])
        if background:
            schema = parent_tools['task_message']['parameters']
            self.assertIn('id', schema['properties'])
            self.assertIn('id', schema['required'])
        child, = [body for body in self.requests if CHILD in user_text(body)]
        self.assert_role(child, RESEARCH)
        tools = {t['name']: t for t in child['tools']}
        self.assertTrue({'task', 'write', 'edit'}.isdisjoint(tools), list(tools))
        self.assertEqual('task_message' in tools, background)
        if background:
            schema = tools['task_message']['parameters']
            self.assertNotIn('id', schema['properties'])
            self.assertNotIn('id', schema['required'])
        self.assertEqual('parent is waiting' in user_text(child).lower(), not background)

    def test_synchronous_child(self):
        self.delegate(False)

    def test_background_child(self):
        self.delegate(True)

    def test_mcp_catalog(self):
        command = [sys.executable, str(Path(__file__).resolve()), '--mcp-fixture']
        (self.config / 'mcp.toml').write_text(f'[mcp.wirelib]\ncommand = {json.dumps(command)}\n')
        self.reply = lambda _: text(ANSWER)
        self.prompt(ROOT)
        body, = self.requests
        self.assert_role(body, MAIN)
        tools = {tool['name']: tool for tool in body['tools']}
        description = tools['code_execution']['description']
        self.assertIn('wirelib', description)
        self.assertIn('fixture_lookup', description)
        self.assertTrue({'wirelib__fixture_lookup', 'tool_search'}.isdisjoint(tools))

    def test_resume_first_post_replays_history(self):
        self.reply = lambda _: text(ANSWER)
        session = self.prompt(ROOT)
        self.prompt(RESUME, '--resume', session)
        start, resumed = self.requests
        self.assert_role(resumed, MAIN)
        self.assertEqual(resumed['input'][:len(start['input'])], start['input'])
        self.assertEqual(start['tools'], resumed['tools'])
        appended = resumed['input'][len(start['input']):]
        self.assertEqual([msg['role'] for msg in appended if 'role' in msg], ['assistant', 'user'])
        self.assertIn(RESUME, user_text({'input': appended}))

    def test_compaction_and_resume(self):
        def reply(body):
            if len(self.requests) == 1:
                return sse([('output_text.delta', {'delta': ANSWER})], input_tokens=195000)
            if SUMMARY_ROLE in body['input'][0]['content'][0]['text']:
                return text(SUMMARY)
            return text(ANSWER)

        self.reply = reply
        session = self.prompt(ROOT)
        self.prompt(RESUME, '--resume', session)
        start, summary, resumed = self.requests
        self.assert_role(start, MAIN)
        self.assert_role(summary, SUMMARY_ROLE)
        self.assertIn(ROOT, user_text(summary))
        self.assertFalse(summary.get('tools'))
        self.assert_role(resumed, MAIN)
        assistant_text = [part['text'] for msg in resumed['input'] if msg.get('role') == 'assistant'
                          for part in msg['content'] if part['type'] == 'output_text']
        self.assertIn(SUMMARY, assistant_text)
        self.assertIn(RESUME, user_text(resumed))
        self.assertEqual(start['tools'], resumed['tools'])


if __name__ == '__main__':
    if sys.argv[1:] == ['--mcp-fixture']:
        serve_mcp()
    else:
        unittest.main()
