"""Offline controls for the tracked kind adapter. These never accept a live pilot."""
import base64
import copy
import gzip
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
    return {'schema': 'faberline.aw.sift-pilot.run-input.v2', 'phase': 'load',
        'descriptor_sha256': '1' * 64, 'paced_seconds': 0, 'items_per_second': 100,
        'load_seconds': 1800, 'expected_items': 180000, 'paths': app.RUN_PATHS,
        'source_commit': evidence.SOURCE, 'main_image_digest': 'sha256:' + evidence.IMAGE_INDEX,
        'pod_uid': 'pod-one', 'restart_seconds': [0, 900], 'driver_source_commit': '2' * 40,
        'driver_manifest_sha256': '3' * 64}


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
        with patch.dict(app.os.environ, {'POD_UID': 'pod-one'}), patch.object(app, 'validate_driver') as driver:
            self.assertEqual(app.validate_run(run_request()), run_request())
            for field, value in [('items_per_second', 10), ('load_seconds', 3),
                                 ('expected_items', 300), ('restart_seconds', [0, 1]),
                                 ('pod_uid', 'another-pod'), ('source_commit', '4' * 40)]:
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
