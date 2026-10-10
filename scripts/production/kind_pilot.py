#!/usr/bin/env python3
"""Source-owned adapter for the complete local kind pilot.

AW owns runtime acquisition, process supervision, container control and cleanup.
Source owns rendering, the scenario and its independent functional acceptance.
"""
import argparse
import base64
import fcntl
import gzip
import hashlib
import http.client
import io
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
import uuid
from pathlib import Path
from kind_pilot_evidence import (ARTIFACT_ROOT, BINARY_SHA, CONTROL_ROOT, EXPECTED_UID,
    IMAGE_INDEX, SOURCE, canonical, closed, hash_value, pack_evidence, read, regular,
    require, sha, write)
from load_client import Api
import run_pilot
import pilot_workflow
from pilot_workflow import records, restart, setup

RUN_PATHS = {'run_input': '/work/control/run-input.json', 'run_result': '/work/control/run-result.json',
    'request': '/work/control/request.json', 'ack': '/work/control/ack.json',
    'control_input': '/work/control/control-input.json', 'control_result': '/work/control/control-result.json',
    'artifact_root': '/work/artifacts/'}
REQUEST_KEYS = {'schema', 'descriptor_sha256', 'pod_uid', 'server_container', 'restart_index',
                'paced_seconds', 'request_id', 'action'}


def source_sha(value):
    require(isinstance(value, str) and re.fullmatch('[0-9a-f]{40}', value), 'driver source differs')
    return value


def driver_files():
    scripts = Path(__file__).resolve().parents[1]
    files = []
    for folder in ('production', 'release'):
        for path in sorted((scripts / folder).glob('*.py')):
            if path.name.startswith('test_'):
                continue
            regular(path, 1024 * 1024)
            files.append((path, 'scripts/' + folder + '/' + path.name))
    require(len(files) <= 64 and any(name.endswith('/kind_pilot_evidence.py') for _, name in files),
            'driver closure differs')
    return files


def driver_manifest(revision):
    return {'schema': 'sift.kind-driver-manifest/v1', 'driver_source_commit': source_sha(revision),
            'runtime_source_commit': SOURCE,
            'files': [{'relative_path': name, 'bytes': path.stat().st_size, 'sha256': sha(path)}
                      for path, name in driver_files()]}


def validate_driver(revision, expected_hash):
    path = Path(__file__).resolve().parents[2] / 'driver-manifest.json'
    require(sha(regular(path, 128 * 1024)) == hash_value(expected_hash), 'driver manifest changed')
    manifest = read(path, 128 * 1024)
    require(manifest == driver_manifest(revision), 'mounted driver closure differs')
    return manifest


