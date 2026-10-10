#!/usr/bin/env python3
"""Bounded Source-owned evidence protocol for the complete local kind pilot.

Runtime source and driver source are distinct. This module never operates a
container or cluster. An app pass still requires independent AW lifecycle proof.
"""
import argparse
import contextlib
import gzip
import hashlib
import io
import json
import os
import re
import sqlite3
import stat
import tarfile
import tempfile
from pathlib import Path

SOURCE = 'a605ae3eb16d41c3259ea247fef25788bfba4e3a'
BINARY_SHA = '18d1425eb740f65ac2eabe29e40b42f54a859aec8f204d8c6c1f4d3c6be13986'
IMAGE_INDEX = 'dfef76dca3496fe671b94260998c773fd18756827674550e4df34df15d577b15'
EXPECTED_UID = 65532
CONTROL_ROOT = Path('/work/control')
ARTIFACT_ROOT = Path('/work/artifacts')
CHECKS = ('complete_data', 'histograms', 'full_identities', 'native_collector_replay',
          'error_recurrence', 'saved_queries', 'mute', 'https_retry_recovery',
          'oracle_actual_writes', 'collector_manage_put_403', 'cross_project_get_403',
          'container_restarts')


def require(condition, message):
    if not condition:
        raise ValueError(message)

def canonical(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False,
                      separators=(',', ':')).encode()

def sha(path):
    h = hashlib.sha256()
    with Path(path).open('rb') as source:
        for block in iter(lambda: source.read(1024 * 1024), b''):
            h.update(block)
    return h.hexdigest()

def regular(path, size=None):
    path = Path(path)
    require(stat.S_ISREG(path.lstat().st_mode) and not path.is_symlink(), 'regular file required')
    if size is not None:
        require(path.stat().st_size <= size, 'file exceeds its limit')
    return path

def decode(raw):
    def pairs(items):
        out = {}
        for key, value in items:
            require(key not in out, 'duplicate JSON key')
            out[key] = value
        return out
    return json.loads(raw, object_pairs_hook=pairs,
                      parse_constant=lambda _: (_ for _ in ()).throw(ValueError('nonfinite JSON')))

def read(path, size=16 * 1024 * 1024):
    return decode(regular(path, size).read_bytes())

def write(path, value):
    path = Path(path)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(not path.parent.is_symlink(), 'output parent is a symlink')
    temp = path.with_name(path.name + '.' + str(os.getpid()) + '.tmp')
    fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'wb') as output:
        output.write(canonical(value) + b'\n')
        output.flush()
        os.fsync(output.fileno())
    os.replace(temp, path)
    fd = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)

def closed(value, keys, schema):
    require(isinstance(value, dict) and set(value) == set(keys), 'JSON fields differ')
    require(value.get('schema') == schema, 'JSON schema differs')

def hash_value(value):
    require(isinstance(value, str) and re.fullmatch('[0-9a-f]{64}', value), 'hash is invalid')
    return value

def artifact_name(name):
    fixed = {'plan.json', 'permissions.json', 'source.jsonl', 'verified.jsonl', 'read-responses.jsonl.gz',
             'native-records.json', 'control-state.json', 'deliveries.json', 'scenario.json',
             'scenario-result.json', 'condition-times.jsonl', 'readback.sqlite'}
    return name in fixed or bool(re.fullmatch(r'inputs/[0-9]{6}\.json', name) or
        re.fullmatch(r'native-checkpoints/[0-9]{2}\.json', name) or
        re.fullmatch(r'control/[12]-(pause|resume_restart)-(request|ack)\.json', name) or
        re.fullmatch(r'collector-[0-9]+\.json', name))

def pack_evidence(root, files, binding, image_digest, expected_items, output):
    root, output = Path(root), Path(output)
    require(not output.exists(), 'evidence archive must be new')
    require(0 < len(files) <= 4096, 'evidence file count exceeds limit')
    manifest = {'schema': 'faberline.sift-pilot.evidence-manifest.v1', 'descriptor_sha256': binding,
                'source_commit': SOURCE, 'main_image_digest': image_digest, 'files': files}
    def header(name, size):
        entry = tarfile.TarInfo(name)
        entry.size = size
        entry.mode = 0o600
        entry.uid = entry.gid = 0
        entry.mtime = 0
        return entry
    with tarfile.open(output, 'x:gz', compresslevel=1, format=tarfile.USTAR_FORMAT) as archive:
        raw = canonical(manifest)
        archive.addfile(header('manifest.json', len(raw)), io.BytesIO(raw))
        for item in files:
            require(artifact_name(item['relative_path']), 'artifact name is not allowed')
            path = regular(root / item['relative_path'])
            require(path.stat().st_size == item['bytes'] and sha(path) == item['sha256'], 'artifact changed before archive')
            with path.open('rb') as source:
                archive.addfile(header(item['relative_path'], item['bytes']), source)
    output.chmod(0o600)
    with output.open('rb') as source:
        os.fsync(source.fileno())

