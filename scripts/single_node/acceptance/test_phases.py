"""Tests for the phases of the single-node acceptance. Standard library only."""
import contextlib, io, json, os, re, subprocess, sys, tempfile, time, unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'production'))
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import cost_guard  # noqa: E402
import phases  # noqa: E402

INPUTS = Path(__file__).resolve().parents[2] / 'production' / 'cost-inputs.single-node.json'
WORKFLOW = Path(__file__).resolve().parents[3] / '.github' / 'workflows' / 'sift-single-node-acceptance.yml'
CI = Path(__file__).resolve().parents[3] / '.github' / 'workflows' / 'ci.yml'
COST_PAGE = Path(__file__).resolve().parents[3] / 'docs' / 'operations' / 'single-node-acceptance-cost.md'
TIMESTAMP = re.compile(r'^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$')
SUMMARY = {'pods': [{'podRef': {'name': 'sift-all-0', 'namespace': 'ns'},
                     'cpu': {'usageCoreNanoSeconds': 5_000_000_000},
                     'memory': {'rssBytes': 700},
                     'volume': [{'name': 'x', 'usedBytes': 1},
                                {'name': 'data', 'pvcRef': {'name': 'data-sift-all-0'},
                                 'usedBytes': 4096}]}]}
NOW = 10 * 86400 * 10**9


def first_time(value):
    if isinstance(value, dict):
        for key in ('timeUnixNano', 'startTimeUnixNano'):
            if key in value:
                return int(value[key])
        value = list(value.values())
    for item in value if isinstance(value, list) else []:
        found = first_time(item)
        if found is not None:
            return found
    return None


class FakeApi:
    def __init__(self, accept_old=False, old_rows=None, fail_verify=False):
        self.accept_old, self.old_rows, self.fail_verify = accept_old, old_rows or [], fail_verify
        self.sent = []

    def send(self, batch):
        self.sent.append(batch)
        if first_time(batch[2]) < NOW - 86400 * 10**9 and not self.accept_old:
            raise ValueError('OTLP partial success is not an acknowledgement of the whole batch')
        return batch[1]

    def query(self, signal, start, end, name=None, run=None):
        return self.old_rows

    def verify(self, block, run):
        if self.fail_verify:
            raise ValueError('lost')
        return {}


class FakeLogApi:
    """Answers each query with the same records; the phase filters them itself."""

    def __init__(self, records):
        self.records = records

    def request(self, method, path, value=None, latency=None):
        return {'data': {'records': self.records}}


class FakeInstallApi:
    """Answers the log query and the PromQL query of the install phase."""

    def __init__(self, log_records=1, series=1, log_error=None, prom_error=None):
        self.log_records, self.series = log_records, series
        self.log_error, self.prom_error = log_error, prom_error

    def request(self, method, path, value=None, latency=None):
        if path.startswith('/prometheus/api/v1/query'):
            if self.prom_error:
                raise ValueError(self.prom_error)
            return {'status': 'success', 'data': {'resultType': 'vector', 'result': [{}] * self.series}}
        if self.log_error:
            raise ValueError(self.log_error)
        return {'data': {'records': [log_record('x', 'sift-all-0', 'ns')] * self.log_records}}


def log_record(body, pod, namespace):
    return {'body_text': body, 'resource': {'k8s.pod.name': pod, 'k8s.namespace.name': namespace}}


def no_sleep(seconds):
    return None


