"""Linux: python3 -B scripts/test_herdr_env.py target/debug/maki (requires hc)."""

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

from test_herdr_task import (
    DONE,
    ROOT,
    Scenario,
    call,
    isolated_core,
    require,
    rpc,
    text,
)

DUMMY_KEY = 'dummy-parent-key-for-isolated-worker'
DUMMY_HEADER = 'dummy-parent-header-for-isolated-worker'
KEY_VAR = 'MAKI_FIXTURE_CUSTOM_KEY'
HEADER_VAR = 'MAKI_FIXTURE_HEADER'
UNRELATED = 'SSH_AGENT_PID'


class SplitEnvironment(Scenario):
    def core(self, *args):
        if args != ('server', 'start'):
            return super().core(*args)
        root = self.cwd.parent
        default_socket = root / 'RUNTIME_DIR/herdr-core/default.sock'
        self.env['HC_SOCKET'] = str(default_socket)
        self.env.pop('HC_SESSION', None)
        daemon = self.env.copy()
        del daemon['HC_SOCKET']
        for key in ('XDG_STATE_HOME', 'XDG_CONFIG_HOME', 'HOME'):
            daemon[key] += '-daemon'
            Path(daemon[key]).mkdir(exist_ok=True)
        daemon.update({KEY_VAR: 'dummy-daemon', 'OPENAI_API_KEY': 'dummy-stale',
                       'ACMELUA_BASE_URL': 'http://127.0.0.1:1/v1'})
        subprocess.run([self.hc, *args], env=daemon, cwd=self.cwd, capture_output=True, check=True, timeout=15)
        return {}

    def respond(self, body):
        if 'task' in {tool['name'] for tool in body['tools']}:
            if any(item['type'] == 'function_call_output' for item in body['input']):
                return text(DONE)
            return call('task', 'call_env', {'name': 'Env', 'description': 'Env', 'prompt': 'Test the worker.'})
        live, = [terminal for terminal in self.terminals() if terminal['state'] == 'live']
        env = dict(pair.split(b'=', 1) for pair in Path(f'/proc/{live["pid"]}/environ').read_bytes().split(b'\0') if pair)
        for key in ('HOME', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'ACMELUA_BASE_URL', KEY_VAR, HEADER_VAR):
            require(env.get(key.encode()) == self.env[key].encode(), key)
        for key in ('OPENAI_API_KEY', UNRELATED, 'MAKI_TEST_NON_UTF8', 'MAKI_HERDR_LAUNCH_SOCKET'):
            require(key.encode() not in env, key)
        require(env.get(b'HC_TERMINAL_ID') == live['address'].encode(), 'worker terminal id')
        require(env.get(b'HC_TERMINAL_SOCKET') == self.env['HC_SOCKET'].encode(), 'worker socket')
        require(env.get(b'HC_SOCKET', env[b'HC_TERMINAL_SOCKET']) == self.env['HC_SOCKET'].encode(), 'Core discovery')
        require(env.get(b'HC_SESSION', b'default') == b'default', 'worker session')
        self.children.append(live['address'])
        return text('verified worker')


def run(binary, hc):
    with isolated_core(binary, hc, 'herdr-core', SplitEnvironment) as scenario:
        config = Path(scenario.env['XDG_CONFIG_HOME']) / 'maki'
        (config / 'providers.toml').write_text(f'[fixture]\napi_key_env = "{KEY_VAR}"\n[fixture.headers]\nX-Token = "${{{HEADER_VAR}}}"\n')
        scenario.env.update({KEY_VAR: DUMMY_KEY, HEADER_VAR: DUMMY_HEADER, UNRELATED: 'dummy-parent-only'})
        parent = dict(scenario.env)
        del parent['HC_SOCKET']
        parent['MAKI_TEST_NON_UTF8'] = os.fsdecode(b'\xff')
        proc = subprocess.run([binary, '-p', '--yolo', '--model', 'acmelua/acme-1', '--max-turns', '4',
                               '--output-format', 'json', ROOT], env=parent, cwd=scenario.cwd, check=False,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        require(not scenario.errors, scenario.errors)
        require(proc.returncode == 0, proc.stderr)
        require(json.loads(proc.stdout)['result'] == DONE and len(scenario.children) == 1, 'worker completion')
        term, = scenario.terminals()
        key = term['argv'][2]
        visible = [term, *(rpc(scenario.env, 'doc.get', {'name': f'{key}-{suffix}'}) for suffix in ('q', 'i', 'r'))]
        for secret in (DUMMY_KEY, DUMMY_HEADER):
            require(secret not in json.dumps(visible), 'credential in Core terminal or document')
        scenario.core('server', 'stop')
        scenario.core('server', 'start')
        state = scenario.cwd.parent / 'STATE_HOME-daemon/herdr-core'
        require(any(state.rglob('terminals.json')), 'missing isolated Core terminal manifest')
        for path in state.rglob('*'):
            if path.is_file():
                data = path.read_bytes()
                require(all(secret.encode() not in data for secret in (DUMMY_KEY, DUMMY_HEADER)), path.name)
        print('Verified shell discovery, worker environment, removal of stale credentials, and Core persistence.')


if __name__ == '__main__':
    run(Path(sys.argv[1]).resolve(strict=True), shutil.which('hc'))
