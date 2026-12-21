"""Exercise model capability projection and persistence with isolated gateways."""
from contextlib import contextmanager
import http.client
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading

import verify_managed_configuration as managed
from verify_dispatch_timing import free_port


PATH = '/v1/model-capabilities'
ALIAS = 'q/model-v2-exact'
READER = 'fixture-reader'
CONFIG = {
    'preferences': {'keep': {'unrelated': True}, 'model_capabilities': {
        'q/model': {'context_window': 100},
        'q/model-v2': {'context_window': 200, 'max_output_tokens': 50, 'supports_vision': True},
        ALIAS: {'context_window': None, 'supports_vision': False},
        'gpt-6-astra': {'context_window': 1}}},
    'providers': [{'provider': 'fixture', 'engine': 'gpt', 'api': 'fixture-upstream',
                   'base_url': 'http://127.0.0.1:1/v1/chat/completions',
                   'model': [{'upstream': ALIAS}, 'q/model-v2-next', 'q/modelx', 'Q/model-v2-next', 'gpt-6-astra', 'private']}],
    'api_keys': [{'api': managed.KEY, 'model': ['all'], 'role': 'admin'},
                 {'api': READER, 'model': ['<' + m + '>' for m in
                    (ALIAS, 'q/model-v2-next', 'q/modelx', 'Q/model-v2-next', 'gpt-6-astra')]}],
}


@contextmanager
def gateway(binary, root, **options):
    port = free_port()
    env = {k: os.environ[k] for k in ('PATH', 'LANG') if k in os.environ}
    env.update(PORT=str(port), DISABLE_DATABASE='true', UNI_API_CONFIG_PATH=str(root / 'api.yaml'),
               RUST_RESPONSES_CONFIG_SNAPSHOT_PATH=str(root / 'snapshot'),
               UNI_API_SHARED_MEMORY_RESERVATION_PATH=str(root / 'ledger'),
               RUST_REQUEST_SPOOL_DIRECTORY=str(root / 'spool'), **options)

    def call(method, path, body=None, key=managed.KEY, status=200):
        headers = {'Content-Type': 'application/json'}
        if key:
            headers['Authorization'] = 'Bearer ' + key
        conn = http.client.HTTPConnection('127.0.0.1', port, timeout=4)
        try:
            conn.request(method, path, json.dumps(body) if body is not None else None, headers)
            response = conn.getresponse()
            raw = response.read()
            assert response.status == status, (method, path, response.status, status, raw)
            if path == PATH:
                assert response.getheader('Cache-Control') == 'no-store'
            return json.loads(raw)
        finally:
            conn.close()

    with (root / 'gateway.log').open('w') as log:
        with subprocess.Popen([binary], cwd=root, env=env, stdout=log, stderr=log) as process:
            try:
                managed.eventually(lambda: call('GET', '/healthz'))
                yield call
            finally:
                process.terminate()
                process.wait(timeout=6)


def models(call):
    result = call('GET', '/v1/models', key=READER)
    assert all(set(row) == {'name', 'description', 'release_date'} for row in result['models'])
    return {row['id']: row for row in result['data']}


def caps(row):
    return tuple(row[field] for field in ('context_window', 'max_output_tokens', 'supports_vision'))


def edit(revision, value):
    return {'revision': revision, 'model': ALIAS, 'capabilities': value}


