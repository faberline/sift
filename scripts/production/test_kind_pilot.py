"""Offline controls for the tracked kind adapter. These never accept a live pilot."""
import base64
import copy
import gzip
import hashlib
import io
import json
import sqlite3
import tempfile
import tarfile
import unittest
from pathlib import Path
from unittest.mock import patch
import kind_pilot as app
import kind_pilot_evidence as evidence
from load_data import digest, encoded
from run_pilot import input_block
from test_pilot import ReadbackApi


def render_request():
    return {'schema': 'faberline.aw.sift-pilot.render-input.v2', 'phase': 'render',
        'descriptor_sha256': '1' * 64, 'source_commit': evidence.SOURCE,
        'driver_source_commit': '2' * 40, 'namespace': 'sift-kind-test', 'task_id': 'kind-test',
        'main_image': 'local/sift:a605-amd64', 'auxiliary_image': 'local/sift-runner:864',
        'resources': {'bundle_config_map': 'pilot-bundle', 'resource_quota': 'pilot-quota',
            'network_policy': 'pilot-deny-all', 'pod': 'sift-trial'},
        'private_inputs': [{'secret_name': 'trial-credentials', 'secret_type': 'Opaque',
            'keys': ['admin', 'collector', 'token', 'registry', 'public_ca', 'leaf', 'key', 'webhook_token']}]}


def run_request():
    return {'schema': 'faberline.aw.sift-pilot.run-input.v3', 'phase': 'load',
        'descriptor_sha256': '1' * 64, 'paced_seconds': 0, 'items_per_second': 100,
        'load_seconds': 1800, 'expected_items': 180000, 'paths': app.RUN_PATHS,
        'source_commit': evidence.SOURCE, 'main_image_digest': 'sha256:' + evidence.IMAGE_INDEX,
        'pod_uid': 'pod-one', 'restart_seconds': [0, 900], 'driver_source_commit': '2' * 40,
        'driver_manifest_sha256': '3' * 64, 'native_jobs': native_binding()}


def native_binding(policy_sha='4' * 64):
    return {'schema': 'aw.kind.native-jobs/v1', 'attempt_id': 'attempt-one',
        'runner_handle_id': 'runner-one', 'mailbox_path': str(app.NATIVE_ROOT),
        'policy_path': str(app.NATIVE_ROOT / 'policy.json'), 'policy_sha256': policy_sha,
        'max_invocations': 7}


def native_request():
    return {'schema': 'aw.kind.native-job-request/v1', 'attempt_id': 'attempt-one',
        'descriptor_sha256': '1' * 64, 'pod_uid': 'pod-one', 'runner_handle_id': 'runner-one',
        'request_id': '5' * 32, 'sequence': 1, 'operation': 'build-info',
        'argv': ['/work/sift', 'acceptance-build-info'], 'executable_path': '/work/sift',
        'executable_sha256': evidence.BINARY_SHA, 'cwd': str(app.ARTIFACT_ROOT),
        'credential_file_refs': {}, 'requested_timeout_ms': 10000,
        'stdout_max_bytes': 65536, 'stderr_max_bytes': 65536,
        'driver_manifest_sha256': '3' * 64, 'runtime_image_digest': 'sha256:' + evidence.IMAGE_INDEX}


def native_answer(request, returncode=0, stdout=b'build-info', stderr=b''):
    value = {key: request[key] for key in ('attempt_id', 'descriptor_sha256', 'pod_uid',
        'runner_handle_id', 'request_id', 'sequence', 'driver_manifest_sha256', 'runtime_image_digest')}
    value.update({'schema': 'aw.kind.native-job-ack/v1',
        'request_sha256': hashlib.sha256(evidence.canonical(request)).hexdigest(),
        'policy_sha256': '4' * 64, 'grant_id': 'grant-one', 'host_kubectl_handle_id': 'host-one',
        'guest_launcher_handle_id': 'guest-one', 'child_handle_id': 'child-one',
        'child_birth': {'pid': 20, 'ppid': 19, 'uid': 65532, 'pgid': 19, 'sid': 19,
                        'pid_namespace_inode': 123, 'start_ticks': 42},
        'snapshot': {'snapshot_id': 'snapshot-one', 'worker_fd': 4, 'child_fd': 4,
                     'dev': 0, 'ino': 22, 'bytes': 1024, 'sha256': evidence.BINARY_SHA, 'seals': 15},
        'transport_status': 'completed', 'reason_code': None, 'exec_transition': 'sealed_fd_exec',
        'exec_errno': None, 'actual_wait_status': returncode << 8, 'child_returncode': returncode,
        'host_wait_returncode': 0})
    for prefix, raw in [('stdout', stdout), ('stderr', stderr)]:
        value.update({prefix + '_b64': base64.b64encode(raw).decode(), prefix + '_bytes': len(raw),
                      prefix + '_sha256': hashlib.sha256(raw).hexdigest()})
    return value