def unpack_evidence(path, destination, binding, image_digest, expected_items):
    path = regular(path, 64 * 1024 * 1024)
    destination = Path(destination)
    destination.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(not destination.is_symlink(), 'evidence destination is a symlink')
    with gzip.open(path, 'rb') as source:
        decoded = [0]
        def bounded(size):
            require(0 <= size <= 2 * 1024 * 1024, 'archive read exceeds its bound')
            raw = source.read(size)
            decoded[0] += len(raw)
            require(decoded[0] <= 2 * 1024 * 1024 * 1024, 'decoded stream exceeds limit')
            return raw
        def exact(size):
            raw = bounded(size)
            require(len(raw) == size, 'archive is truncated')
            return raw
        def header():
            raw = exact(512)
            if raw == bytes(512):
                return None
            require(raw[257:265] == b'ustar\x0000', 'only a plain USTAR header is allowed')
            entry = tarfile.TarInfo.frombuf(raw, encoding='utf-8', errors='strict')
            require(entry.type in (tarfile.REGTYPE, tarfile.AREGTYPE) and not entry.sparse,
                    'archive contains a link, extension, or special member')
            require(entry.name.isascii(), 'archive member name must be ASCII')
            return entry
        def padding(size):
            extra = (-size) % 512
            if extra:
                require(exact(extra) == bytes(extra), 'archive padding differs')
        first = header()
        require(first and first.name == 'manifest.json' and first.size <= 2 * 1024 * 1024,
                'evidence manifest is not the first bounded regular file')
        raw = exact(first.size)
        padding(first.size)
        manifest = decode(raw)
        closed(manifest, {'schema', 'descriptor_sha256', 'source_commit', 'main_image_digest', 'files'},
               'faberline.sift-pilot.evidence-manifest.v1')
        require(manifest['descriptor_sha256'] == binding and manifest['source_commit'] == SOURCE and
                manifest['main_image_digest'] == image_digest, 'packed evidence binding differs')
        require(isinstance(manifest['files'], list) and 0 < len(manifest['files']) <= 4096, 'packed file count differs')
        listed, total = {}, 0
        for item in manifest['files']:
            require(isinstance(item, dict) and set(item) == {'relative_path', 'sha256', 'bytes'}, 'packed file fields differ')
            name = item['relative_path']
            require(isinstance(name, str) and artifact_name(name) and name not in listed, 'packed path differs')
            require(type(item['bytes']) is int and 0 <= item['bytes'] <= 256 * 1024 * 1024, 'packed file size differs')
            hash_value(item['sha256'])
            total += item['bytes']
            require(total <= 768 * 1024 * 1024, 'packed evidence exceeds disk limit')
            listed[name] = item
        found = {}
        while True:
            entry = header()
            if entry is None:
                require(exact(512) == bytes(512), 'archive has no second end block')
                # Consume and validate the gzip CRC and all final tar padding.
                trailing = bounded(10240 + 1)
                require(len(trailing) <= 10240 and len(trailing) % 512 == 0 and not any(trailing),
                        'archive has extra data after its end')
                break
            require(entry.name in listed and entry.name not in found and
                    entry.size == listed[entry.name]['bytes'], 'packed member type, name, or size differs')
            target = destination / entry.name
            require(target.resolve().is_relative_to(destination.resolve()), 'packed member escaped root')
            target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            fd = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            h = hashlib.sha256()
            count = 0
            with os.fdopen(fd, 'wb') as output:
                while count < entry.size:
                    chunk = bounded(min(1024 * 1024, entry.size - count))
                    require(bool(chunk), 'packed member is truncated')
                    h.update(chunk)
                    output.write(chunk)
                    count += len(chunk)
            require(h.hexdigest() == listed[entry.name]['sha256'], 'packed member hash differs')
            padding(entry.size)
            found[entry.name] = target
        require(set(found) == set(listed), 'packed evidence is missing files')
        return found

