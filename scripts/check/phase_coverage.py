"""Reconcile the phase inventory with resource owners and both CI selectors."""
import collections
import json
import os
from pathlib import Path
import re
import runpy
from pg_leaves import c_leaves
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'scripts/lib'))
from fragments import read_fragments  # noqa: E402

LEDGER = Path('test/mem/owners.tsv')
FUNCTIONS = runpy.run_path('scripts/check/pg-struct.py')['functions']
CALLS = {
    'allocate': r'palloc\w*|repalloc\w*|MemoryContextAlloc\w*|malloc|calloc|realloc|hash_create|tuplesort_begin_\w+|SIFT_REGROW',
    'read': r'ReadBuffer\w*|read_stream_next_buffer|BufFileRead\w*|FileRead\w*|sift_blk_pin|sift_blk_read|sift_ios_next',
    'write': r'BufFileWrite\w*|FileWrite\w*|MarkBufferDirty\w*|sift_xlog_register|XLogInsert',
    'loop': r'for|while|foreach|for_each_\w+|SIFT_RETRY_LOOP',
}
SITES = re.compile(r'\b(?:' + '|'.join(f'(?P<{k}>{v})' for k, v in CALLS.items()) + r')\s*\(')
CALLBACK = re.compile(r'(?:->|\.)\w+\s*=\s*&?(\w+)\s*[,;]|\b\w+_hook\s*=\s*(\w+)\s*;')
SQL = re.compile(r'\b PG_FUNCTION_INFO_V1 \s* \( \s* (\w+) \s* \)', re.X)
SYMBOL = re.compile(r'\b(?:(sift_phase_visit)\s*\(\s*)?sift_resource_id\(\s*(\w+)\s*,\s*(\w+)\s*,\s*(\w+)\s*\)')


def discover(sources):
    callbacks, exports, functions = collections.defaultdict(set), collections.defaultdict(set), {}
    local = set()
    for path, text in sources.items():
        if path.endswith(('_test.c', '/test.c')) or 'test' in Path(path).parts:
            continue
        text = re.sub(r'''"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*' ''', '', text, flags=re.X)
        for a, b in CALLBACK.findall(text):
            callbacks[a or b].add(path)
        local.update(path + '@' + name for name in re.findall(r'^static [^;{}()]+?\b(\w+)\s*\(', text, re.M))
        for name in SQL.findall(text):
            exports[name].add(path)
        for name, _, _, lines in FUNCTIONS(text):
            if name.startswith('sift_test_'):
                continue
            body = '\n'.join(lines)
            sites = collections.Counter(m.lastgroup for m in SITES.finditer(body))
            key = path + '@' + name
            counts, ids = functions.setdefault(key, (collections.Counter(), []))
            counts.update(sites)
            ids.extend(SYMBOL.findall(body))
    for owner, (sites, ids) in functions.items():
        path, name = owner.split('@')
        if name in callbacks and (owner not in local or path in callbacks[name]):
            sites['callback'] = 1
        if name in exports and (owner not in local or path in exports[name]):
            sites['sql'] = 1
        if sites or ids:
            yield owner, sites, ids


def ledger(owners):
    grouped = collections.defaultdict(list)
    for owner, sites in sorted(owners.items()):
        path, name = owner.split('@')
        calls = ' '.join(k if n == 1 else f'{k}*{n}' for k, n in sorted(sites.items()))
        grouped[path, calls].append(name)
    for (path, calls), names in sorted(grouped.items()):
        yield '\t'.join((path, calls, ' '.join(names)))


def entries(lines):
    for line in lines:
        path, calls, names = line.split('\t')
        for name in names.split():
            yield f'{path}@{name} {calls}'


def dispatch(plan):
    jobs = set()
    for line in plan.splitlines():
        fields = line.split()
        if fields[0].startswith('installcheck-batch'):
            jobs.update('installcheck-' + test for test in fields[fields.index('regress') + 1:])
        else:
            jobs.add(fields[0])
    return jobs


def paths_of(phase):
    return {phase['entry'], *phase['owners'], *(r['site'] for r in phase['resources'])}