class Contract(unittest.TestCase):
    def test_render_keeps_closed_resources_and_separate_source_provenance(self):
        value = app.render(render_request())
        self.assertEqual(value['source_commit'], evidence.SOURCE)
        self.assertEqual(value['driver_source_commit'], '2' * 40)
        self.assertEqual({x['kind'] for x in value['resources']},
            {'Namespace', 'ConfigMap', 'ResourceQuota', 'NetworkPolicy', 'Pod'})
        pod = next(x for x in value['resources'] if x['kind'] == 'Pod')
        self.assertFalse(pod['spec']['automountServiceAccountToken'])
        self.assertEqual({x['name'] for x in pod['spec']['containers']},
            {'server', 'receiver', 'control-helper'})
        self.assertTrue(all(x['imagePullPolicy'] == 'Never' for x in pod['spec']['containers']))
        config = next(x for x in value['resources'] if x['kind'] == 'ConfigMap')
        raw = base64.b64decode(config['binaryData']['driver-manifest'])
        manifest = evidence.decode(raw)
        self.assertEqual(manifest['runtime_source_commit'], evidence.SOURCE)
        self.assertEqual(manifest['driver_source_commit'], '2' * 40)
        paths = {x['relative_path'] for x in manifest['files']}
        self.assertIn('scripts/production/kind_pilot.py', paths)
        self.assertIn('scripts/production/kind_pilot_evidence.py', paths)
        self.assertIn('scripts/release/make-gke-release-receipt.py', paths)
        self.assertFalse(any('target/' in x or '/private/tmp' in x for x in paths))

    def test_render_refuses_unknown_fields_schema_runtime_source_and_remote_images(self):
        for field, value in [('schema', 'unknown'), ('source_commit', '4' * 40),
                             ('namespace', '../foreign'), ('main_image', 'remote/app:latest')]:
            with self.subTest(field=field):
                request = render_request(); request[field] = value
                with self.assertRaises(ValueError): app.render(request)
        request = render_request(); request['unknown'] = True
        with self.assertRaises(ValueError): app.render(request)

    def test_run_never_accepts_a_shorter_or_changed_workload(self):
        with patch.dict(app.os.environ, {'POD_UID': 'pod-one'}), patch.object(app, 'validate_driver'), \
             patch.object(app, 'validate_native'):
            self.assertEqual(app.validate_run(run_request()), run_request())
            for field, value in [('items_per_second', 10), ('load_seconds', 3),
                                 ('expected_items', 300), ('restart_seconds', [0, 1]),
                                 ('pod_uid', 'another-pod'), ('source_commit', '4' * 40),
                                 ('paced_seconds', False), ('restart_seconds', [False, 900]),
                                 ('schema', 'faberline.aw.sift-pilot.run-input.v2')]:
                with self.subTest(field=field):
                    request = run_request(); request[field] = value
                    with self.assertRaises(ValueError): app.validate_run(request)

    def test_readiness_checks_status_handles_outages_and_closes_the_connection(self):
        for status in (200, 503):
            with self.subTest(status=status), patch.object(app.http.client, 'HTTPConnection') as factory:
                connection = factory.return_value
                connection.getresponse.return_value.status = status
                self.assertEqual(app.ready(), status == 200)
                connection.request.assert_called_once_with('GET', '/readyz')
                connection.getresponse.return_value.read.assert_called_once_with(65536)
                connection.close.assert_called_once()
        with patch.object(app.http.client, 'HTTPConnection') as factory:
            factory.return_value.request.side_effect = OSError('unavailable')
            self.assertFalse(app.ready())
            factory.return_value.close.assert_called_once()

    def test_export_index_refuses_unknown_fields_extra_files_and_changed_hashes(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp); root.chmod(0o700)
            archive = root / 'evidence.tar.gz'; archive.write_bytes(b'example-only')
            entry = {'relative_path': archive.name, 'bytes': archive.stat().st_size, 'sha256': evidence.sha(archive)}
            index = {'schema': 'faberline.aw.sift-pilot.artifact-index.v2', 'descriptor_sha256': '1' * 64,
                'source_commit': evidence.SOURCE, 'main_image_digest': 'sha256:' + evidence.IMAGE_INDEX,
                'driver_source_commit': '2' * 40, 'driver_manifest_sha256': '3' * 64, 'files': [entry]}
            value = dict(index, artifact_dir=str(root)); value.pop('files')
            path = root / 'artifact-index.json'
            evidence.write(path, index); value['artifact_index_sha256'] = evidence.sha(path)
            self.assertEqual(set(evidence.artifacts(value)[1]), {'evidence.tar.gz'})
            for fault in ('unknown', 'extra', 'hash', 'size'):
                altered = copy.deepcopy(index)
                if fault == 'unknown': altered['accepted'] = True
                elif fault == 'extra': altered['files'].append(copy.deepcopy(entry))
                elif fault == 'hash': altered['files'][0]['sha256'] = '4' * 64
                else: altered['files'][0]['bytes'] = False
                evidence.write(path, altered); value['artifact_index_sha256'] = evidence.sha(path)
                with self.subTest(fault=fault), self.assertRaises(ValueError): evidence.artifacts(value)

    def test_duplicate_json_keys_are_refused(self):
        with self.assertRaisesRegex(ValueError, 'duplicate'):
            evidence.decode(b'{"phase":"run","phase":"passed"}')

    def test_out_of_order_control_cannot_signal_the_server(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            evidence.write(root / 'run-input.json', run_request())
            evidence.write(root / 'server-control-state.json', {'next_index': 2, 'paused_pid': None, 'results': {}})
            request = {'schema': 'faberline.sift-pilot.control-input.v1', 'descriptor_sha256': '1' * 64,
                'pod_uid': 'pod-one', 'server_container': 'server', 'restart_index': 1,
                'paced_seconds': 0, 'request_id': '5' * 32, 'action': 'pause'}
            with patch.object(app, 'CONTROL_ROOT', root), patch.object(app, 'validate_run', side_effect=lambda x: x), \
                 patch.dict(app.os.environ, {'POD_UID': 'pod-one'}), patch.object(app, 'serving', return_value=123), \
                 patch.object(app, 'process_identity', return_value={'pid': 123, 'uid': 65532}), \
                 patch.object(app.os, 'kill') as signal_server:
                with self.assertRaisesRegex(ValueError, 'pause order'): app.control(request)
                signal_server.assert_not_called()


    def test_a_reused_pid_or_changed_uid_cannot_receive_a_signal(self):
        expected = {'pid': 123, 'uid': 65532, 'start_ticks': 10}
        for observed in ({'pid': 123, 'uid': 65532, 'start_ticks': 11}, {'pid': 123, 'uid': 0, 'start_ticks': 10}):
            with self.subTest(observed=observed), patch.object(app, 'process_identity', return_value=observed), patch.object(app.os, 'kill') as send:
                with self.assertRaisesRegex(ValueError, 'birth identity changed'):
                    app.signal_owned(123, expected, app.signal.SIGTERM)
                send.assert_not_called()


class NativeMailbox(unittest.TestCase):
    def test_completed_build_info_and_collector_return_actual_outputs_and_codes(self):
        for operation, code in [('build-info', 0), ('collector', 0), ('collector', 1)]:
            with self.subTest(operation=operation, code=code):
                request = native_request(); request['operation'] = operation
                ack = native_answer(request, code, b'counter', b'outage' if code else b'')
                answer = app.native_ack(ack, request, '4' * 64)
                self.assertEqual(answer.returncode, code)
                self.assertEqual(answer.stdout, b'counter')
                self.assertEqual(answer.stderr, b'outage' if code else b'')

    def test_failed_transport_keeps_real_child_zero_from_becoming_success(self):
        for reason in sorted(app.NATIVE_FAILURES):
            ack = native_answer(native_request())
            ack.update(transport_status='failed', reason_code=reason)
            with self.subTest(reason=reason), self.assertRaisesRegex(ValueError, 'transport failed'):
                app.native_ack(ack, native_request(), '4' * 64)
        ack = native_answer(native_request())
        ack.update(transport_status='failed', reason_code='host_wait_missing', host_wait_returncode=None)
        with self.assertRaises(ValueError): app.native_ack(ack, native_request(), '4' * 64)
        ack.update(grant_id=None, host_kubectl_handle_id=None, guest_launcher_handle_id=None,
                   child_handle_id=None, child_birth=None, snapshot=None, exec_transition='not_released',
                   actual_wait_status=None, child_returncode=None)
        with self.assertRaises(ValueError): app.native_ack(ack, native_request(), '4' * 64)

    def test_ack_refuses_changed_binding_unknown_fields_missing_wait_and_fake_birth(self):
        mutations = [('schema', 'unknown'), ('request_id', '6' * 32), ('sequence', True),
            ('request_sha256', '0' * 64), ('policy_sha256', '0' * 64), ('pod_uid', 'other'),
            ('runtime_image_digest', 'sha256:' + '0' * 64), ('runner_handle_id', 'other'),
            ('driver_manifest_sha256', '0' * 64), ('unknown', True), ('grant_id', None),
            ('actual_wait_status', None), ('actual_wait_status', False), ('actual_wait_status', 256),
            ('child_returncode', True), ('host_wait_returncode', None), ('host_wait_returncode', False),
            ('host_wait_returncode', 1), ('exec_transition', 'unknown'), ('exec_errno', 2),
            ('child_birth', None), ('snapshot', None)]
        for field, changed in mutations:
            ack = native_answer(native_request()); ack[field] = changed
            with self.subTest(field=field, changed=changed), self.assertRaises(ValueError):
                app.native_ack(ack, native_request(), '4' * 64)
        for section, field, changed in [('child_birth', 'uid', 0), ('child_birth', 'pid', True),
            ('child_birth', 'extra', 0), ('snapshot', 'seals', 7), ('snapshot', 'seals', True),
            ('snapshot', 'sha256', '0' * 64), ('snapshot', 'bytes', 0), ('snapshot', 'extra', 0)]:
            ack = native_answer(native_request()); ack[section][field] = changed
            with self.subTest(section=section, field=field), self.assertRaises(ValueError):
                app.native_ack(ack, native_request(), '4' * 64)

    def test_ack_streams_refuse_bad_base64_counts_hashes_and_overflow(self):
        for field, changed in [('stdout_b64', '?'), ('stdout_b64', 'aA==\n'),
                              ('stdout_bytes', True), ('stdout_bytes', 0),
                              ('stdout_sha256', '0' * 64), ('stderr_bytes', 65537)]:
            ack = native_answer(native_request()); ack[field] = changed
            with self.subTest(field=field), self.assertRaises(ValueError):
                app.native_ack(ack, native_request(), '4' * 64)
        ack = native_answer(native_request(), stdout=b'x' * 65537)
        with self.assertRaises(ValueError): app.native_ack(ack, native_request(), '4' * 64)
        ack = native_answer(native_request(), stdout=b'', stderr=b'')
        self.assertEqual(app.native_ack(ack, native_request(), '4' * 64).stdout, b'')

    def test_policy_uses_exact_bytes_fixed_paths_and_actual_integer_cap(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(app, 'NATIVE_ROOT', Path(temp)):
            root = Path(temp); policy = root / 'policy.json'
            policy.write_bytes(b'{"max_invocations":7}\n')
            binding = native_binding(evidence.sha(policy))
            self.assertEqual(app.validate_native(binding), binding)
            for field, changed in [('schema', 'unknown'), ('max_invocations', True),
                ('max_invocations', 33), ('max_invocations', 8), ('mailbox_path', '../foreign'),
                ('policy_path', str(root / 'other.json')), ('policy_sha256', '0' * 64), ('extra', 0)]:
                bad = copy.deepcopy(binding); bad[field] = changed
                with self.subTest(field=field), self.assertRaises(ValueError): app.validate_native(bad)
            policy.write_bytes(b'{"max_invocations":7,"max_invocations":7}\n')
            binding['policy_sha256'] = evidence.sha(policy)
            with self.assertRaisesRegex(ValueError, 'duplicate'): app.validate_native(binding)
            policy.unlink(); policy.symlink_to(root / 'missing')
            with self.assertRaises(ValueError): app.validate_native(binding)

    def test_mailbox_publishes_atomic_requests_in_sequence_without_native_launches(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(app, 'NATIVE_ROOT', Path(temp)), \
             patch.object(app.subprocess, 'Popen') as launch:
            root = Path(temp); policy = root / 'policy.json'
            policy.write_bytes(b'{"max_invocations":7}\n')
            value = run_request(); value['native_jobs'] = native_binding(evidence.sha(policy))
            original_write = app.write
            def respond(path, request):
                original_write(path, request)
                self.assertRegex(path.name, r'^[0-9]{2}-[0-9a-f]{32}-request\.json$')
                self.assertEqual(set(request), set(native_request()))
                ack = native_answer(request, 1 if request['operation'] == 'collector' else 0)
                ack['policy_sha256'] = evidence.sha(policy)
                original_write(path.with_name(path.name.replace('-request.json', '-ack.json')), ack)
            with patch.object(app, 'write', side_effect=respond):
                client = app.NativeJobs(value)
                self.assertEqual(client.invoke('build-info', ['/work/sift', 'acceptance-build-info'], {}).returncode, 0)
                self.assertEqual(client.invoke('collector', ['/work/sift', 'collect'],
                    {'SIFT_TOKEN': '/credentials/collector'}).returncode, 1)
                self.assertEqual(client.sequence, 2)
                self.assertEqual(client.last_ack['sequence'], 2)
                self.assertEqual(len(list(root.glob('*-request.json'))), 2)
                client.sequence = 7
                with self.assertRaisesRegex(ValueError, 'cap'): client.invoke('build-info', ['/work/sift'], {})
                client.sequence = 0
                with self.assertRaisesRegex(ValueError, 'already'): client.invoke('build-info', ['/work/sift'], {})
            launch.assert_not_called()

    def test_mailbox_refuses_wrong_filename_binding_and_has_a_bounded_wait(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(app, 'NATIVE_ROOT', Path(temp)):
            root = Path(temp); policy = root / 'policy.json'; policy.write_bytes(b'{"max_invocations":7}')
            value = run_request(); value['native_jobs'] = native_binding(evidence.sha(policy))
            original_write = app.write
            def wrong_reply(path, request):
                original_write(path, request)
                ack = native_answer(request); ack['request_id'] = '0' * 32
                ack['policy_sha256'] = evidence.sha(policy)
                original_write(path.with_name(path.name.replace('-request.json', '-ack.json')), ack)
            with patch.object(app, 'write', side_effect=wrong_reply):
                with self.assertRaisesRegex(ValueError, 'binding'):
                    app.NativeJobs(value).invoke('build-info', ['/work/sift'], {})
            client = app.NativeJobs(value); client.sequence = 1
            with patch.object(app.time, 'monotonic', side_effect=[0, 21]):
                with self.assertRaisesRegex(ValueError, 'timeout'): client.invoke('build-info', ['/work/sift'], {})

    def test_native_json_refuses_duplicate_keys_symlinks_and_oversized_files(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / 'reply.json'
            path.write_bytes(b'{"sequence":1,"sequence":1}')
            with self.assertRaisesRegex(ValueError, 'duplicate'): app.native_json(path, 256)
            path.write_bytes(b' ' * 257)
            with self.assertRaisesRegex(ValueError, 'limit'): app.native_json(path, 256)
            link = Path(temp) / 'link'; link.symlink_to(path)
            with self.assertRaises(OSError): app.native_json(link, 256)


class Archive(unittest.TestCase):
    def test_round_trip_hashes_every_declared_member(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp); source = root / 'source'; source.mkdir()
            evidence.write(source / 'plan.json', {'source': evidence.SOURCE})
            path = source / 'plan.json'
            files = [{'relative_path': 'plan.json', 'bytes': path.stat().st_size, 'sha256': evidence.sha(path)}]
            archive = root / 'evidence.tar.gz'
            evidence.pack_evidence(source, files, '1' * 64, 'sha256:' + evidence.IMAGE_INDEX, 180000, archive)
            found = evidence.unpack_evidence(archive, root / 'out', '1' * 64, 'sha256:' + evidence.IMAGE_INDEX, 180000)
            self.assertEqual(evidence.read(found['plan.json']), {'source': evidence.SOURCE})

    def test_traversal_special_members_and_extra_end_data_are_refused(self):
        for fault in ('traversal', 'symlink', 'extra', 'hash'):
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as temp:
                root = Path(temp); archive = root / 'evidence.tar.gz'
                body = b'{}'
                name = '../outside' if fault == 'traversal' else 'plan.json'
                import hashlib
                manifest = {'schema': 'faberline.sift-pilot.evidence-manifest.v1',
                    'descriptor_sha256': '1' * 64, 'source_commit': evidence.SOURCE,
                    'main_image_digest': 'sha256:' + evidence.IMAGE_INDEX,
                    'files': [{'relative_path': name, 'bytes': len(body),
                               'sha256': '0' * 64 if fault == 'hash' else hashlib.sha256(body).hexdigest()}]}
                with tarfile.open(archive, 'w:gz', format=tarfile.USTAR_FORMAT) as tar:
                    raw = encoded(manifest); entry = tarfile.TarInfo('manifest.json'); entry.size = len(raw)
                    tar.addfile(entry, io.BytesIO(raw))
                    entry = tarfile.TarInfo(name)
                    if fault == 'symlink':
                        entry.type = tarfile.SYMTYPE; entry.linkname = '/etc/passwd'; tar.addfile(entry)
                    else:
                        entry.size = len(body); tar.addfile(entry, io.BytesIO(body))
                if fault == 'extra':
                    with archive.open('ab') as output: output.write(gzip.compress(b'not-tar-padding'))
                with self.assertRaises(ValueError):
                    evidence.unpack_evidence(archive, root / 'out', '1' * 64, 'sha256:' + evidence.IMAGE_INDEX, 180000)


class RawReadback(unittest.TestCase):
    def fixture(self, root, fault=None):
        block = input_block('a' * 32, 0, 1800000000000000000, 100, 'pilot-project')
        api = ReadbackApi([block]); files = {}
        path = root / 'input.json'; evidence.write(path, block); files['inputs/000000.json'] = path
        path = root / 'verified.jsonl'; path.write_bytes(encoded({'second': 0, 'offered': 100,
            'acknowledged': 100, 'input_sha256': digest(evidence.read(files['inputs/000000.json']))}) + b'\n'); files['verified.jsonl'] = path
        if fault == 'missing': api.rows['logs'].pop()
        elif fault == 'duplicate': api.rows['logs'].append(copy.deepcopy(api.rows['logs'][0]))
        elif fault == 'histogram': next(x for x in api.rows['metrics'] if 'histogram' in x)['histogram']['count'] += 1
        rows = [{'method': 'POST', 'path': '/api/v1/query', 'request': {'signal': {'kind': 'logs'}},
                 'response': {'data': {'records': api.rows['logs']}}}]
        metric_series = []
        for record in api.rows['metrics']:
            metric_series.append(dict(record, points=[record]))
        rows.append({'method': 'POST', 'path': '/api/v1/query', 'request': {'signal': {'kind': 'metrics'}},
                     'response': {'data': {'series': metric_series}}})
        for trace in {x['trace_id'] for x in api.rows['traces']}:
            rows.append({'method': 'GET', 'path': '/api/v1/traces/' + trace, 'request': None,
                'response': {'spans': [x for x in api.rows['traces'] if x['trace_id'] == trace]}})
        if fault == 'partial': rows[0]['response']['partial'] = True
        path = root / 'readback.sqlite'
        database = sqlite3.connect(path)
        database.execute('CREATE TABLE expected(signal TEXT,identity TEXT,seen INTEGER,event_id TEXT)')
        from pilot_readback import identity
        for signal, records in api.rows.items():
            for record in records:
                event_id = record['event_id']
                if fault == 'database_identity' and signal == 'logs': event_id += '-changed'
                database.execute('INSERT INTO expected VALUES(?,?,?,?)',
                                 (signal, identity(record, signal), 1, event_id))
        database.commit(); database.close(); files['readback.sqlite'] = path
        path = root / 'responses.gz'
        with gzip.open(path, 'wb') as output:
            for sequence, row in enumerate(rows):
                raw = encoded(dict(row, sequence=sequence))
                if fault == 'duplicate_json' and sequence == 0: raw = b'{"sequence":99,' + raw[1:]
                output.write(raw + b'\n')
        files['read-responses.jsonl.gz'] = path
        return files, {'run_id': 'a' * 32, 'project': 'pilot-project'}

    def test_every_raw_log_metric_histogram_and_span_is_checked(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp); files, plan = self.fixture(root)
            self.assertEqual(evidence.complete(root, files, plan, seconds=1, rate=100), 100)

    def test_missing_duplicate_changed_and_partial_raw_data_cannot_pass(self):
        for fault in ('missing', 'duplicate', 'histogram', 'partial', 'database_identity', 'duplicate_json'):
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as temp:
                root = Path(temp); files, plan = self.fixture(root, fault)
                with self.assertRaises(ValueError): evidence.complete(root, files, plan, seconds=1, rate=100)


if __name__ == '__main__':
    unittest.main()