def render(value):
    closed(value, {'schema', 'phase', 'descriptor_sha256', 'source_commit', 'main_image',
        'auxiliary_image', 'resources', 'private_inputs', 'driver_source_commit', 'namespace', 'task_id'},
        'faberline.aw.sift-pilot.render-input.v2')
    require(value['phase'] == 'render' and value['source_commit'] == SOURCE, 'render source differs')
    binding = hash_value(value['descriptor_sha256'])
    revision = source_sha(value['driver_source_commit'])
    namespace = value['namespace']
    require(isinstance(namespace, str) and re.fullmatch('[a-z0-9][a-z0-9-]{0,62}', namespace),
            'namespace differs')
    require(isinstance(value['task_id'], str) and 0 < len(value['task_id']) <= 128, 'task ID differs')
    names = value['resources']
    require(names == {'bundle_config_map': 'pilot-bundle', 'resource_quota': 'pilot-quota',
        'network_policy': 'pilot-deny-all', 'pod': 'sift-trial'}, 'fixed resource names differ')
    keys = ['admin', 'collector', 'token', 'registry', 'public_ca', 'leaf', 'key', 'webhook_token']
    require(value['private_inputs'] == [{'secret_name': 'trial-credentials', 'secret_type': 'Opaque',
        'keys': keys}], 'private input declaration differs')
    for image in (value['main_image'], value['auxiliary_image']):
        require(isinstance(image, str) and image.startswith('local/') and
                re.fullmatch('[a-z0-9._/:+-]+', image), 'cached image alias differs')
    project = 'sift-pilot-' + binding[:16]
    manifest = driver_manifest(revision)
    manifest_raw = canonical(manifest) + b'\n'
    data = {'driver-manifest': base64.b64encode(manifest_raw).decode()}
    items = [{'key': 'driver-manifest', 'path': 'driver-manifest.json'}]
    for index, (path, relative) in enumerate(driver_files()):
        key = 'file-' + str(index)
        data[key] = base64.b64encode(path.read_bytes()).decode()
        items.append({'key': key, 'path': relative})
    config = {'apiVersion': 'v1', 'kind': 'ConfigMap', 'metadata': {'name': 'pilot-bundle'}, 'binaryData': data}
    require(len(canonical(config)) < 1024 * 1024, 'driver ConfigMap exceeds its limit')
    security = {'runAsNonRoot': True, 'runAsUser': EXPECTED_UID, 'runAsGroup': EXPECTED_UID,
        'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True, 'capabilities': {'drop': ['ALL']}}
    locations = {'work': '/work', 'data': '/var/lib/sift', 'receiver': '/receiver',
                 'bundle': '/opt/sift-pilot', 'credentials': '/credentials', 'tmp': '/tmp'}
    def mounts(*selected):
        return [{'name': name, 'mountPath': locations[name], 'readOnly': name in ('bundle', 'credentials')}
                for name in selected]
    def environment(name, item=None, field=None):
        return {'name': name, 'valueFrom': {'fieldRef': {'fieldPath': field}}} if field else {'name': name, 'value': item}
    server = {'name': 'server', 'image': value['main_image'], 'imagePullPolicy': 'Never',
        'command': ['/usr/local/bin/sift'], 'args': ['serve', '--host', '0.0.0.0', '--port', '7380',
            '--grpc-port', '4317', '--data-dir', '/var/lib/sift', '--log-level', 'off'],
        'env': [environment('SIFT_AUTH', 'required'), environment('SIFT_TOKEN_REGISTRY_FILE', '/credentials/registry'),
            environment('SIFT_CONTROL_PROJECTS', project), environment('SIFT_WEBHOOK_SECRET_DIRECTORY', '/credentials'),
            environment('SIFT_WEBHOOK_ALLOWED_HOSTS', 'localhost'), environment('SSL_CERT_FILE', '/credentials/public_ca'),
            {'name': 'SIFT_TOKEN', 'valueFrom': {'secretKeyRef': {'name': 'trial-credentials', 'key': 'token'}}}],
        'resources': {'requests': {'cpu': '250m', 'memory': '512Mi', 'ephemeral-storage': '512Mi'},
            'limits': {'cpu': '1000m', 'memory': '2Gi', 'ephemeral-storage': '2Gi'}},
        'securityContext': security, 'volumeMounts': mounts('data', 'credentials', 'tmp'),
        'readinessProbe': {'httpGet': {'path': '/readyz', 'port': 7380}, 'periodSeconds': 2, 'timeoutSeconds': 1}}
    receiver_code = "import json,shutil;from pathlib import Path;from pilot_receiver import server;shutil.copyfile('/credentials/key','/receiver/key.pem');shutil.copyfile('/credentials/leaf','/receiver/server.pem');Path('/receiver/token').write_text(json.loads(Path('/credentials/pilot.json').read_text())['bearer_token']);server('/receiver',443,host='127.0.0.1').serve_forever()"
    receiver = {'name': 'receiver', 'image': value['auxiliary_image'], 'imagePullPolicy': 'Never',
        'command': ['python3', '-B', '-u', '-c', receiver_code], 'workingDir': '/opt/sift-pilot/scripts/production',
        'env': [environment('PYTHONDONTWRITEBYTECODE', '1')],
        'resources': {'requests': {'cpu': '25m', 'memory': '64Mi', 'ephemeral-storage': '16Mi'},
            'limits': {'cpu': '100m', 'memory': '128Mi', 'ephemeral-storage': '32Mi'}},
        'securityContext': security, 'volumeMounts': mounts('receiver', 'bundle', 'credentials'),
        'startupProbe': {'exec': {'command': ['python3', '-c', "import http.client,ssl;c=http.client.HTTPSConnection('localhost',443,timeout=1,context=ssl.create_default_context(cafile='/credentials/public_ca'));c.request('GET','/readyz');r=c.getresponse();assert r.status==200"]},
            'periodSeconds': 2, 'failureThreshold': 45}}
    helper = {'name': 'control-helper', 'image': value['auxiliary_image'], 'imagePullPolicy': 'Never',
        'command': ['python3', '-B', '-u', '-c', "import time;from pathlib import Path;Path('/work/control').mkdir(mode=0o700,exist_ok=True);time.sleep(4500)"],
        'workingDir': '/opt/sift-pilot',
        'env': [environment('PYTHONDONTWRITEBYTECODE', '1'), environment('TRIAL_PROJECT', project),
            environment('POD_UID', field='metadata.uid'), environment('POD_NAMESPACE', field='metadata.namespace'),
            environment('NODE_NAME', field='spec.nodeName')],
        'resources': {'requests': {'cpu': '100m', 'memory': '256Mi', 'ephemeral-storage': '256Mi'},
            'limits': {'cpu': '300m', 'memory': '512Mi', 'ephemeral-storage': '1Gi'}},
        'securityContext': security, 'volumeMounts': mounts('work', 'receiver', 'bundle', 'credentials', 'tmp')}
    init = {'name': 'prepare-private-roots', 'image': value['auxiliary_image'], 'imagePullPolicy': 'Never',
        'command': ['python3', '-B', '-c', "import os;paths=['/work','/var/lib/sift','/receiver','/tmp'];[(os.chown(p,65532,65532),os.chmod(p,0o700)) for p in paths]"],
        'securityContext': {'runAsUser': 0, 'runAsGroup': 0, 'runAsNonRoot': False,
            'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True,
            'capabilities': {'drop': ['ALL'], 'add': ['CHOWN', 'FOWNER', 'DAC_OVERRIDE']}},
        'resources': {'requests': {'cpu': '10m', 'memory': '8Mi', 'ephemeral-storage': '8Mi'},
            'limits': {'cpu': '100m', 'memory': '128Mi', 'ephemeral-storage': '16Mi'}},
        'volumeMounts': mounts('work', 'data', 'receiver', 'tmp')}
    pod = {'apiVersion': 'v1', 'kind': 'Pod', 'metadata': {'name': 'sift-trial'},
        'spec': {'automountServiceAccountToken': False, 'shareProcessNamespace': True,
            'restartPolicy': 'Always', 'activeDeadlineSeconds': 4500, 'terminationGracePeriodSeconds': 25,
            'securityContext': {'runAsUser': EXPECTED_UID, 'runAsGroup': EXPECTED_UID, 'fsGroup': EXPECTED_UID,
                'seccompProfile': {'type': 'RuntimeDefault'},
                'sysctls': [{'name': 'net.ipv4.ip_unprivileged_port_start', 'value': '0'}]},
            'initContainers': [init], 'containers': [server, receiver, helper], 'volumes': [
                {'name': name, 'emptyDir': {'sizeLimit': size}} for name, size in
                [('work', '1Gi'), ('data', '2Gi'), ('receiver', '16Mi'), ('tmp', '16Mi')]] + [
                {'name': 'bundle', 'configMap': {'name': 'pilot-bundle', 'defaultMode': 292, 'items': items}},
                {'name': 'credentials', 'secret': {'secretName': 'trial-credentials', 'defaultMode': 288,
                    'items': [{'key': key, 'path': 'pilot.json' if key == 'webhook_token' else key} for key in keys]}}]}}
    quota = {'apiVersion': 'v1', 'kind': 'ResourceQuota', 'metadata': {'name': 'pilot-quota'},
        'spec': {'hard': {'pods': '1', 'requests.cpu': '500m', 'limits.cpu': '1500m',
            'requests.memory': '1Gi', 'limits.memory': '3Gi', 'requests.ephemeral-storage': '1Gi', 'limits.ephemeral-storage': '4Gi'}}}
    network = {'apiVersion': 'networking.k8s.io/v1', 'kind': 'NetworkPolicy',
        'metadata': {'name': 'pilot-deny-all'}, 'spec': {'podSelector': {},
            'policyTypes': ['Ingress', 'Egress'], 'ingress': [], 'egress': []}}
    resources = [{'apiVersion': 'v1', 'kind': 'Namespace', 'metadata': {'name': namespace}}, config, quota, network, pod]
    for resource in resources:
        resource['metadata']['labels'] = {'sift.local/run': value['task_id']}
        if resource['kind'] != 'Namespace':
            resource['metadata']['namespace'] = namespace
    return {'schema': 'faberline.aw.sift-pilot.render-output.v2', 'phase': 'render',
        'descriptor_sha256': binding, 'source_commit': SOURCE, 'driver_source_commit': revision,
        'driver_manifest_sha256': hashlib.sha256(manifest_raw).hexdigest(), 'resources': resources,
        'private_inputs': value['private_inputs'],
        'runner_target': {'pod': 'sift-trial', 'container': 'control-helper'},
        'restart_target': {'pod': 'sift-trial', 'server_container': 'server', 'helper_container': 'control-helper',
            'helper_path': '/opt/sift-pilot/scripts/production/kind_pilot.py', 'helper_sha256': sha(Path(__file__)),
            'request_path': '/work/control/request.json', 'ack_path': '/work/control/ack.json'}}


def serving():
    found = []
    for path in Path('/proc').glob('[0-9]*/cmdline'):
        try:
            argv = path.read_bytes().split(b'\0')
            argv = [part for part in argv if part]
            if argv[:3] == [b'/usr/local/bin/sift', b'/usr/local/bin/sift', b'serve']:
                argv = argv[1:]
            expected = [b'/usr/local/bin/sift',b'serve',b'--host',b'0.0.0.0',b'--port',b'7380',b'--grpc-port',b'4317',b'--data-dir',b'/var/lib/sift',b'--log-level',b'off']
            if argv != expected:
                continue
            require(path.parent.stat().st_uid == EXPECTED_UID, 'Sift UID differs')
            require(sha(path.parent / 'root/usr/local/bin/sift') == BINARY_SHA, 'live Sift bytes differ')
            found.append(int(path.parent.name))
        except (FileNotFoundError, PermissionError):
            continue
    require(len(found) == 1, 'one verified Sift server is required')
    return found[0]

def process_identity(pid):
    directory = Path('/proc') / str(pid)
    fields = (directory / 'stat').read_text().rsplit(')', 1)[1].split()
    argv = [x.decode() for x in (directory / 'cmdline').read_bytes().split(b'\0') if x]
    return {'pid': pid, 'uid': directory.stat().st_uid, 'start_ticks': int(fields[19]),
            'pgid': int(fields[2]), 'sid': int(fields[3]),
            'boot_id': Path('/proc/sys/kernel/random/boot_id').read_text().strip(),
            'pid_namespace': os.readlink('/proc/self/ns/pid'),
            'argv_sha256': hashlib.sha256(canonical(argv)).hexdigest()}


def signal_owned(pid, expected, operation):
    require(process_identity(pid) == expected and expected['uid'] == EXPECTED_UID,
            'server birth identity changed; no signal')
    os.kill(pid, operation)


def ready():
    connection = http.client.HTTPConnection('127.0.0.1', 7380, timeout=1)
    try:
        connection.request('GET', '/readyz')
        answer = connection.getresponse()
        answer.read(65536)
        return answer.status == 200
    except OSError:
        return False
    finally:
        connection.close()

def control(request):
    closed(request, REQUEST_KEYS, 'faberline.sift-pilot.control-input.v1')
    binding = validate_run(read(CONTROL_ROOT / 'run-input.json'))
    require(hash_value(request['descriptor_sha256']) == binding['descriptor_sha256'], 'descriptor binding differs')
    require(request['pod_uid'] == os.environ['POD_UID'], 'Pod UID differs')
    require(request['server_container'] == 'server', 'server target differs')
    require(type(request['restart_index']) is int and request['restart_index'] in (1, 2), 'restart index differs')
    require(request['paced_seconds'] == (0 if request['restart_index'] == 1 else 900), 'restart time differs')
    require(isinstance(request['request_id'], str) and len(request['request_id']) == 32 and
            all(c in '0123456789abcdef' for c in request['request_id']), 'request ID differs')
    require(request['action'] in ('pause', 'resume_restart', 'thaw'), 'control action differs')
    state_path = CONTROL_ROOT / 'server-control-state.json'
    state = read(state_path) if state_path.exists() else {'next_index': 1, 'paused_pid': None, 'results': {}}
    previous = state['results'].get(request['request_id'])
    if previous:
        require(previous['request'] == request, 'request ID was reused')
        return previous['result']
    action = request['action']
    old = serving()
    new = old
    old_identity = process_identity(old)
    if action == 'pause':
        require(state['paused_pid'] is None and state['next_index'] == request['restart_index'], 'pause order differs')
        require(ready(), 'server was not ready before pause')
        signal_owned(old, old_identity, signal.SIGSTOP)
        state['paused_pid'] = old
        state['paused_identity'] = old_identity
        until = time.monotonic() + 10
        while time.monotonic() < until:
            if not ready():
                break
        else:
            raise ValueError('server remained ready after pause')
        is_ready = False
    elif action == 'resume_restart':
        require(state['paused_pid'] == old and state['next_index'] == request['restart_index'], 'resume order differs')
        require(state.get('paused_identity') == old_identity, 'paused server birth changed')
        signal_owned(old, old_identity, signal.SIGCONT)
        signal_owned(old, old_identity, signal.SIGTERM)
        until = time.monotonic() + 90
        while time.monotonic() < until:
            try:
                new = serving()
                if new != old and ready():
                    break
            except ValueError:
                pass
            time.sleep(.2)
        else:
            raise ValueError('server container did not become ready after restart')
        state['paused_pid'] = None
        state['next_index'] += 1
        is_ready = True
    else:
        require(state['paused_pid'] == old, 'cleanup thaw has no owned paused server')
        require(state.get('paused_identity') == old_identity, 'paused server birth changed')
        signal_owned(old, old_identity, signal.SIGCONT)
        state['paused_pid'] = None
        is_ready = ready()
    result = dict(request, schema='faberline.sift-pilot.control-result.v2', old_pid=old,
                  new_pid=new, old_identity=old_identity, new_identity=process_identity(new), gnu_binary_sha256=BINARY_SHA, uid=EXPECTED_UID, ready=is_ready, ok=True)
    state['results'][request['request_id']] = {'request': request, 'result': result}
    write(state_path, state)
    return result

class RecordingApi(Api):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.recording = False
        self.sequence = 0
        self.responses = gzip.open(ARTIFACT_ROOT / 'read-responses.jsonl.gz', 'xb', compresslevel=1)

    def request(self, method, path, value=None, latency=None):
        began = time.time()
        result = super().request(method, path, value, latency)
        if method == 'POST' and path == '/v1/metrics':
            for resource in value.get('resourceMetrics', []):
                for scope in resource.get('scopeMetrics', []):
                    for metric in scope.get('metrics', []):
                        if metric['name'].startswith('sift_pilot_health_'):
                            point = metric['gauge']['dataPoints'][0]
                            with (ARTIFACT_ROOT / 'condition-times.jsonl').open('ab') as output:
                                output.write(canonical({'name': metric['name'], 'value': point['asDouble'],
                                                        'started_at': began, 'acknowledged_at': time.time()}) + b'\n')
                                output.flush()
                                os.fsync(output.fileno())
        if self.recording:
            self.responses.write(canonical({'sequence': self.sequence, 'method': method, 'path': path,
                                            'request': value, 'response': result}) + b'\n')
            self.sequence += 1
        return result

    def seal(self):
        self.responses.close()
        with (ARTIFACT_ROOT / 'read-responses.jsonl.gz').open('rb') as source:
            os.fsync(source.fileno())

class Service:
    def __init__(self, descriptor_sha256):
        self.binding = descriptor_sha256
        self.project = os.environ['TRIAL_PROJECT']
        self.binary = Path('/work/sift')
        self.token_file = Path('/credentials/admin')
        self.endpoint = 'http://127.0.0.1:7380'
        self.paused = None
        self.restarts = []
        self.collector_files = []
        # Copy only the verified binary from the one server's process root.
        self.serving = serving
        self.ready = ready
        pid = self.serving()
        shutil.copyfile(Path('/proc') / str(pid) / 'root/usr/local/bin/sift', self.binary)
        self.binary.chmod(0o700)
        require(sha(self.binary) == BINARY_SHA, 'collector binary differs')
        info = json.loads(subprocess.check_output([str(self.binary), 'acceptance-build-info'], timeout=10))
        require(info['git_sha'] == SOURCE and info['version'] == '0.2.0' and
                info['target'] == 'x86_64-unknown-linux-gnu', 'collector build stamp differs')

    def request_control(self, action):
        index = len(self.restarts) + 1
        require(index in (1, 2), 'too many restart requests')
        request = {'schema': 'faberline.sift-pilot.restart-request.v1', 'descriptor_sha256': self.binding,
                   'pod_uid': os.environ['POD_UID'], 'server_container': 'server', 'restart_index': index,
                   'paced_seconds': 0 if index == 1 else 900, 'request_id': uuid.uuid4().hex, 'action': action}
        write(ARTIFACT_ROOT / 'control' / (str(index) + '-' + action + '-request.json'), request)
        write(CONTROL_ROOT / 'request.json', request)
        until = time.monotonic() + 150
        while time.monotonic() < until:
            ack_path = CONTROL_ROOT / 'ack.json'
            if ack_path.exists():
                ack = read(ack_path, 16384)
                if ack.get('request_id') == request['request_id']:
                    for key, value in request.items():
                        if key != 'schema':
                            require(ack.get(key) == value, 'restart ack binding differs')
                    require(ack['schema'] == 'faberline.aw.sift-pilot.restart-ack.v1' and ack['ok'] is True,
                            'restart ack failed')
                    require(ack['gnu_binary_sha256'] == BINARY_SHA and ack['uid'] == EXPECTED_UID,
                            'restart ack server identity differs')
                    expected_count = index - 1 if action == 'pause' else index
                    require(ack['container_restart_count'] == expected_count, 'container restart count differs')
                    require(ack['ready'] is (action == 'resume_restart'), 'restart readiness differs')
                    if action == 'pause':
                        require(ack['old_pid'] == ack['new_pid'], 'pause PID differs')
                    else:
                        require(self.paused and ack['old_pid'] == self.paused['old_pid'] and
                                ack['new_pid'] != ack['old_pid'], 'resume PID differs')
                    write(ARTIFACT_ROOT / 'control' / (str(index) + '-' + action + '-ack.json'), ack)
                    return ack
            time.sleep(.2)
        raise ValueError('AW restart ack did not arrive before timeout')

    def stop(self):
        require(self.paused is None, 'server is already paused')
        self.paused = self.request_control('pause')

    def start(self):
        require(self.paused is not None, 'server was not paused')
        ack = self.request_control('resume_restart')
        require(self.serving() == ack['new_pid'] and self.ready(), 'resumed server differs')
        self.restarts.append(ack)
        self.paused = None

    def collect(self, source, state, source_id, retries=2):
        env = {key: value for key, value in os.environ.items() if not key.startswith('SIFT_')}
        env['SIFT_TOKEN'] = Path('/credentials/collector').read_text().strip()
        answer = subprocess.run([str(self.binary), 'collect', '--source', str(source), '--source-id', source_id,
            '--data-dir', str(state), '--endpoint', self.endpoint, '--project', self.project,
            '--environment', 'pilot', '--format', 'json', '--max-retries', str(retries),
            '--request-timeout-secs', '2'], env=env, capture_output=True, timeout=30)
        # Collector output has counters only. No environment or token is copied.
        evidence = ARTIFACT_ROOT / ('collector-' + str(time.time_ns()) + '.json')
        write(evidence,
              {'returncode': answer.returncode, 'stdout': answer.stdout.decode(errors='replace'),
               'stderr': answer.stderr.decode(errors='replace')})
        self.collector_files.append(evidence)
        return answer

class Receiver:
    def snapshot(self):
        path = Path('/receiver/deliveries.jsonl')
        if not path.exists():
            return []
        raw = path.read_bytes()
        return [json.loads(line) for line in raw[:raw.rfind(b'\n') + 1].splitlines()]

def permission_check(api):
    evidence = {}
    writer = Api(api.url.geturl(), api.project, Path('/credentials/collector'))
    try:
        value = {'project': api.project, 'request_id': uuid.uuid4().hex, 'expected_revision': 0,
                 'value': {'request': {'version': 2, 'project': api.project,
                                      'signal': {'kind': 'metrics', 'expression': 'sum(sift_permission_check)'}}}}
        try:
            writer.request('PUT', '/api/v1/saved-queries/collector-forbidden', value)
        except ValueError as error:
            require('HTTP 403' in str(error), 'collector management refusal differs')
            evidence['collector_manage_put_403'] = {'method': 'PUT', 'path': '/api/v1/saved-queries/collector-forbidden', 'http_status': 403}
        else:
            raise ValueError('collector can manage project state')
    finally:
        writer.close()
    other = Api(api.url.geturl(), api.project + '-other', api.token_file)
    try:
        try:
            records(other, 'error-groups')
        except ValueError as error:
            require('HTTP 403' in str(error), 'cross-project refusal differs')
            evidence['cross_project_get_403'] = {'method': 'GET', 'path': '/api/v1/error-groups', 'http_status': 403}
        else:
            raise ValueError('cross-project read succeeded')
    finally:
        other.close()
    write(ARTIFACT_ROOT / 'permissions.json', evidence)

def run(value, output):
    validate_run(value)
    binding = value['descriptor_sha256']
    require(not ARTIFACT_ROOT.exists(), 'artifact root must be new')
    ARTIFACT_ROOT.mkdir(mode=0o700)
    api = None
    run_id = uuid.uuid4().hex
    began = time.time()
    try:
        service = Service(binding)
        api = RecordingApi(service.endpoint, service.project, service.token_file)
        receiver = Receiver()
        permission_check(api)
        write(ARTIFACT_ROOT / 'plan.json', {'descriptor_sha256': binding, 'run_id': run_id,
            'source_commit': SOURCE, 'main_image_digest': value['main_image_digest'],
            'driver_source_commit': value['driver_source_commit'], 'driver_manifest_sha256': value['driver_manifest_sha256'],
            'gnu_binary_sha256': BINARY_SHA, 'project': service.project,
            'pod_uid': os.environ['POD_UID'], 'namespace': os.environ['POD_NAMESPACE'],
            'node': os.environ['NODE_NAME'], 'load_seconds': 1800, 'items_per_second': 100,
            'environment': 'kind', 'production_accepted': False})
        original_collected = pilot_workflow.collected
        checkpoint = [0]
        def capture_native(api, source_id, expected):
            answer = original_collected(api, source_id, expected)
            write(ARTIFACT_ROOT / 'native-checkpoints' / (f'{checkpoint[0]:02d}.json'),
                  {'source_id': source_id, 'expected_raw': list(expected), 'records': answer})
            checkpoint[0] += 1
            return answer
        pilot_workflow.collected = capture_native
        context = setup(api, service, receiver, ARTIFACT_ROOT, run_id)
        first = restart(api, service, receiver, context)
        original_readback = run_pilot.readback
        def capture_readback(*args, **kwargs):
            api.recording = True
            try:
                return original_readback(*args, **kwargs)
            finally:
                api.recording = False
        run_pilot.readback = capture_readback
        result = run_pilot.stream(api, service, receiver, context, ARTIFACT_ROOT, run_id, 1800, 100)
        api.seal()
        native = capture_native(api, context['source_id'], context['expected'])
        write(ARTIFACT_ROOT / 'native-records.json', {'source_id': context['source_id'],
            'expected_raw': context['expected'], 'records': native})
        write(ARTIFACT_ROOT / 'control-state.json', {name: records(api, name)
            for name in ('error-groups', 'alert-rules', 'alerts', 'saved-queries')})
        write(ARTIFACT_ROOT / 'deliveries.json', receiver.snapshot())
        write(ARTIFACT_ROOT / 'scenario.json', {'initial_restart': first, 'mid_restart': result['restart'],
            'expected_saved_query': context['saved'], 'expected_rule': context['rule'],
            'expected_mute_until': context['mute_until'], 'expected_group_id': context['group_id']})
        require(len(service.restarts) == 2 and len(native) == 5, 'scenario totals differ')
        for name, limit in (('logs', 2), ('metrics', 2), ('traces', 1)):
            require(result['query_p95_seconds'][name] <= limit, 'query latency limit exceeded')
        result.update({'schema': 'sift.kind-pilot-result/v2', 'descriptor_sha256': binding,
            'source_commit': SOURCE, 'main_image_digest': value['main_image_digest'],
            'driver_source_commit': value['driver_source_commit'], 'driver_manifest_sha256': value['driver_manifest_sha256'],
            'gnu_binary_sha256': BINARY_SHA, 'environment': 'kind',
            'production_accepted': False, 'rated_items_per_second': None, 'container_restarts': service.restarts,
            'native_logs_verified': len(native), 'wall_seconds': time.time() - began,
            'query_latency_scope': 'localhost inside the kind Pod',
            'storage_scope': 'emptyDir; container restart persistence only'})
        write(ARTIFACT_ROOT / 'scenario-result.json', result)
        files = []
        # Only synthetic inputs and read evidence leave the Pod. Never collector WAL or private context.
        fixed = ('plan.json', 'permissions.json', 'source.jsonl', 'verified.jsonl', 'read-responses.jsonl.gz',
                 'native-records.json', 'control-state.json', 'deliveries.json', 'scenario.json',
                 'scenario-result.json', 'condition-times.jsonl', 'readback.sqlite')
        paths = [ARTIFACT_ROOT / name for name in fixed]
        paths += [ARTIFACT_ROOT / 'inputs' / f'{second:06d}.json' for second in range(1800)]
        paths += [ARTIFACT_ROOT / 'native-checkpoints' / f'{index:02d}.json' for index in range(checkpoint[0])]
        paths += [ARTIFACT_ROOT / 'control' / f'{index}-{action}-{kind}.json' for index in (1, 2)
                  for action in ('pause', 'resume_restart') for kind in ('request', 'ack')]
        paths += service.collector_files
        require(checkpoint[0] == 6 and len(service.collector_files) == 6, 'explicit scenario evidence totals differ')
        for path in sorted(paths):
            require(path.is_file() and not path.is_symlink(), 'declared scenario evidence is not a regular file')
            files.append({'relative_path': str(path.relative_to(ARTIFACT_ROOT)),
                          'sha256': sha(path), 'bytes': path.stat().st_size})
        packed = ARTIFACT_ROOT / 'evidence.tar.gz'
        pack_evidence(ARTIFACT_ROOT, files, binding, value['main_image_digest'], 180000, packed)
        write(output, {'schema': 'faberline.aw.sift-pilot.run-output.v2', 'phase': 'load',
                       'descriptor_sha256': binding, 'source_commit': SOURCE,
                       'main_image_digest': value['main_image_digest'], 'production_accepted': False,
                       'driver_source_commit': value['driver_source_commit'],
                       'driver_manifest_sha256': value['driver_manifest_sha256'], 'sent_items': 180000, 'artifacts': [{'relative_path': packed.name, 'sha256': sha(packed),
                                                          'bytes': packed.stat().st_size}]})
    except BaseException as error:
        write(ARTIFACT_ROOT / 'failure.json', {'result': 'failed', 'production_accepted': False,
                                             'error_type': type(error).__name__})
        raise
    finally:
        if api:
            api.responses.close()
            api.close()

def validate_run(value):
    closed(value, {'schema', 'phase', 'descriptor_sha256', 'paced_seconds', 'items_per_second',
                   'load_seconds', 'expected_items', 'paths', 'source_commit', 'main_image_digest',
                   'pod_uid', 'restart_seconds', 'driver_source_commit', 'driver_manifest_sha256'}, 'faberline.aw.sift-pilot.run-input.v2')
    binding = hash_value(value['descriptor_sha256'])
    require(value['phase'] == 'load' and value['paced_seconds'] == 0 and value['items_per_second'] == 100 and
            value['load_seconds'] == 1800 and value['expected_items'] == 180000 and
            value['source_commit'] == SOURCE and value['pod_uid'] == os.environ['POD_UID'] and
            value['main_image_digest'] == 'sha256:' + IMAGE_INDEX and
            value['restart_seconds'] == [0, 900], 'load limits differ')
    require(value['paths'] == {'run_input': '/work/control/run-input.json', 'run_result': '/work/control/run-result.json',
        'request': '/work/control/request.json', 'ack': '/work/control/ack.json',
        'control_input': '/work/control/control-input.json', 'control_result': '/work/control/control-result.json',
        'artifact_root': '/work/artifacts/'}, 'load paths differ')
    validate_driver(value['driver_source_commit'], value['driver_manifest_sha256'])
    return value



def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--phase', choices=('render', 'run', 'control'), required=True)
    parser.add_argument('--input', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    options = parser.parse_args()
    value = read(options.input, 16384)
    if options.phase == 'render':
        require(not options.output.exists(), 'render output must be new')
        write(options.output, render(value))
    elif options.phase == 'run':
        require(options.input == CONTROL_ROOT / 'run-input.json' and options.output == CONTROL_ROOT / 'run-result.json',
                'runner I/O paths differ')
        run(value, options.output)
    else:
        require(options.input == CONTROL_ROOT / 'control-input.json' and options.output == CONTROL_ROOT / 'control-result.json',
                'control I/O paths differ')
        CONTROL_ROOT.mkdir(mode=0o700, exist_ok=True)
        with (CONTROL_ROOT / 'server-control.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            write(options.output, control(value))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        # Credentials stay in mounted files. No exception value is emitted.
        print(json.dumps({'schema': 'sift.kind-app-failure/v1', 'error_type': type(error).__name__,
                          'production_accepted': False}), file=sys.stderr)
        raise SystemExit(1)