def bindings(schema, outputs, jobs):
    cases, rows = set(), set()
    fragments = {}
    for file in Path('bounds').rglob('*.bounds.def'):
        phase = json.loads(file.read_text())
        fragments[phase['operation'] + '.' + phase['phase']] = str(file)
    for phase in schema['phases']:
        case, fixture, key = phase['case'], phase['fixture'], phase['id']
        if case in cases:
            raise ValueError(f'{key}: duplicate binding {case}: give each phase its own case')
        cases.add(case)
        if not all(phase[k] for k in ('path', 'oracle', 'axis', 'variant', 'inputs')):
            raise ValueError(f'{key}: specify the engine, oracle, varied input and variant for {case}')
        job = fixture.replace('test/sql/', 'installcheck-').replace('test/t/', 'tap-shell-').rsplit('.', 1)[0]
        if job not in jobs:
            raise ValueError(f'{key}: missing dispatch for {job}: register {fixture} in the CI plan')
        paths = {fixture, fragments[key], *outputs, 'scripts/gen/limits.sh', 'scripts/gen/bounds.py',
                 'include/core/limits.h', 'postgres/rt/session.c', 'include/core/cachebudget.h', 'postgres/include/core/ffi.h', 'postgres/rt/sql.c'}
        if fixture.startswith('test/sql/'):
            paths.add(fixture.replace('test/sql/', 'test/expected/').replace('.sql', '.out'))
        for s in paths_of(phase):
            rel = s.split('@')[0]
            for cand in ('include/' + rel, 'postgres/include/' + rel, 'postgres/' + rel):
                if os.path.exists(cand):
                    paths.add(cand)
        rows.update((path, job, key) for path in paths)
    return ''.join('\t'.join(row) + '\n' for row in sorted(rows))


def check(schema, outputs, sources, list_only, read_fixture, report=False):
    env = dict(os.environ, SIFT_CI_PG_MAJOR='18')
    for var in ('SIFT_CI_JOBS', 'SIFT_CI_AFFECTED', 'SIFT_CI_SHARD', 'SIFT_CI_SKIP', 'SIFT_FORMAT'):
        env.pop(var, None)
    plan = subprocess.check_output(['scripts/ci.sh', '--plan', 'quick'], env=env, text=True)
    replay = bindings(schema, outputs, dispatch(plan))
    subprocess.run(['bash', 'scripts/ci/areas.sh', '--replay', 'scripts/ci/areas.tsv'], input=replay, text=True, check=True)
    sources = {path: c_leaves(text) for path, text in sources.items()}
    owners = {owner: (sites, ids) for owner, sites, ids in discover(sources)}
    declared, covered, errors = set(), set(), []
    debt = collections.defaultdict(collections.Counter)
    observations = collections.defaultdict(set)
    for owner, (_, calls) in owners.items():
        for call in calls:
            observations[call].add(owner)
    for phase in schema['phases']:
        key = phase['id']
        declared.update(paths_of(phase))
        fixture = read_fixture(phase['fixture'])
        migrated = key in fixture and 'sift.resource_usage' in fixture
        checks_visits = (f"'{key}'" in fixture and 'sift._test_phases(' in fixture and 'backend_visits' in fixture
                         and re.search(r"\bunit\s*=\s*'count'", fixture))
        missing = []
        for r in phase['resources']:
            owner = r['site']
            owner_file, owner_fn = owner.split('@', 1)
            owner_live = (owner_file in sources and
                          re.search(r'^' + re.escape(owner_fn) + r'\s*\([^;{}]*\)\s*\{', sources[owner_file], re.M) is not None)
            visit = r['role'] == 'visit'
            verified = migrated or (visit and checks_visits and f"'{r['id']}'" in fixture)
            call = ('sift_phase_visit' if visit else '', key.replace('.', '_'), r['id'].replace('.', '_'), r['unit'])
            if owner not in observations[call]:
                missing.append(r['id'])
            if not owner_live:
                continue
            if not (migrated or visit):
                debt[owner][key + '.' + r['id']] = 1
            elif owner not in observations[call] and not (Path('rust').is_dir() and observations[call]):
                errors.append(f'{owner}: bind {call} at its declared owner, found {sorted(observations[call])}')
            elif verified:
                if r['id'] not in fixture or r['unit'] not in fixture:
                    errors.append(f'{owner}: verify {call} in {phase["fixture"]}')
                else:
                    covered.add(owner)
        if report and not list_only:
            print(f"{key}: {phase['case']} {phase['fixture']} missing={','.join(missing) or '-'}")
    for owner, (sites, _) in owners.items():
        if owner not in covered:
            debt[owner].update(sites)
    rows = ledger(debt)
    if list_only:
        print('\n'.join(rows))
        return errors
    if report:
        counts = collections.defaultdict(collections.Counter)
        for owner in set(owners) | declared:
            parts = owner.split('/')
            family = parts[1].split('_')[0]
            module = parts[0] + '/' + family if family in ('f1', 'f2') else parts[0]
            counts[module]['discovered'] += 1
            counts[module]['covered' if owner in covered else 'partial' if owner in declared else 'missing'] += 1
        for module, n in sorted(counts.items()):
            print(module, *(f'{k}={n[k]}' for k in ('discovered', 'covered', 'partial', 'missing')))
    actual = set(entries(rows))
    prior = list(entries(read_fragments(LEDGER).splitlines()))
    if len(set(prior)) != len(prior):
        errors.append(f'{LEDGER}: remove duplicate owners')
    for row in sorted(actual - set(prior)):
        errors.append(f'{row}: classify and instrument the new resource owner and bind its test')
    for row in sorted(set(prior) - actual):
        errors.append(f'{row}: retire the stale resource exemption from {LEDGER}')
    return errors