def artifacts(value):
    root = Path(value['artifact_dir'])
    require(root.is_absolute() and root.is_dir() and not root.is_symlink() and
            root.stat().st_mode & 0o777 == 0o700, 'private artifact root differs')
    index_path = root / 'artifact-index.json'
    require(sha(regular(index_path)) == value['artifact_index_sha256'], 'artifact index changed')
    index = read(index_path)
    closed(index, {'schema', 'descriptor_sha256', 'source_commit', 'main_image_digest',
                   'driver_source_commit', 'driver_manifest_sha256', 'files'},
           'faberline.aw.sift-pilot.artifact-index.v2')
    require(isinstance(index['files'], list) and len(index['files']) == 1, 'one exported archive is required')
    require(index['schema'] == 'faberline.aw.sift-pilot.artifact-index.v2' and
            index['descriptor_sha256'] == value['descriptor_sha256'] and index['source_commit'] == SOURCE and
            index['main_image_digest'] == value['main_image_digest'] and
            index['driver_source_commit'] == value['driver_source_commit'] and
            index['driver_manifest_sha256'] == value['driver_manifest_sha256'], 'artifact binding differs')
    listed = {}
    for item in index['files']:
        require(isinstance(item, dict) and set(item) == {'relative_path', 'bytes', 'sha256'}, 'export fields differ')
        require(item['relative_path'] == 'evidence.tar.gz' and type(item['bytes']) is int and
                0 < item['bytes'] <= 64 * 1024 * 1024, 'export name or byte limit differs')
        hash_value(item['sha256'])
        name = Path(item['relative_path'])
        require(not name.is_absolute() and '..' not in name.parts and str(name) not in listed,
                'artifact path differs')
        path = root / name
        for parent in (path, *path.parents):
            require(not parent.is_symlink(), 'artifact path is a symlink')
            if parent == root:
                break
        require(path.resolve().is_relative_to(root.resolve()), 'artifact escaped root')
        require(regular(path).stat().st_size == item['bytes'] and sha(path) == item['sha256'], 'artifact bytes changed')
        listed[str(name)] = path
    return root, listed