class PhaseTests(unittest.TestCase):
    def test_provisioning_quota_message_is_final(self):
        message = ('failed to provision volume with StorageClass "dynamic-rwo": rpc error: '
                   "code = ResourceExhausted desc = Quota 'SSD_TOTAL_GB' exceeded. "
                   'Limit: 500.0 in region europe-west1.')
        self.assertTrue(phases.provisioning_failure_is_final(message))

    def test_provisioning_storage_class_not_found_is_final(self):
        message = 'storageclass.storage.k8s.io "dynamic-rwo" not found'
        self.assertTrue(phases.provisioning_failure_is_final(message))

    def test_provisioning_no_topology_key_is_not_final(self):
        message = ('failed to provision volume with StorageClass "dynamic-rwo": error generating '
                   'accessibility requirements: no topology key found for node '
                   'gke-faberline-test-pool-sift-server-0a1b2c3d-xyz1')
        self.assertFalse(phases.provisioning_failure_is_final(message))

    def test_final_messages_pick_only_final_lines(self):
        lines = ['error generating accessibility requirements: no topology key found for node n1',
                 '',
                 "Quota 'SSD_TOTAL_GB' exceeded"]
        self.assertEqual(phases.final_provisioning_messages(lines), ["Quota 'SSD_TOTAL_GB' exceeded"])

    def test_provisioning_final_command_exit_codes(self):
        command = [sys.executable, '-B', str(Path(phases.__file__)), 'provisioning-final']
        not_final = subprocess.run(command, input='no topology key found for node n1\n',
                                   capture_output=True, text=True)
        self.assertEqual(not_final.returncode, 1)
        self.assertEqual(not_final.stdout, '')
        final = subprocess.run(command, input='no topology key found for node n1\nQuota exceeded\n',
                               capture_output=True, text=True)
        self.assertEqual(final.returncode, 0)
        self.assertEqual(final.stdout, 'Quota exceeded\n')

    def test_retention_precedes_the_last_phase(self):
        self.assertEqual(phases.PHASES[-2], 'retention')
        self.assertEqual(phases.read_hours(INPUTS)['retention'], 0.25)

    def test_deleted_pod_logs_is_a_phase(self):
        self.assertEqual(phases.PHASES[-1], 'deleted_pod_logs')
        self.assertEqual(phases.read_hours(INPUTS)['deleted_pod_logs'], 0.1)

    def test_pod_manifest(self):
        manifest = phases.pod_manifest('ns', 'm1')
        self.assertEqual(manifest['metadata']['namespace'], 'ns')
        self.assertEqual(manifest['spec']['restartPolicy'], 'Never')
        self.assertTrue(any('m1' in part for part in manifest['spec']['containers'][0]['command']))
        self.assertIn('faberline.dev/pool', [item['key'] for item in manifest['spec']['tolerations']])


    def test_check_deleted_pod_logs_passes(self):
        api = FakeLogApi([log_record('m1', 'g3-short-lived', 'ns')])
        selected, accepted, notes = phases.check_deleted_pod_logs(
            api, 'm1', 'ns', 'g3-short-lived', NOW, wait_seconds=0, sleep=no_sleep)
        self.assertEqual((selected, accepted, notes), (1, 1, []))
        self.assertEqual(phases.deleted_pod_logs_result(selected, accepted, notes)['result'], 'pass')

    def test_check_deleted_pod_logs_fails_when_the_marker_is_not_found(self):
        api = FakeLogApi([])
        selected, accepted, notes = phases.check_deleted_pod_logs(
            api, 'm1', 'ns', 'g3-short-lived', NOW, wait_seconds=0, sleep=no_sleep)
        self.assertEqual((selected, accepted), (1, 0))
        self.assertEqual(len(notes), 1)
        self.assertIn('marker not found', notes[0])
        self.assertEqual(phases.deleted_pod_logs_result(selected, accepted, notes)['result'], 'fail')

    def test_check_deleted_pod_logs_fails_for_another_pod_or_namespace(self):
        for pod, namespace in (('other', 'ns'), ('g3-short-lived', 'other')):
            with self.subTest(pod=pod, namespace=namespace):
                api = FakeLogApi([log_record('m1', pod, namespace)])
                _, accepted, _ = phases.check_deleted_pod_logs(
                    api, 'm1', 'ns', 'g3-short-lived', NOW, wait_seconds=0, sleep=no_sleep)
                self.assertEqual(accepted, 0)

    def test_deleted_pod_logs_evidence_has_gate_g3(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = phases.write_evidence(Path(tmp), phases.deleted_pod_logs_result(1, 1, []))
            data = json.loads(path.read_text())
        self.assertEqual(path.name, 'deleted_pod_logs.json')
        self.assertEqual(data['gate'], 'G3')
        self.assertTrue(data['proves'])
        self.assertTrue(data['does_not_prove'])

    def test_deleted_pod_logs_fits_the_ttl(self):
        self.assertEqual(phases.phase_timeout_seconds(0.1), 432)
        self.assertIsNone(phases.check_total(phases.read_hours(INPUTS), phases.TTL_MINUTES))

    def test_install_one_namespace_is_the_first_phase(self):
        self.assertEqual(phases.PHASES[0], 'install_one_namespace')
        self.assertEqual(phases.read_hours(INPUTS)['install_one_namespace'], 0.1)
        self.assertEqual(phases.TTL_MINUTES, 310)

    def test_check_install_one_namespace_passes(self):
        checked = phases.check_install_one_namespace(FakeInstallApi(2, 3), 'ns', NOW,
                                                     wait_seconds=0, sleep=no_sleep)
        self.assertEqual(checked, (2, 3, 200, 200, []))
        self.assertEqual(phases.install_one_namespace_result('ns', *checked)['result'], 'pass')

    def test_install_one_namespace_ignores_other_namespaces(self):
        api = FakeLogApi([log_record('x', 'p', 'other'), log_record('y', 'p', 'ns')])
        self.assertEqual(phases.count_namespace_logs(api, 'ns', NOW), 1)

    def test_count_metric_series(self):
        self.assertEqual(phases.count_metric_series(FakeInstallApi(series=3), 'ns'), 3)

    def test_install_one_namespace_fails_with_zero_log_records(self):
        checked = phases.check_install_one_namespace(FakeInstallApi(0, 3), 'ns', NOW,
                                                     wait_seconds=0, sleep=no_sleep)
        self.assertEqual(checked[0], 0)
        self.assertEqual(checked[2], 200)
        self.assertEqual(len(checked[4]), 1)
        self.assertIn('no log record', checked[4][0])
        result = phases.install_one_namespace_result('ns', *checked)
        self.assertEqual(result['result'], 'fail')
        self.assertEqual(result['log_records'], 0)

    def test_install_one_namespace_fails_with_zero_metric_series(self):
        checked = phases.check_install_one_namespace(FakeInstallApi(2, 0), 'ns', NOW,
                                                     wait_seconds=0, sleep=no_sleep)
        self.assertEqual(checked[1], 0)
        self.assertEqual(len(checked[4]), 1)
        self.assertIn('no metric series', checked[4][0])
        self.assertEqual(phases.install_one_namespace_result('ns', *checked)['result'], 'fail')

    def test_install_one_namespace_fails_when_sift_query_fails(self):
        api = FakeInstallApi(2, 3, log_error='API refused POST /api/v1/query with HTTP 500 or exceeded its limit')
        checked = phases.check_install_one_namespace(api, 'ns', NOW, wait_seconds=0, sleep=no_sleep)
        self.assertEqual(checked[0], 0)
        self.assertEqual(checked[2], 500)
        result = phases.install_one_namespace_result('ns', *checked)
        self.assertEqual(result['result'], 'fail')
        self.assertIn('sift_query failed', result['detail'])

    def test_install_one_namespace_fails_when_promql_fails(self):
        api = FakeInstallApi(2, 3, prom_error='API refused GET /prometheus/api/v1/query with HTTP 400 or exceeded its limit')
        checked = phases.check_install_one_namespace(api, 'ns', NOW, wait_seconds=0, sleep=no_sleep)
        self.assertEqual(checked[1], 0)
        self.assertEqual(checked[3], 400)
        result = phases.install_one_namespace_result('ns', *checked)
        self.assertEqual(result['result'], 'fail')
        self.assertIn('PromQL failed', result['detail'])

    def test_http_status(self):
        self.assertEqual(phases.http_status(ValueError('x with HTTP 503 y')), 503)
        self.assertEqual(phases.http_status(ValueError('boom')), 0)

    def test_install_one_namespace_evidence_has_gate_g1(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = phases.write_evidence(Path(tmp), phases.install_one_namespace_result('ns', 2, 3, 200, 200, []))
            data = json.loads(path.read_text())
        self.assertEqual(path.name, 'install_one_namespace.json')
        self.assertEqual(data['gate'], 'G1')
        self.assertTrue(data['proves'])
        self.assertTrue(data['does_not_prove'])
        self.assertEqual((data['namespace'], data['log_records'], data['metric_series'],
                          data['sift_query_status'], data['promql_status']), ('ns', 2, 3, 200, 200))

    def test_failure_line_names_phase_and_detail(self):
        result = phases.install_one_namespace_result('ns', 0, 0, 200, 200, ['no log record for the namespace within 180 s'])
        line = phases.failure_line(result)
        self.assertIn('install_one_namespace', line)
        self.assertIn('no log record for the namespace within 180 s', line)

    def test_failure_line_is_empty_for_a_pass(self):
        result = phases.install_one_namespace_result('ns', 2, 3, 200, 200, [])
        self.assertEqual(phases.failure_line(result), '')

    def test_main_prints_the_failure_reason_to_stderr(self):
        failed = phases.install_one_namespace_result('ns', 0, 0, 200, 200, ['no log record for the namespace within 180 s'])
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.dict(os.environ, {'NAMESPACE': 'ns'}), \
                mock.patch.object(phases, 'run_install_one_namespace', return_value=failed), \
                mock.patch.object(phases, 'node_count', return_value=0):
            err = io.StringIO()
            out = io.StringIO()
            with contextlib.redirect_stderr(err), contextlib.redirect_stdout(out):
                code = phases.main(['run', 'install_one_namespace', '--cost-inputs', str(INPUTS),
                                    '--evidence-dir', tmp])
        self.assertEqual(code, 1)
        self.assertIn('phase install_one_namespace failed: no log record for the namespace within 180 s',
                      err.getvalue())
        self.assertNotIn('failed:', out.getvalue())

    def test_network_diagnostics_reads_the_policies_and_the_kubernetes_endpoints(self):
        calls = []

        def fake(command, **kwargs):
            calls.append(command)
            if 'networkpolicy' in command:
                return subprocess.CompletedProcess(command, 0, stdout='kind: NetworkPolicy', stderr='')
            return subprocess.CompletedProcess(command, 0, stdout='kind: Endpoints', stderr='')

        text = phases.network_diagnostics('ns', run=fake)
        self.assertEqual(calls, [['kubectl', '-n', 'ns', 'get', 'networkpolicy', '-o', 'yaml'],
                                 ['kubectl', '-n', 'default', 'get', 'endpoints', 'kubernetes', '-o', 'yaml']])
        self.assertIn('kind: NetworkPolicy', text)
        self.assertIn('kind: Endpoints', text)

    def test_network_diagnostics_notes_a_failed_kubectl_and_does_not_raise(self):
        def fake(command, **kwargs):
            if 'networkpolicy' in command:
                raise OSError('no kubectl')
            return subprocess.CompletedProcess(command, 1, stdout='', stderr='forbidden')

        text = phases.network_diagnostics('ns', run=fake)
        self.assertIn('kubectl failed: no kubectl', text)
        self.assertIn('kubectl failed (exit 1): forbidden', text)

    def test_main_prints_the_network_diagnostics_on_a_failed_phase(self):
        failed = phases.install_one_namespace_result('ns', 0, 0, 200, 200, ['no log record for the namespace within 180 s'])
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.dict(os.environ, {'NAMESPACE': 'ns'}), \
                mock.patch.object(phases, 'run_install_one_namespace', return_value=failed), \
                mock.patch.object(phases, 'node_count', return_value=0), \
                mock.patch.object(phases, 'network_diagnostics', return_value='DIAG-TEXT') as diag:
            err = io.StringIO()
            out = io.StringIO()
            with contextlib.redirect_stderr(err), contextlib.redirect_stdout(out):
                code = phases.main(['run', 'install_one_namespace', '--cost-inputs', str(INPUTS),
                                    '--evidence-dir', tmp])
        self.assertEqual(code, 1)
        self.assertIn('DIAG-TEXT', err.getvalue())
        self.assertNotIn('DIAG-TEXT', out.getvalue())
        diag.assert_called_once_with('ns')

    def test_main_prints_no_network_diagnostics_on_a_passed_phase(self):
        passed = phases.install_one_namespace_result('ns', 2, 3, 200, 200, [])
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.dict(os.environ, {'NAMESPACE': 'ns'}), \
                mock.patch.object(phases, 'run_install_one_namespace', return_value=passed), \
                mock.patch.object(phases, 'node_count', return_value=0), \
                mock.patch.object(phases, 'network_diagnostics', return_value='DIAG-TEXT') as diag:
            with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
                code = phases.main(['run', 'install_one_namespace', '--cost-inputs', str(INPUTS),
                                    '--evidence-dir', tmp])
        self.assertEqual(code, 0)
        diag.assert_not_called()

    def test_other_phases_keep_no_gate_except_g2_and_g3(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = phases.write_evidence(Path(tmp), phases.phase_result('faults', 'a', 'b', 5, 5, 1))
            self.assertNotIn('gate', json.loads(path.read_text()))

    def test_install_one_namespace_fits_the_ttl(self):
        hours = phases.read_hours(INPUTS)
        self.assertEqual(phases.phase_timeout_seconds(0.1), 432)
        self.assertIsNone(phases.check_total(hours, phases.TTL_MINUTES))
        with self.assertRaises(ValueError):
            phases.check_total(hours, 300)
        self.assertLess(phases.INSTALL_WAIT_SECONDS, phases.phase_timeout_seconds(0.1))

    def test_retention_days_from_args(self):
        self.assertEqual(phases.retention_days_from_args(['serve', '--role', 'all', '--retention-days', '1']), 1)
        self.assertIsNone(phases.retention_days_from_args(['serve']))
        self.assertIsNone(phases.retention_days_from_args(['--retention-days', 'x']))
        self.assertIsNone(phases.retention_days_from_args(['--retention-days']))

    def test_check_retention_passes_when_old_is_rejected_and_new_is_stored(self):
        api = FakeApi()
        selected, accepted, notes = phases.check_retention(api, 1, NOW, ['x'])
        self.assertEqual(selected, accepted)
        self.assertGreater(selected, 0)
        self.assertEqual(notes, [])
        self.assertEqual(len(api.sent), 6)

    def test_check_retention_fails_when_old_data_is_accepted(self):
        api = FakeApi(accept_old=True)
        selected, accepted, notes = phases.check_retention(api, 1, NOW, ['x'])
        self.assertLess(accepted, selected)
        self.assertTrue(any('old logs batch was accepted' in note for note in notes))
        self.assertEqual(phases.retention_result(selected, accepted, notes)['result'], 'fail')

    def test_check_retention_fails_when_old_data_is_queryable(self):
        api = FakeApi(old_rows=[{'event_id': 'e'}])
        selected, accepted, notes = phases.check_retention(api, 1, NOW, ['x'])
        self.assertLess(accepted, selected)
        self.assertTrue(any('old logs are queryable' in note for note in notes))

    def test_check_retention_fails_when_new_data_is_lost(self):
        api = FakeApi(fail_verify=True)
        selected, accepted, notes = phases.check_retention(api, 1, NOW, ['x'])
        self.assertLess(accepted, selected)
        self.assertTrue(any(note.startswith('new: lost') for note in notes))

    def test_retention_result_passes(self):
        result = phases.retention_result(20, 20, [])
        self.assertEqual(result['result'], 'pass')
        self.assertEqual(result['detail'],
                         'old batch rejected and not queryable; new batch accepted and queryable')

    def test_retention_evidence_has_gate_g2(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = phases.write_evidence(Path(tmp), phases.retention_result(20, 20, []))
            data = json.loads(path.read_text())
        self.assertEqual(data['gate'], 'G2')
        self.assertTrue(data['proves'])
        self.assertTrue(data['does_not_prove'])
        self.assertIn('expiry of stored data', data['does_not_prove'])

    def test_failed_retention_evidence_also_has_gate(self):
        with tempfile.TemporaryDirectory() as tmp:
            failed = phases.write_evidence(Path(tmp), phases.phase_result('retention', 'a', 'b', 0, 0, 0, 'boom'))
            other = phases.write_evidence(Path(tmp), phases.phase_result('comparison', 'a', 'b', 5, 5, 1))
            self.assertEqual(json.loads(failed.read_text())['gate'], 'G2')
            self.assertNotIn('gate', json.loads(other.read_text()))

    def test_wait_retention_args(self):
        class Done:
            returncode = 0
            stdout = '["serve","--retention-days","1"]'

        class Other:
            returncode = 0
            stdout = '["serve","--retention-days","180"]'

        phases.wait_retention_args('ns', 1, seconds=5, run=lambda *a, **k: Done())
        with self.assertRaises(RuntimeError):
            phases.wait_retention_args('ns', 1, seconds=0, run=lambda *a, **k: Other())

    def test_retention_waits_fit_the_phase_timeout(self):
        self.assertLess(phases.RETENTION_ROLL_SECONDS,
                        phases.phase_timeout_seconds(phases.read_hours(INPUTS)['retention']))
        self.assertEqual(phases.phase_timeout_seconds(0.25), 1080)

    def test_empty_phase_fails(self):
        result = phases.phase_result('load_30m', 'a', 'b', 0, 0, 1)
        self.assertEqual(result['result'], 'fail')

    def test_phase_with_items_passes(self):
        result = phases.phase_result('faults', 'a', 'b', 10, 10, 1)
        self.assertEqual(result['result'], 'pass')

    def test_partial_accept_fails(self):
        result = phases.phase_result('faults', 'a', 'b', 10, 9, 1)
        self.assertEqual(result['result'], 'fail')

    def test_evidence_has_every_key(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = phases.phase_result('comparison', phases.utc_now(), phases.utc_now(), 5, 5, 1)
            path = phases.write_evidence(Path(tmp), result)
            self.assertEqual(path.name, 'comparison.json')
            data = json.loads(path.read_text())
        self.assertEqual(set(data), {'phase', 'start', 'end', 'selected', 'accepted',
                                     'node_count', 'result', 'detail'})
        self.assertRegex(data['start'], TIMESTAMP)
        self.assertRegex(data['end'], TIMESTAMP)

    def test_timeout_is_hours_plus_20_percent(self):
        self.assertEqual(phases.phase_timeout_seconds(0.5), 2160)
        self.assertEqual(phases.phase_timeout_seconds(2.0), 8640)

    def test_load_seconds(self):
        self.assertEqual(phases.load_seconds(0.5), 1680)
        self.assertEqual(phases.load_seconds(2.0), 7080)

    def test_total_fits_ttl(self):
        self.assertIsNone(phases.check_total(phases.read_hours(INPUTS), 310))
        with self.assertRaises(ValueError):
            phases.check_total(phases.read_hours(INPUTS), 270)

    def test_load_rate(self):
        self.assertEqual(phases.load_rate(json.loads(INPUTS.read_text())), 50)
        for bad in ({'rated_items_per_second': 1001},
                    {'rated_items_per_second': 55},
                    {'rated_items_per_second': 'x'}):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                phases.load_rate(bad)

    def test_phases_match_cost_inputs(self):
        self.assertEqual(set(phases.PHASES) | {'setup'}, set(phases.read_hours(INPUTS)))

    def test_ttl_matches_workflow(self):
        self.assertIn(f'ttl-minutes: {phases.TTL_MINUTES}', WORKFLOW.read_text())

    def test_pod_figures_reads_cpu_rss_and_pvc(self):
        self.assertEqual(phases.pod_figures(SUMMARY, 'ns'),
                         {'cpu_nanoseconds': 5000000000, 'rss_bytes': 700, 'volume_used_bytes': 4096})

    def test_pod_figures_missing_pod_is_none(self):
        figures = phases.pod_figures(SUMMARY, 'other')
        self.assertEqual(figures, {'cpu_nanoseconds': None, 'rss_bytes': None, 'volume_used_bytes': None})

    def test_usage_figures_measured(self):
        first = {'cpu_nanoseconds': 1_000_000_000, 'rss_bytes': 100, 'volume_used_bytes': 1000}
        last = {'cpu_nanoseconds': 4_000_000_000, 'rss_bytes': 300, 'volume_used_bytes': 9000}
        samples = [{'cpu_nanoseconds': 2_000_000_000, 'rss_bytes': 900, 'volume_used_bytes': 5000}]
        usage = phases.usage_figures(first, last, samples)
        self.assertEqual(usage['cpu_seconds'], 3.0)
        self.assertEqual(usage['peak_rss_bytes'], 900)
        self.assertEqual(usage['disk_bytes_added'], 8000)
        self.assertIsNone(usage['not_measured_reason'])

    def test_usage_figures_unread_has_reason(self):
        usage = phases.usage_figures(None, None, [], ['forbidden'])
        self.assertIsNone(usage['cpu_seconds'])
        self.assertIsNone(usage['peak_rss_bytes'])
        self.assertIsNone(usage['disk_bytes_added'])
        self.assertIn('forbidden', usage['not_measured_reason'])
        self.assertIn('cpu_seconds', usage['not_measured_reason'])

    def test_usage_figures_restart_has_no_cpu(self):
        first = {'cpu_nanoseconds': 4_000_000_000, 'rss_bytes': 100, 'volume_used_bytes': 1000}
        last = {'cpu_nanoseconds': 1_000_000_000, 'rss_bytes': 100, 'volume_used_bytes': 1000}
        usage = phases.usage_figures(first, last, [])
        self.assertIsNone(usage['cpu_seconds'])
        self.assertIn('cpu_seconds', usage['not_measured_reason'])

    def test_null_cpu_without_reason_is_refused(self):
        usage = {'cpu_seconds': None, 'peak_rss_bytes': 5, 'disk_bytes_added': 7, 'not_measured_reason': None}
        problems = phases.usage_problems(usage, 100)
        self.assertTrue(problems)
        self.assertIn('cpu_seconds', problems[0])

    def test_zero_disk_with_items_without_reason_is_refused(self):
        usage = {'cpu_seconds': 1.0, 'peak_rss_bytes': 5, 'disk_bytes_added': 0, 'not_measured_reason': None}
        problems = phases.usage_problems(usage, 100)
        self.assertTrue(problems)
        self.assertIn('disk_bytes_added', problems[0])
        self.assertEqual(phases.usage_problems(usage, 0), [])

    def test_measured_figures_are_accepted(self):
        usage = {'cpu_seconds': 1.0, 'peak_rss_bytes': 5, 'disk_bytes_added': 7, 'not_measured_reason': None}
        self.assertEqual(phases.usage_problems(usage, 100), [])

    def test_reason_excuses_missing_figures(self):
        usage = {'cpu_seconds': None, 'peak_rss_bytes': None, 'disk_bytes_added': None,
                 'not_measured_reason': 'kubelet stats not readable'}
        self.assertEqual(phases.usage_problems(usage, 100), [])

    def test_phase_result_with_bad_usage_fails(self):
        usage = {'cpu_seconds': None, 'peak_rss_bytes': None, 'disk_bytes_added': 0, 'not_measured_reason': None}
        result = phases.phase_result('load_30m', 'a', 'b', 10, 10, 1, usage=usage)
        self.assertEqual(result['result'], 'fail')
        self.assertIn('cpu_seconds', result['detail'])

    def test_phase_result_with_measured_usage_passes(self):
        usage = {'cpu_seconds': 1.0, 'peak_rss_bytes': 5, 'disk_bytes_added': 7, 'not_measured_reason': None}
        result = phases.phase_result('load_30m', 'a', 'b', 10, 10, 1, usage=usage)
        self.assertEqual(result['result'], 'pass')
        for key in ('cpu_seconds', 'peak_rss_bytes', 'disk_bytes_added', 'not_measured_reason'):
            self.assertIn(key, result)

    def test_phase_result_with_reason_passes_and_keeps_it(self):
        usage = {'cpu_seconds': None, 'peak_rss_bytes': None, 'disk_bytes_added': None,
                 'not_measured_reason': 'kubelet stats not readable'}
        result = phases.phase_result('load_30m', 'a', 'b', 10, 10, 1, usage=usage)
        self.assertEqual(result['result'], 'pass')
        self.assertEqual(result['not_measured_reason'], 'kubelet stats not readable')

    def test_peak_sampler_collects_and_stops(self):
        sampler = phases.PeakSampler(lambda: {'rss_bytes': 1}, interval=0.01)
        sampler.start()
        time.sleep(0.1)
        samples = sampler.stop()
        self.assertGreaterEqual(len(samples), 1)

    def test_peak_sampler_keeps_read_errors(self):
        def boom():
            raise OSError('boom')
        sampler = phases.PeakSampler(boom, interval=0.01)
        sampler.start()
        time.sleep(0.1)
        samples = sampler.stop()
        self.assertEqual(samples, [])
        self.assertIn('boom', sampler.errors[0])

    def test_load_24h_length_is_stated_in_the_cost_page(self):
        hours = phases.read_hours(INPUTS)['load_24h']
        seconds = phases.load_seconds(hours)
        self.assertEqual(seconds, 7080)
        text = COST_PAGE.read_text()
        self.assertIn(f'phase load_24h runs {seconds} seconds', text)
        self.assertIn(f'{phases.load_rate(json.loads(INPUTS.read_text()))} items per second', text)


class CostGuardTests(unittest.TestCase):
    def setUp(self):
        self.inputs = json.loads(INPUTS.read_text())

    def read_entries(self, directory):
        return json.loads((Path(directory) / phases.GUARD_FILE).read_text())

    def test_figures_before_first_phase(self):
        figures = phases.guard_figures(self.inputs, 'load_30m', 0)
        self.assertEqual(figures['hourly_usd'], 0.93)
        self.assertEqual(figures['spent_usd'], 0)
        self.assertAlmostEqual(figures['hours_left'], 3.85, places=6)

    def test_figures_before_the_install_phase(self):
        figures = phases.guard_figures(self.inputs, 'install_one_namespace', 0)
        self.assertAlmostEqual(figures['hours_left'], 3.95, places=6)

    def test_figures_after_three_hours(self):
        figures = phases.guard_figures(self.inputs, 'faults', 10800)
        self.assertAlmostEqual(figures['hours_left'], 1.35, places=6)
        self.assertAlmostEqual(figures['spent_usd'], 2.79, places=4)
        self.assertEqual(figures['elapsed_hours'], 3.0)

    def test_guard_lets_the_run_go_on(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(phases.run_guard('load_30m', self.inputs, '8', 0, tmp), 0)
            entry = self.read_entries(tmp)[0]
        self.assertEqual(entry['result'], 'pass')
        self.assertEqual(entry['phase'], 'load_30m')
        self.assertAlmostEqual(entry['projected_usd'], 3.5805, places=3)

    def test_guard_stops_the_run(self):
        with tempfile.TemporaryDirectory() as tmp:
            code = phases.run_guard('load_30m', self.inputs, '3', 0, tmp)
            entry = self.read_entries(tmp)[0]
        self.assertNotEqual(code, 0)
        self.assertEqual(entry['result'], 'fail')
        self.assertIn('cost cap exceeded', entry['detail'])

    def test_spent_counts_against_the_cap(self):
        with tempfile.TemporaryDirectory() as refused, tempfile.TemporaryDirectory() as allowed:
            self.assertNotEqual(phases.run_guard('faults', self.inputs, '3.9', 10800, refused), 0)
            self.assertEqual(phases.run_guard('faults', self.inputs, '4.1', 10800, allowed), 0)

    def test_every_check_is_appended(self):
        with tempfile.TemporaryDirectory() as tmp:
            for phase, seconds in zip(phases.PHASES, (0, 0, 1800, 9000, 10800, 12600, 13500)):
                self.assertEqual(phases.run_guard(phase, self.inputs, '8', seconds, tmp), 0)
            entries = self.read_entries(tmp)
        self.assertEqual([entry['phase'] for entry in entries], list(phases.PHASES))
        for entry in entries:
            self.assertEqual(set(entry), {'phase', 'elapsed_hours', 'spent_usd', 'hourly_usd',
                                          'hours_left', 'projected_usd', 'cap_usd', 'result',
                                          'detail'})

    def test_bad_cap_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertNotEqual(phases.run_guard('load_30m', self.inputs, 'abc', 0, tmp), 0)
            self.assertEqual(self.read_entries(tmp)[0]['result'], 'fail')

    def test_guard_command(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = ['guard', 'load_30m', '--cost-inputs', str(INPUTS), '--elapsed-seconds', '0',
                    '--evidence-dir', tmp]
            self.assertEqual(phases.main(args + ['--cap-usd', '8']), 0)
            self.assertTrue((Path(tmp) / phases.GUARD_FILE).exists())
            self.assertNotEqual(phases.main(args + ['--cap-usd', '3']), 0)

    def test_projected_hours_for_three_phases(self):
        hours = self.inputs['phases_hours']
        expected = hours['setup'] + hours['install_one_namespace'] + hours['retention'] + hours['deleted_pod_logs']
        projected = phases.projected_hours(self.inputs, SelectionTests.THREE)
        self.assertAlmostEqual(projected, 1.45, places=6)
        self.assertAlmostEqual(projected, expected, places=6)
        self.assertAlmostEqual(cost_guard.projected_cost(0, 0.93, projected), 1.3485, places=4)
        self.assertLess(cost_guard.projected_cost(0, 0.93, projected), 1.55)

    def test_projected_hours_for_all_phases_is_unchanged(self):
        self.assertEqual(phases.projected_hours(self.inputs, list(phases.PHASES)), 5.0)
        self.assertAlmostEqual(cost_guard.projected_cost(0, 0.93, 5.0), 4.65, places=4)

    def test_partial_projection_is_below_the_full_one(self):
        self.assertAlmostEqual(phases.projected_hours(self.inputs, ['retention']), 1.25, places=6)
        almost_all = ['install_one_namespace', 'load_30m', 'load_24h', 'faults', 'comparison', 'retention']
        self.assertAlmostEqual(phases.projected_hours(self.inputs, almost_all), 4.85, places=6)

    def test_guard_figures_count_only_selected_phases_left(self):
        three = SelectionTests.THREE
        self.assertAlmostEqual(phases.guard_figures(self.inputs, 'install_one_namespace', 0, three)['hours_left'], 0.45, places=6)
        self.assertAlmostEqual(phases.guard_figures(self.inputs, 'retention', 0, three)['hours_left'], 0.35, places=6)
        self.assertAlmostEqual(phases.guard_figures(self.inputs, 'deleted_pod_logs', 0, three)['hours_left'], 0.1, places=6)
        self.assertAlmostEqual(phases.guard_figures(self.inputs, 'install_one_namespace', 0)['hours_left'], 3.95, places=6)

    def test_run_guard_passes_a_partial_run_under_a_small_cap(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(phases.run_guard('install_one_namespace', self.inputs, '1.55', 0, tmp,
                                              SelectionTests.THREE), 0)
            entry = self.read_entries(tmp)[-1]
            self.assertAlmostEqual(entry['hours_left'], 0.45, places=6)
            self.assertAlmostEqual(entry['projected_usd'], 0.4185, places=3)
        with tempfile.TemporaryDirectory() as tmp:
            self.assertNotEqual(phases.run_guard('install_one_namespace', self.inputs, '1.55', 0, tmp), 0)

    def test_hours_command(self):
        import contextlib
        import io
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(phases.main(['hours', '--phases', 'install_one_namespace,retention,deleted_pod_logs',
                                          '--cost-inputs', str(INPUTS)]), 0)
        self.assertEqual(out.getvalue().split(), ['1.45'])
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(phases.main(['hours', '--phases', '', '--cost-inputs', str(INPUTS)]), 0)
        self.assertEqual(out.getvalue().split(), ['5.0'])
        with contextlib.redirect_stderr(err):
            self.assertEqual(phases.main(['hours', '--phases', 'nope', '--cost-inputs', str(INPUTS)]), 2)
        self.assertIn('nope', err.getvalue())

    def test_guard_command_with_phases(self):
        import contextlib
        import io
        with tempfile.TemporaryDirectory() as tmp:
            args = ['guard', 'retention', '--cost-inputs', str(INPUTS), '--cap-usd', '1.55',
                    '--elapsed-seconds', '0', '--evidence-dir', tmp]
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(phases.main(args + ['--phases', ','.join(SelectionTests.THREE)]), 0)
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(phases.main(args + ['--phases', 'nope']), 2)


class SelectionTests(unittest.TestCase):
    THREE = ['install_one_namespace', 'retention', 'deleted_pod_logs']

    def test_default_runs_all(self):
        self.assertEqual(phases.parse_selection(''), list(phases.PHASES))
        self.assertEqual(phases.parse_selection(None), list(phases.PHASES))
        self.assertEqual(phases.parse_selection('  '), list(phases.PHASES))

    def test_three_phases_in_order(self):
        self.assertEqual(phases.parse_selection('deleted_pod_logs, install_one_namespace,retention'),
                         self.THREE)

    def test_unknown_phase_is_refused(self):
        with self.assertRaises(ValueError) as caught:
            phases.parse_selection('retention,nope')
        self.assertIn('nope', str(caught.exception))
        with self.assertRaises(ValueError):
            phases.parse_selection('retention,')
        with self.assertRaises(ValueError):
            phases.parse_selection('retention,retention')

    def test_select_command(self):
        import contextlib
        import io
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(phases.main(['select', '--phases', 'retention']), 0)
        self.assertEqual(out.getvalue().split(), ['retention'])
        with contextlib.redirect_stderr(err):
            self.assertEqual(phases.main(['select', '--phases', 'nope']), 2)
        self.assertIn('nope', err.getvalue())

    def test_acceptance_record(self):
        full = phases.acceptance_record(list(phases.PHASES))
        self.assertEqual(full['mode'], 'full')
        self.assertEqual(full['not_run'], [])
        partial = phases.acceptance_record(self.THREE)
        self.assertEqual(partial['mode'], 'partial')
        self.assertEqual(partial['executed'], self.THREE)
        self.assertEqual(partial['not_run'], ['load_30m', 'load_24h', 'faults', 'comparison'])

    def test_acceptance_command_writes_file(self):
        import contextlib
        import io
        with tempfile.TemporaryDirectory() as tmp:
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(phases.main(['acceptance', '--phases', 'retention',
                                              '--evidence-dir', tmp]), 0)
            record = json.loads((Path(tmp) / 'acceptance.json').read_text())
        self.assertEqual(record['mode'], 'partial')
        self.assertEqual(record['executed'], ['retention'])

    def test_run_sh_selects_before_any_kubectl(self):
        text = (Path(__file__).resolve().parent / 'run.sh').read_text()
        self.assertLess(text.index('phases.py" select'), text.index('kubectl'))
        self.assertIn('for phase in $selected; do', text)
        self.assertNotIn('phases.py" list', text)
        self.assertIn('PHASES="${1:-${PHASES:-}}"', text)

    def test_run_sh_gives_the_selection_to_the_guard(self):
        text = (Path(__file__).resolve().parent / 'run.sh').read_text()
        self.assertIn('guard "$phase" --cost-inputs "$inputs" --phases "$PHASES"', text)

    def test_workflow_guard_uses_the_selected_hours(self):
        text = WORKFLOW.read_text()
        self.assertNotIn('--hours-left 5', text)
        self.assertIn('PHASES: ${{ inputs.phases }}', text)
        self.assertIn('phases.py hours --phases "$PHASES"', text)
        self.assertIn('--hours-left "$hours_left"', text)


class RenderCheckTests(unittest.TestCase):
    def run_render_check(self, objects, phases_text, name=None):
        with tempfile.TemporaryDirectory() as tmp:
            render = Path(tmp) / 'render.json'
            render.write_text(json.dumps(objects) if not isinstance(objects, str) else objects)
            args = ['render-check', '--phases', phases_text, '--render', str(render)]
            if name is not None:
                args += ['--name', name]
            err = io.StringIO()
            out = io.StringIO()
            with contextlib.redirect_stderr(err), contextlib.redirect_stdout(out):
                code = phases.main(args)
        return code, err.getvalue(), out.getvalue()

    @staticmethod
    def daemon_set(name):
        return {'kind': 'DaemonSet', 'metadata': {'name': name}}

    def test_render_check_fails_when_the_log_agent_is_missing(self):
        code, err, _ = self.run_render_check(
            [{'kind': 'StatefulSet', 'metadata': {'name': 'sift-all'}}], 'install_one_namespace')
        self.assertEqual(code, 1)
        self.assertIn('missing DaemonSet sift-agent (phase install_one_namespace)', err)

    def test_render_check_passes_with_both_agents(self):
        objects = [self.daemon_set('sift-agent'), self.daemon_set('sift-agent-metrics')]
        code, err, out = self.run_render_check(objects, 'install_one_namespace')
        self.assertEqual(code, 0)
        self.assertEqual(err, '')
        self.assertIn('render ok', out)

    def test_render_check_names_only_the_missing_metric_agent(self):
        code, err, _ = self.run_render_check([self.daemon_set('sift-agent')], 'install_one_namespace')
        self.assertEqual(code, 1)
        self.assertIn('missing DaemonSet sift-agent-metrics (phase install_one_namespace)', err)
        self.assertNotIn('missing DaemonSet sift-agent (phase', err)

    def test_render_check_ignores_phases_without_needs(self):
        code, err, _ = self.run_render_check([], 'retention')
        self.assertEqual(code, 0)
        self.assertEqual(err, '')

    def test_render_check_uses_the_name_option(self):
        objects = [self.daemon_set('events-agent'), self.daemon_set('events-agent-metrics')]
        code, err, _ = self.run_render_check(objects, 'install_one_namespace', name='events')
        self.assertEqual(code, 0)
        self.assertEqual(err, '')

    def test_render_check_exits_2_for_a_bad_input(self):
        code, _, _ = self.run_render_check([], 'nope')
        self.assertEqual(code, 2)
        code, _, _ = self.run_render_check('{}', 'install_one_namespace')
        self.assertEqual(code, 2)
        with tempfile.TemporaryDirectory() as tmp:
            err = io.StringIO()
            with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
                code = phases.main(['render-check', '--phases', 'install_one_namespace',
                                    '--render', str(Path(tmp) / 'missing.json')])
        self.assertEqual(code, 2)

    def test_ci_and_the_guard_job_run_the_render_check(self):
        for path in (CI, WORKFLOW):
            text = path.read_text()
            self.assertIn('phases.py render-check', text, path.name)
            self.assertIn('SIFT_OVERLAY_RENDER_OUT', text, path.name)
            self.assertIn('renders_what_g1_needs', text, path.name)


if __name__ == '__main__':
    unittest.main()
