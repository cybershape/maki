"""Run with cargo build --locked --bin maki && python3 scripts/test_herdr_task.py target/debug/maki."""

import argparse
import hashlib
import json
import os
import shutil
import socket
import subprocess
import tempfile
import threading
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Protocol

FIXTURE = Path(__file__).resolve().parents[1] / 'maki-lua/tests/fixtures/provider_plugin'
CASES = ('Text', 'Shape', 'Fault', 'After')
SCHEMA = {'type': 'object', 'properties': {'answer': {'type': 'integer'}}, 'required': ['answer']}
TEXT = 'fixture child finished'
ERROR = 'fixture provider rejected child'
DONE = 'fixture parent finished'
ROOT = 'Run the fixture task sequence.'
# One mock response costs $0.125 at 100 billion nano-AIU per dollar.
TURN_NANO_AIU = 12_500_000_000
TURN_USD = 0.125


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def sse(events, input_tokens=12):
    complete = {'response': {'status': 'completed', 'usage': {'input_tokens': input_tokens, 'output_tokens': 5}},
                'copilot_usage': {'total_nano_aiu': TURN_NANO_AIU}}
    return ''.join(f'event: response.{event}\ndata: {json.dumps(data)}\n\n'
                   for event, data in [*events, ('completed', complete)]).encode()


def text(value):
    return sse([('output_text.delta', {'delta': value})])


def call(name, call_id, args):
    return sse([('output_item.added', {'item': {'type': 'function_call', 'name': name, 'call_id': call_id}}),
                ('function_call_arguments.delta', {'delta': json.dumps(args)})])


def request(stream, index, method, params):
    message = {'jsonrpc': '2.0', 'id': index, 'method': method, 'params': params}
    stream.write(json.dumps(message).encode() + b'\n')
    stream.flush()
    reply = json.loads(stream.readline())
    require(reply.get('id') == index and 'result' in reply, reply)
    return reply['result']


@contextmanager
def core_stream(env, timeout=5):
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(timeout)
        conn.connect(env['HC_SOCKET'])
        with conn.makefile('rwb') as stream:
            request(stream, 1, 'hello', {'generation': 1, 'framed': False})
            yield stream


def rpc(env, method, params):
    with core_stream(env) as stream:
        return request(stream, 2, method, params)