def complete(root, files, plan, seconds=1800, rate=100):
    with tempfile.TemporaryDirectory(prefix='sift-private-oracle-') as temp, contextlib.ExitStack() as handles:
        from run_pilot import input_block
        from load_data import compare, digest, encoded
        from pilot_readback import identity
        db = sqlite3.connect(Path(temp) / 'oracle.sqlite')
        handles.callback(db.close)
        db.executescript('PRAGMA cache_size=-8192; CREATE TABLE records(signal TEXT, identity TEXT, value BLOB, '
                         'seen INTEGER DEFAULT 0, event_id TEXT, PRIMARY KEY(signal,identity), UNIQUE(signal,event_id));')
        base = None
        for second in range(seconds):
            name = 'inputs/' + f'{second:06d}.json'
            require(name in files, 'missing sealed producer block')
            block = read(files[name])
            if base is None:
                base = block['start_nanos']
            require(block == input_block(plan['run_id'], second, base, rate, plan['project']), 'producer block differs')
            for signal, rows in block['expected'].items():
                for key, content in rows.items():
                    db.execute('INSERT INTO records(signal,identity,value) VALUES(?,?,?)', (signal, key, encoded(content)))
        db.commit()
        ledger = files['verified.jsonl'].read_bytes().splitlines()
        require(len(ledger) == seconds, 'ack ledger count differs')
        for second, raw in enumerate(ledger):
            row = decode(raw)
            block = read(files['inputs/' + f'{second:06d}.json'])
            require(row['second'] == second and row['offered'] == row['acknowledged'] == rate and
                    row['input_sha256'] == digest(block), 'ack ledger differs')
        sequence, decoded_bytes = 0, 0
        with gzip.open(files['read-responses.jsonl.gz'], 'rb') as source, db:
            while raw := source.readline(17 * 1024 * 1024):
                decoded_bytes += len(raw)
                require(decoded_bytes <= 512 * 1024 * 1024 and sequence < seconds * rate + 10,
                        'raw readback exceeds its total bound')
                require(len(raw) < 17 * 1024 * 1024, 'read response exceeds limit')
                envelope = decode(raw)
                require(envelope['sequence'] == sequence, 'read response sequence differs')
                sequence += 1
                response = envelope['response']
                require(not response.get('partial') and not response.get('warnings') and not response.get('query_id'),
                        'read response is incomplete')
                signal, rows = None, []
                if envelope['path'] == '/api/v1/query':
                    signal = envelope['request']['signal']['kind']
                    if signal == 'logs':
                        rows = response['data']['records']
                    elif signal == 'metrics':
                        for series in response['data']['series']:
                            require(not series.get('overflow'), 'metric series overflow')
                            rows.extend(dict(point, resource=series['resource'], name=series['name'],
                                temporality=series['temporality'], project=series['project'], environment=series['environment'])
                                for point in series['points'])
                    else:
                        raise ValueError('unexpected raw query signal')
                elif envelope['path'].startswith('/api/v1/traces/'):
                    require(not response.get('gaps') and not response.get('cycles'), 'trace read is incomplete')
                    signal, rows = 'traces', response['spans']
                elif envelope['path'] == '/api/v2/query':
                    require(bool(response['data']['result']), 'historical metric expression is empty')
                    continue
                else:
                    raise ValueError('unexpected full-read response path')
                for row in rows:
                    key = identity(row, signal)
                    found = db.execute('SELECT value,seen FROM records WHERE signal=? AND identity=?', (signal, key)).fetchone()
                    require(found and found[1] == 0, 'unexpected or repeated record identity')
                    require(isinstance(row.get('event_id'), str) and bool(row['event_id']), 'physical event identity missing')
                    compare({key: json.loads(found[0])}, [row], signal)
                    db.execute('UPDATE records SET seen=1,event_id=? WHERE signal=? AND identity=?', (row['event_id'], signal, key))
        require(db.execute('SELECT COUNT(*) FROM records WHERE seen=0').fetchone()[0] == 0, 'readback is missing records')
        counts = dict(db.execute('SELECT signal,COUNT(*) FROM records GROUP BY signal'))
        require(counts == {'logs': seconds * rate * 8 // 10, 'metrics': seconds * rate // 10,
                           'traces': seconds * rate // 10}, 'signal totals differ')
        if 'readback.sqlite' in files:
            compare_database_identities(db, files['readback.sqlite'])
        return sum(counts.values())

def compare_database_identities(oracle, path):
    producer = sqlite3.connect(regular(path).resolve().as_uri() + '?mode=ro', uri=True)
    try:
        for signal, identity, event_id in oracle.execute('SELECT signal,identity,event_id FROM records'):
            row = producer.execute('SELECT seen,event_id FROM expected WHERE signal=? AND identity=?',
                                   (signal, identity)).fetchone()
            require(row == (1, event_id), 'SQLite physical identity differs from raw API readback')
    finally:
        producer.close()

def scenarios(root, files, plan):
    result = read(files['scenario-result.json'])
    require(result['schema'] == 'sift.kind-pilot-result/v2' and result['environment'] == 'kind' and result['production_accepted'] is False and
            result['descriptor_sha256'] == plan['descriptor_sha256'] and result['source_commit'] == SOURCE and
            result['gnu_binary_sha256'] == BINARY_SHA and result['verified_items'] == 180000,
            'scenario result binding differs')
    for signal, ceiling in (('logs', 2), ('metrics', 2), ('traces', 1)):
        require(result['query_p95_seconds'][signal] <= ceiling, 'query p95 exceeded limit')
    for index, paced in ((1, 0), (2, 900)):
        pause = None
        for action in ('pause', 'resume_restart'):
            request = read(files[f'control/{index}-{action}-request.json'])
            ack = read(files[f'control/{index}-{action}-ack.json'])
            require(request['restart_index'] == index and request['paced_seconds'] == paced and
                    request['action'] == action and request['pod_uid'] == plan['pod_uid'], 'restart request differs')
            require(request['descriptor_sha256'] == plan['descriptor_sha256'], 'restart descriptor differs')
            require(ack['schema'] == 'faberline.aw.sift-pilot.restart-ack.v1' and ack['ok'] is True and
                    all(ack.get(key) == val for key, val in request.items() if key != 'schema'), 'restart ack differs')
            require(ack['gnu_binary_sha256'] == BINARY_SHA and ack['uid'] == EXPECTED_UID, 'restart bytes/UID differ')
            if action == 'pause':
                require(ack['container_restart_count'] == index - 1 and ack['ready'] is False and
                        ack['new_pid'] == ack['old_pid'], 'pause proof differs')
                pause = ack
            else:
                require(ack['container_restart_count'] == index and ack['ready'] is True and
                        ack['old_pid'] == pause['old_pid'] and ack['new_pid'] != ack['old_pid'], 'container restart proof differs')
    native = read(files['native-records.json'])
    require(len(native['records']) == len(native['expected_raw']) == 5 and
            sorted(row['json_payload']['raw'] for row in native['records'].values()) == sorted(native['expected_raw']),
            'native source bytes differ')
    checkpoints = [read(files[name]) for name in sorted(files) if name.startswith('native-checkpoints/')]
    require([len(row['records']) for row in checkpoints] == [2, 3, 4, 4, 5, 5], 'native checkpoint counts differ')
    previous = {}
    for checkpoint in checkpoints:
        require(all(checkpoint['records'].get(identity) == content for identity, content in previous.items()),
                'acknowledged native record fields changed')
        require(sorted(row['json_payload']['raw'] for row in checkpoint['records'].values()) ==
                sorted(checkpoint['expected_raw']), 'native checkpoint original bytes differ')
        previous = checkpoint['records']
    collectors = [read(path) for name, path in files.items() if name.startswith('collector-') and name.endswith('.json')]
    require(len([row for row in collectors if row['returncode'] != 0]) == 2, 'native outage checks differ')
    accepted = [json.loads(row['stdout'])['accepted'] for row in collectors if row['returncode'] == 0]
    require(sorted(accepted) == [1, 1, 1, 2], 'native replay accepted counts differ')
    state = read(files['control-state.json'])
    scenario = read(files['scenario.json'])
    require(state['saved-queries'] == [scenario['expected_saved_query']] and
            state['alert-rules'] == [scenario['expected_rule']], 'saved query/rule changed')
    groups = state['error-groups']
    require(len(groups) == 1 and groups[0]['id'] == scenario['expected_group_id'] and
            groups[0]['value']['count'] == 2 and groups[0]['value']['status'] == 'open' and
            groups[0]['value']['recurrence_count'] == 1, 'error recurrence differs')
    alerts = state['alerts']
    require(len(alerts) == 1 and alerts[0]['value']['mute_until'] == scenario['expected_mute_until'] and
            alerts[0]['value']['phase'] == 'firing', 'alert mute state differs')
    deliveries = read(files['deliveries.json'])
    require(len(deliveries) == 3 and [row['status'] for row in deliveries] == [503, 200, 200], 'HTTPS retry/recovery differs')
    require(deliveries[0]['payload']['notification_id'] == deliveries[1]['payload']['notification_id'] and
            deliveries[0]['payload_sha256'] == deliveries[1]['payload_sha256'] and
            deliveries[1]['payload']['transition'] == 'firing' and deliveries[2]['payload']['transition'] == 'resolved',
            'notification identity or transition differs')
    require(deliveries[2]['payload']['notification_id'] != deliveries[1]['payload']['notification_id'], 'recovery reused firing ID')
    conditions = [decode(line) for line in files['condition-times.jsonl'].read_bytes().splitlines()]
    firing = next(row for row in conditions if row['value'] == 1)
    recovery = next(row for row in conditions if row['value'] == 0)
    require(0 <= deliveries[1]['received_at'] - firing['started_at'] <= 60 and
            0 <= deliveries[2]['received_at'] - recovery['started_at'] <= 60, 'Webhook latency exceeded 60 seconds')
    permission = read(files['permissions.json'])
    require(permission['collector_manage_put_403']['http_status'] == 403 and
            permission['cross_project_get_403']['http_status'] == 403, 'permission checks differ')

def verify(value):
    closed(value, {'schema', 'phase', 'descriptor_sha256', 'artifact_dir', 'artifact_index_sha256',
                   'expected_items', 'source_commit', 'main_image_digest', 'driver_source_commit',
                   'driver_manifest_sha256'}, 'faberline.aw.sift-pilot.verify-input.v2')
    hash_value(value['descriptor_sha256'])
    hash_value(value['driver_manifest_sha256'])
    require(isinstance(value['driver_source_commit'], str) and re.fullmatch('[0-9a-f]{40}', value['driver_source_commit']), 'driver source differs')
    require(value['phase'] == 'verify' and value['expected_items'] == 180000 and value['source_commit'] == SOURCE and
            value['main_image_digest'] == 'sha256:' + IMAGE_INDEX,
            'verify limits differ')
    root, files = artifacts(value)
    require('evidence.tar.gz' in files, 'packed evidence is missing')
    with tempfile.TemporaryDirectory(prefix='sift-private-unpacked-') as temp:
        root = Path(temp)
        files = unpack_evidence(files['evidence.tar.gz'], root, value['descriptor_sha256'],
                                value['main_image_digest'], value['expected_items'])
        plan = read(files['plan.json'])
        require(plan['source_commit'] == SOURCE and plan['descriptor_sha256'] == value['descriptor_sha256'] and
                plan['main_image_digest'] == value['main_image_digest'] and plan['gnu_binary_sha256'] == BINARY_SHA,
                'plan identity differs')
        observed = complete(root, files, plan)
        require(observed == value['expected_items'], 'observed count differs')
        require(plan['driver_source_commit'] == value['driver_source_commit'] and plan['driver_manifest_sha256'] == value['driver_manifest_sha256'], 'driver provenance differs')
        scenarios(root, files, plan)
        database = check_database(files)
        require(database['histogram_points'] == 9000, 'histogram point count differs')
    names = CHECKS
    return {'schema': 'faberline.aw.sift-pilot.verify-output.v2', 'phase': 'verify',
            'descriptor_sha256': value['descriptor_sha256'], 'source_commit': SOURCE,
            'main_image_digest': value['main_image_digest'], 'observed_items': observed,
            'driver_source_commit': value['driver_source_commit'],
            'driver_manifest_sha256': value['driver_manifest_sha256'],
            'complete_raw_api_results_recomputed': True, 'complete_sqlite_content_checked': True,
            'histogram_points': database['histogram_points'],
            'production_accepted': False, 'gke_accepted': False, 'lifecycle_accepted': False,
            'checks': {name: 'passed' for name in names}}

def check_database(files):
    """Compare the producer database against every independently sealed input."""
    path = regular(files['readback.sqlite'], 256 * 1024 * 1024)
    connection = sqlite3.connect(path.resolve().as_uri() + '?mode=ro', uri=True)
    counts = {'logs': 144000, 'metrics': 18000, 'traces': 18000}
    histograms = 0
    try:
        require(connection.execute('PRAGMA integrity_check').fetchone() == ('ok',), 'readback database is corrupt')
        require(dict(connection.execute('SELECT signal,COUNT(*) FROM expected GROUP BY signal')) == counts,
                'readback database counts differ')
        require(connection.execute("SELECT COUNT(*) FROM expected WHERE seen != 1 OR event_id IS NULL OR event_id = ''").fetchone()[0] == 0,
                'readback contains missing or unverified identities')
        require(not connection.execute('SELECT signal,event_id FROM expected GROUP BY signal,event_id HAVING COUNT(*) > 1').fetchone(),
                'physical identities repeat')
        for second in range(1800):
            block = read(files[f'inputs/{second:06d}.json'])
            for signal, values in block['expected'].items():
                for identity, content in values.items():
                    row = connection.execute('SELECT value,seen FROM expected WHERE signal=? AND identity=?',
                                             (signal, identity)).fetchone()
                    require(row is not None and row[1] == 1 and json.loads(row[0]) == content,
                            'readback database content differs from sealed input')
                    if signal == 'metrics' and 'histogram' in content:
                        histograms += 1
                        histogram = content['histogram']
                        require(sum(histogram['bucket_counts']) == histogram['count'], 'histogram bucket counts differ')
        scenario = read(files['scenario-result.json'])
        require(scenario['largest_producer_delay_seconds'] < 5 and scenario['seconds_written'] == 1800 and
                scenario['offered_items'] == scenario['acknowledged_items'] == scenario['verified_items'] == 180000 and
                scenario['complete_readback'] == {'verified_items': 180000, 'signal_counts': counts, 'input_blocks': 1800},
                'full workload totals or pacing differ')
        return {'histogram_points': histograms, 'signal_counts': counts}
    finally:
        connection.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--input', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    options = parser.parse_args()
    require(not options.output.exists(), 'verification output must be new')
    write(options.output, verify(read(options.input, 16384)))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, OSError, sqlite3.Error) as error:
        raise SystemExit('kind evidence refused: ' + str(error))