def selftest():
    sample = {'agg/path.c': 'route(void)\n{\n  while (active) palloc(32);\n}\n',
              'core/hooks.c': 'am->ambuild = route; PG_FUNCTION_INFO_V1(route);'}
    sample['agg/other.c'] = 'static void\nroute(void)\n{\n}\n'
    for loop in ('SIFT_RETRY_LOOP(attempt, 2)',):
        sample['agg/path.c'] = 'route(void)\n{\n  ' + loop + ' palloc(32);\n}\n'
        assert next(discover(sample))[1]['loop'] == 1
    leaf = c_leaves('SIFT_PG_LEAF(read_row, (SiftErrBuf *err)) {\n palloc(32);\n} SIFT_PG_END')
    assert list(discover({'agg/row.c': leaf})) == [('agg/row.c@read_row', {'allocate': 1}, [])]
    owner, = discover(sample)
    assert owner == ('agg/path.c@route', {'loop': 1, 'allocate': 1, 'callback': 1, 'sql': 1}, [])
    moved = {'agg/moved.c': sample['agg/path.c'], 'core/hooks.c': sample['core/hooks.c']}
    assert next(discover(moved))[0] != owner[0]
    assert not list(discover({'core/hooks.c': sample['core/hooks.c']}))
    readings = {'agg/path.c': 'route(void)\n{\n  sift_resource_id(op, work, rows);\n  sift_phase_visit(sift_resource_id(op, work, rows));\n}\n'}
    assert set(next(discover(readings))[2]) == {('', 'op', 'work', 'rows'), ('sift_phase_visit', 'op', 'work', 'rows')}
    assert dispatch('installcheck-batch1 installcheck pool pgtest.sh regress a b') == {'installcheck-a', 'installcheck-b'}
    fixture = 'test/sql/agg/case.sql'
    case = dict(operation='test', phase='read', fixture=fixture, case='group/read', path='Sift', oracle='rows',
                axis='rows', variant='local', inputs={'n': 'rows'})
    case['id'] = case['operation'] + '.' + case['phase']
    try:
        bindings({'phases': [case]}, [], set())
    except ValueError as error:
        assert 'missing dispatch' in str(error)
    else:
        raise AssertionError('accepted missing fixture dispatch')