class Scenario:
    def __init__(self, backend, binary, hc, env, cwd):
        self.backend = backend
        self.binary = binary
        self.env = env
        self.cwd = cwd
        self.hc = hc
        self.outputs = {}
        self.children = []
        self.errors = []

    def core(self, *args):
        proc = subprocess.run([self.hc, *args], env=self.env, cwd=self.cwd, stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, check=False, timeout=15)
        require(proc.returncode == 0, f'hc {args}: {proc.stderr}')
        return json.loads(proc.stdout)

    def terminals(self):
        return rpc(self.env, 'terminal.list', {'all': True})['terminals']

    def respond(self, body):
        require(body['model'] == 'acme-1', body['model'])
        inputs = body['input']
        prompts = [part['text'] for msg in inputs if msg.get('role') == 'user'
                   for part in msg['content'] if part['type'] == 'input_text']
        results = {item['call_id']: item['output'] for item in inputs if item['type'] == 'function_call_output'}
        tools = {tool['name'] for tool in body['tools']}
        require('herdr_task_child' not in tools, 'private worker tool exposed to model')
        if any(ROOT in prompt for prompt in prompts):
            require('task' in tools, 'parent has no model-facing task tool')
            for name in CASES:
                call_id = 'call_' + name
                if call_id in results:
                    self.outputs[name] = results[call_id]
                    continue
                args = {'name': name, 'description': 'fixture ' + name, 'prompt': 'Child marker ' + name}
                if name in ('Shape', 'Fault'):
                    args['output_schema'] = SCHEMA
                if name == 'After':
                    args['after'] = ['Fault']
                return call('task', call_id, args)
            return text(DONE)

        name = next((name for name in CASES if any('Child marker ' + name in p for p in prompts)), None)
        require(name in CASES[:-1], f'unexpected child provider request: {name}')
        self.children.append(name)
        if self.backend == 'herdr-core':
            snapshot = self.terminals()
            terminals = [t for t in snapshot if t['state'] == 'live' and t['argv'][:2] == [str(self.binary), '--herdr-task']
                         and rpc(self.env, 'doc.get', {'name': t['argv'][2] + '-q'})['value']['input']['name'] == name]
            require(len(terminals) == 1, f'{name} worker missing or duplicated: {snapshot}')
        require(not {'write', 'edit'} & tools, ('research child received write access', tools))
        if name == 'Fault':
            if 'call_fault_result' in results:
                return None
            return call('structured_output', 'call_fault_result', {'answer': 0})
        if name == 'Shape':
            require('structured_output' in tools, 'schema tool missing in child')
            if 'call_shape_result' in results:
                require('Output recorded.' in results['call_shape_result'], results['call_shape_result'])
                return text('schema call complete')
            if self.children.count(name) == 1:
                return text('fixture initial reply without a structured result')
            require(any('structured_output' in prompt and 'Child marker' not in prompt for prompt in prompts),
                    'missing structured-output follow-up')
            return call('structured_output', 'call_shape_result', {'answer': 42})
        return text(TEXT)

    def verify(self, parent):
        require(parent['result'] == DONE and not parent['is_error'], parent)
        require(self.children == ['Text', 'Shape', 'Shape', 'Shape', 'Fault', 'Fault'], self.children)
        require(parent['num_turns'] == 5 and parent['total_cost_usd'] == 10 * TURN_USD, parent)
        require(parent['usage']['input_tokens'] == 10 * 12 and parent['usage']['output_tokens'] == 10 * 5, parent)
        outputs = {k: v.split('\n\n', 1)[-1] if v.startswith('[Could not start in the background') else v
                   for k, v in self.outputs.items()}
        require(outputs['Text'] == TEXT, outputs['Text'])
        require(json.loads(outputs['Shape']) == {'answer': 42}, outputs['Shape'])
        require(ERROR in outputs['Fault'], outputs['Fault'])
        require("dependency 'Fault' failed" in outputs['After'] and ERROR in outputs['After'], outputs['After'])
        terminals = self.terminals()
        expected = list(CASES[:-1]) if self.backend == 'herdr-core' else []
        require(len(terminals) == len(expected), terminals)
        names = []
        for term in terminals:
            argv = term['argv']
            require(len(argv) == 3, argv)
            base = argv[2]
            request = rpc(self.env, 'doc.get', {'name': base + '-q'})['value']
            name = request['input']['name']
            names.append(name)
            session, call_id = request['session_id'].encode(), request['call_id'].encode()
            digest = hashlib.sha256(len(session).to_bytes(8, 'big') + session + call_id).hexdigest()[:26]
            require(base == digest and request['session_id'] == parent['session_id'], (base, request['session_id']))
            require(name in expected and request['delegation'], request['input'])
            result = rpc(self.env, 'doc.get', {'name': base + '-r'})['value']
            require(result['call_id'] == request['call_id'] and result['llm_output'] == outputs[name], result)
            require(result['end'] == ('failed' if name == 'Fault' else 'finished'), result)
        require(sorted(names) == sorted(expected), names)
        return self.outputs


class ProviderScenario(Protocol):
    errors: list[str]

    def respond(self, body: dict) -> bytes | None: ...


class ProviderServer(ThreadingHTTPServer):
    scenario: ProviderScenario