def local(binary, root):
    file = root / 'api.yaml'
    file.write_text(json.dumps(CONFIG))
    file.chmod(0o600)
    with gateway(binary, root) as call:
        call('GET', PATH, key=None, status=403)
        call('PATCH', PATH, edit('bad', {}), key=READER, status=403)
        first = call('GET', PATH)
        assert first['writable'] is True and isinstance(first['revision'], str)
        assert first['data'][ALIAS]['supports_vision'] is False
        listing = models(call)
        assert caps(listing[ALIAS]) == (None, None, False)
        assert caps(listing['q/model-v2-next']) == (200, 50, True)
        assert caps(listing['q/modelx']) == caps(listing['Q/model-v2-next']) == (None, None, None)
        assert 'private' not in listing
        assert caps(listing['gpt-6-astra']) == (600000, None, None)
        assert listing['gpt-6-astra']['max_context_window'] == 872000
        assert 'data' not in call('GET', '/v1/models?client_version=')
        rev = first['revision']
        for invalid in ({'typo': 1}, {'max_output_tokens': 0}, {'context_window': -1},
                        {'context_window': '100'}, {'context_window': 1.0}, {'supports_vision': 1}, [], True):
            call('PATCH', PATH, edit(rev, invalid), status=400)
        call('PATCH', PATH, {'model': ALIAS, 'revision': rev}, status=400)
        call('PATCH', PATH, [rev, ALIAS, {}], status=400)
        call('PATCH', PATH, {**edit(rev, None), 'extra': True}, status=400)
        call('POST', '/v1/add_credits?paid_key=fixture-reader&amount=5')
        updated = call('PATCH', PATH, edit(rev, {'max_output_tokens': 19}))
        assert updated['revision'] != rev and call('GET', PATH) == updated
        call('PATCH', PATH, edit(rev, None), status=409)
        assert caps(models(call)[ALIAS]) == (None, 19, None)
        base = call('GET', '/v1/configuration/export')['bundle']['base']
        assert base['preferences']['keep'] == {'unrelated': True}
        assert base['api_keys'][1]['preferences']['credits'] == 5
        assert file.stat().st_mode & 0o777 == 0o600
    with gateway(binary, root) as call:
        assert call('GET', PATH) == updated
        deleted = call('PATCH', PATH, edit(updated['revision'], None))
        assert ALIAS not in deleted['data'] and deleted['revision'] != updated['revision']
        assert caps(models(call)[ALIAS]) == (200, 50, True)


class RemoteConfig(managed.Server):
    def do_GET(self):
        self.send_json(CONFIG)


def remote(binary, root, managed_mode):
    with ThreadingHTTPServer(('127.0.0.1', 0), managed.Server if managed_mode else RemoteConfig) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f'http://127.0.0.1:{server.server_port}/config'
        try:
            if not managed_mode:
                with gateway(binary, root, CONFIG_URL=url) as call:
                    first = call('GET', PATH)
                    assert first['writable'] is False and caps(models(call)[ALIAS]) == (None, None, False)
                    call('PATCH', PATH, edit(first['revision'], None), status=409)
                    assert call('GET', PATH) == first
                return
            managed.active = {'revision': 1, 'bundle': {'schema': 1, 'base': CONFIG,
                              'controls': {'version': 2, 'rules': [], 'temporary_channels': []}}}
            options = dict(UNI_API_MANAGED_CONFIG_URL=url, UNI_API_MANAGED_CONFIG_ADMIN_KEY=managed.KEY)
            with gateway(binary, root, **options) as call:
                first = call('GET', PATH)
                assert first['writable'] is True
                update = edit(first['revision'], {'context_window': 77})
                managed.fail_commit = True
                call('PATCH', PATH, update, status=503)
                assert call('GET', PATH) == first
                managed.fail_commit = False
                result = call('PATCH', PATH, update)
                assert result['revision'] != first['revision']
                assert caps(models(call)[ALIAS]) == (77, None, None)
                call('PATCH', PATH, update, status=409)
                assert managed.active['revision'] == 2
                assert managed.active['bundle']['base']['preferences']['model_capabilities'][ALIAS] == {'context_window': 77}
            with gateway(binary, root, **options) as call:
                assert call('GET', PATH) == result
            assert not (root / 'api.yaml').exists()
        finally:
            server.shutdown()


if __name__ == '__main__':
    binary = str(Path(sys.argv[1]).resolve())
    for check in (local, lambda b, r: remote(b, r, True), lambda b, r: remote(b, r, False)):
        with tempfile.TemporaryDirectory(prefix='uni-model-capabilities-') as directory:
            check(binary, Path(directory))
    print('PASS: capability projection, admin CAS, local and managed restart, remote read-only')