class Provider(BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        pass

    def do_GET(self):
        require(self.path.endswith('/models'), self.path)
        self.reply(200, 'application/json', b'{"data":[{"id":"acme-1"}]}')

    def do_POST(self):
        assert isinstance(self.server, ProviderServer)
        scenario = self.server.scenario
        try:
            require(self.path.endswith('/responses'), self.path)
            result = scenario.respond(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
        except Exception as error:  # noqa: BLE001 - surface request-handler failures in the test thread.
            scenario.errors.append(repr(error))
            result = None
        if result is None:
            self.reply(400, 'application/json', json.dumps({'error': {'message': ERROR}}).encode())
        else:
            self.reply(200, 'text/event-stream', result)

    def reply(self, status, content_type, body):
        try:
            self.send_response(status)
            self.send_header('Content-Type', content_type)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            # A crash or a cancelled provider request closes its HTTP connection.
            pass


@contextmanager
def isolated_core(binary, hc, backend, scenario_type=Scenario):
    with tempfile.TemporaryDirectory(prefix='maki-hc-') as tmp, ProviderServer(('127.0.0.1', 0), Provider) as http:
        root = Path(tmp)
        env = {'HOME': str(root / 'home'), 'SHELL': '/bin/sh', 'PATH': f'{Path(hc).parent}:{os.defpath}',
               'HC_SESSION': root.name, 'HC_SOCKET': str(root / 'hc.sock'), 'TERM': 'xterm-256color',
               'ACMELUA_BASE_URL': f'http://127.0.0.1:{http.server_port}/v1'}
        for key in ['CONFIG_HOME', 'RUNTIME_DIR', 'DATA_HOME', 'CACHE_HOME', 'STATE_HOME']:
            env['XDG_' + key] = str(root / key)
            (root / key).mkdir(mode=0o700)
        cwd = root / 'home'
        cwd.mkdir()
        config = root / 'CONFIG_HOME/maki'
        shutil.copytree(FIXTURE, config)
        with (config / 'init.lua').open('a') as init:
            init.write('\nmaki.setup({ plugins = { task = { backend = "' + backend + '" } } })\n')
        scenario = http.scenario = scenario_type(backend, binary, hc, env, cwd)
        thread = threading.Thread(target=http.serve_forever)
        thread.start()
        try:
            scenario.core('server', 'start')
            require(Path(env['HC_SOCKET']).is_socket(), 'isolated Core did not bind the requested socket')
            require(not scenario.terminals(), 'isolated Core was not empty')
            yield scenario
        finally:
            try:
                if Path(env['HC_SOCKET']).is_socket():
                    try:
                        for terminal in scenario.terminals():
                            if terminal['state'] == 'live':
                                rpc(env, 'terminal.kill', {'terminal': terminal['address']})
                    finally:
                        scenario.core('server', 'stop')
            finally:
                http.shutdown()
                thread.join()


def run(binary, hc, backend):
    with isolated_core(binary, hc, backend) as scenario:
        proc = subprocess.run([binary, '-p', '--yolo', '--model', 'acmelua/acme-1', '--max-turns', '8',
                               '--output-format', 'json', ROOT], env=scenario.env, cwd=scenario.cwd,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False, timeout=90)
        require(not scenario.errors, scenario.errors)
        require(proc.returncode == 0, (proc.stdout[-1800:], proc.stderr[-1800:]))
        outputs = scenario.verify(json.loads(proc.stdout))
        print(f'{backend}: four task results, {len(scenario.children)} child requests, '
              f'{len(scenario.terminals())} terminals', flush=True)
        return outputs


class Limited(Scenario):
    def respond(self, body):
        if 'task' in {tool['name'] for tool in body['tools']}:
            return call('task', 'call_limit', {'name': 'Limit', 'description': 'limit fixture',
                                                'prompt': 'Report the fixture result.', 'output_schema': SCHEMA})
        self.children.append(body['model'])
        if len(self.children) == 1:
            return call('structured_output', 'call_answer', {'answer': 42})
        return text('unexpected extra child turn')


def run_limit(binary, hc, flag, value, stop_reason):
    with isolated_core(binary, hc, 'herdr-core', Limited) as scenario:
        proc = subprocess.run([binary, '-p', '--yolo', '--model', 'acmelua/acme-1', flag, value,
                               '--output-format', 'json', ROOT], env=scenario.env, cwd=scenario.cwd,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, check=False, timeout=90)
        require(not scenario.errors, scenario.errors)
        require(proc.stdout, proc.stderr)
        parent = json.loads(proc.stdout)
        require(parent['stop_reason'] == stop_reason and parent['num_turns'] == 1, parent)
        require(len(scenario.children) == 1 and parent['total_cost_usd'] == 2 * TURN_USD, parent)
        require(parent['usage']['input_tokens'] == 24 and parent['usage']['output_tokens'] == 10, parent)
        if flag == '--max-budget-usd':
            require('builtin task runner' in proc.stderr and not scenario.terminals(), proc.stderr)
        else:
            require(len(scenario.terminals()) == 1, scenario.terminals())


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('maki', type=Path)
    args = parser.parse_args()
    hc = shutil.which('hc')
    if not hc:
        parser.error('Unix herdr-core CLI (hc) required')
    binary = args.maki.resolve(strict=True)
    run_limit(binary, hc, '--max-turns', '1', 'max_turns')
    run_limit(binary, hc, '--max-budget-usd', '0.20', 'max_budget')
    builtin = run(binary, hc, 'builtin')
    core = run(binary, hc, 'herdr-core')
    require(builtin == core, (builtin, core))
    print('builtin and herdr-core returned the same four model-facing task results')
