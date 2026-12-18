#!/usr/bin/env python3
"""Deterministic structural performance regression gate for Format 2 (f2-perf-gate)."""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
CASES_DIR = HERE / 'cases'
DEFAULT_GEN = HERE / 'gen.sql'
DEFAULT_BOUNDS = HERE / 'bounds.tsv'

SESSION_PREAMBLE = """\
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = {workers};
SET work_mem = '64MB';
SET effective_cache_size = '4GB';
SET seq_page_cost = 1.0;
SET random_page_cost = 4.0;
SET cpu_tuple_cost = 0.01;
SET extra_float_digits = -3;
SET TimeZone = 'UTC';
SET sift.enable_agg = on;
"""

ALLOWED_REFUSAL_SLUGS = {'cost'}


def run_cmd(cmd: list[str], input_text: str | None = None, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, input=input_text, capture_output=True, text=True, env=env)


def psql_exec(db: str, sql: str, env: dict[str, str]) -> str:
    r = run_cmd(['psql', '-X', '-q', '-A', '-t', '-v', 'ON_ERROR_STOP=1', '-d', db], input_text=sql, env=env)
    if r.returncode != 0:
        raise RuntimeError(f'psql failed ({r.returncode}): {r.stderr.strip()}\nSQL head: {sql[:300]}')
    return r.stdout


def parse_cases() -> list[dict[str, str]]:
    cases: list[dict[str, str]] = []
    for path in sorted(CASES_DIR.glob('*.sql')):
        text = path.read_text(encoding='utf-8')
        cur_name: str | None = None
        setup: list[str] = []
        teardown: list[str] = []
        body: list[str] = []

        def flush() -> None:
            nonlocal cur_name, setup, teardown, body
            sql = '\n'.join(body).strip()
            if cur_name and sql:
                cases.append({
                    'file': path.name,
                    'name': cur_name,
                    'setup': '\n'.join(setup),
                    'teardown': '\n'.join(teardown),
                    'sql': sql.rstrip(';').strip(),
                })
            cur_name = None
            setup = []
            teardown = []
            body = []

        for line in text.splitlines():
            m_name = re.match(r'^--\s*name:\s*(\S+)\s*$', line)
            if m_name:
                flush()
                cur_name = m_name.group(1)
                continue
            if cur_name is None:
                continue
            m_setup = re.match(r'^--\s*setup:\s*(.+)$', line)
            if m_setup:
                setup.append(m_setup.group(1).strip())
                continue
            m_td = re.match(r'^--\s*teardown:\s*(.+)$', line)
            if m_td:
                teardown.append(m_td.group(1).strip())
                continue
            if line.strip().startswith('--'):
                continue
            body.append(line)
        flush()
    return cases


def walk_nodes(node: dict) -> list[dict]:
    out = [node]
    for child in node.get('Plans', ()):
        out.extend(walk_nodes(child))
    return out


def extract_explain(doc: dict) -> dict:
    planning, root = doc['Planning'], doc['Plan']
    nodes = [n for n in walk_nodes(root) if n['Actual Loops'] > 0]
    providers = list(dict.fromkeys(n['Custom Plan Provider'] for n in nodes if n['Node Type'] == 'Custom Scan'))
    aggregates = [n.get('Sift', {}) for n in nodes if n.get('Custom Plan Provider') == 'Sift Aggregate']
    memory = [a.get('I/O and Memory', {}) for a in aggregates]
    granules = [a.get('Granules', {}) for a in aggregates]
    scopes = [n for n in nodes if n.get('Custom Plan Provider') == 'Sift Scope Scan']
    vet = scopes + [a['Scope Work'] for a in aggregates if 'Scope Work' in a]
    errors = []

    def metric(rows, key, reduce=sum):
        if not rows:
            return None
        if any(type(row.get(key)) is not int or row[key] < 0 for row in rows):
            errors.append(f'{key} unavailable: publish a nonnegative counter on every executed node')
            return None
        return reduce(row[key] for row in rows)

    for a, g in zip(aggregates, granules):
        if 'Execution Fallback' in a:
            errors.append(f"unexpected fallback: {a['Execution Fallback']}")
        slabs = a.get('Storage Parts', {}).get('Write Buffer Slabs Read', 0)
        if not (g.get('Scanned') or g.get('Answered From Stored Aggregates') or slabs):
            errors.append('empty scan: exercise the aggregate on nonempty granules')
    workers = []
    for n in nodes + [a.get('Execution', {}) for a in aggregates]:
        if 'Workers Planned' in n or 'Workers Launched' in n:
            planned = metric([n], 'Workers Planned')
            launched = metric([n], 'Workers Launched')
            workers.append((planned, launched))
            if planned is not None and launched is not None and launched > planned:
                errors.append(f'workers {planned}/{launched}: verify the actual launch')
            if n.get('Node Type') in ('Gather', 'Gather Merge') and launched is not None:
                for child in n['Plans']:
                    if child.get('Parallel Aware') and child.get('Custom Plan Provider') == 'Sift Aggregate':
                        ids = sorted(w['Worker Number'] for w in child.get('Workers', []) if w['Actual Loops'] > 0)
                        if ids != list(range(launched)):
                            errors.append(f'workers {ids}: report every launched aggregate worker')
    for io in memory:
        peak = io.get('Peak Memory')
        budget = metric([io], 'Memory Budget')
        if peak == 0:
            errors.append('Peak Memory unavailable: measure the executed aggregate')
        if budget == 0:
            errors.append('Memory Budget unavailable: measure the aggregate grant')
        if type(peak) is int and budget is not None and peak > budget:
            errors.append(f'Peak Memory {peak} exceeds Memory Budget {budget} bytes')
    def blocks_sum(row):
        hit = metric([row], 'Shared Hit Blocks')
        read = metric([row], 'Shared Read Blocks')
        return None if hit is None or read is None else hit + read

    def pruned_sum(rows):
        if not rows:
            return None
        total = 0
        for row in rows:
            for k, v in row.items():
                if k.startswith('Pruned By '):
                    if type(v) is not int or v < 0:
                        errors.append(f'{k} unavailable: publish a nonnegative counter on every executed node')
                        return None
                    total += v
        return total

    return {
        'errors': errors,
        'workers': workers,
        'plan_blks': blocks_sum(planning),
        'exec_blks': blocks_sum(root),
        'temp_read': metric([planning, root], 'Temp Read Blocks'),
        'temp_written': metric([planning, root], 'Temp Written Blocks'),
        'providers': providers,
        'scope_kept': metric([n for n in nodes if 'Scope Granules Kept' in n], 'Scope Granules Kept'),
        'scope_total': metric([n for n in nodes if 'Scope Granules Total' in n], 'Scope Granules Total'),
        'grans_scanned': metric([g for a, g in zip(aggregates, granules)
                                 if g or not a.get('Storage Parts', {}).get('Write Buffer Slabs Read')], 'Scanned'),
        'grans_pruned': pruned_sum(granules),
        'heap_vet_rows': metric(vet, 'Rows Checked Against Heap'),
        'peak_mem': metric(memory, 'Peak Memory', max),
        'aio_batches': metric(memory, 'Async Read Batches'),
        'spills': metric(memory, 'Spill Count'),
        'spill_bytes': metric(memory, 'Spill Bytes'),
    }


def sql_literal(s: str) -> str:
    return "'" + s.replace("'", "''") + "'"


def run_case(db: str, case: dict[str, str], env: dict[str, str], workers: int) -> dict[str, object]:
    sql = case['sql']
    setup = case['setup']
    teardown = case['teardown']
    explain_opts = 'ANALYZE, BUFFERS, VERBOSE, TIMING OFF, FORMAT JSON'
    script = '\n'.join([
        SESSION_PREAMBLE.format(workers=workers),
        setup,
        "SELECT '__COLD_BEGIN__';",
        f'EXPLAIN ({explain_opts}) {sql};',
        "SELECT '__WARM_BEGIN__';",
        f'EXPLAIN ({explain_opts}) {sql};',
        "SELECT '__WHY_BEGIN__';",
        f"SELECT coalesce(jsonb_agg(jsonb_build_object('arm', arm, 'used', used, 'slug', slug, 'reason', reason)), '[]'::jsonb)::text FROM sift.explain_why({sql_literal(sql)});",
        "SELECT '__ON_BEGIN__';",
        f'CREATE TEMP TABLE r_on AS {sql};',
        'SET sift.enable_agg = off;',
        'SET sift.enable_scan = off;',
        f'CREATE TEMP TABLE r_off AS {sql};',
        'SELECT json_build_array((SELECT count(*) FROM r_on), NOT EXISTS ('
        '(TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)));',
        'DROP TABLE r_on, r_off;',
        'RESET sift.enable_agg;',
        'RESET sift.enable_scan;',
        teardown,
    ])
    out = psql_exec(db, script, env)

    def section(tag: str, next_tag: str | None) -> str:
        _, _, rest = out.partition(tag + '\n')
        if next_tag is not None:
            rest, _, _ = rest.partition(next_tag + '\n')
        return rest.strip()

    cold_json = json.loads(section('__COLD_BEGIN__', '__WARM_BEGIN__'))[0]
    warm_json = json.loads(section('__WARM_BEGIN__', '__WHY_BEGIN__'))[0]
    why_rows = json.loads(section('__WHY_BEGIN__', '__ON_BEGIN__'))
    n_rows, parity = json.loads(section('__ON_BEGIN__', None))
    cold = extract_explain(cold_json)
    warm = extract_explain(warm_json)

    return {
        'name': case['name'],
        'cold': cold,
        'warm': warm,
        'why': why_rows,
        'parity': parity,
        'n_rows': n_rows,
    }


def load_bounds(path: Path) -> dict[str, dict[str, str]]:
    bounds: dict[str, dict[str, str]] = {}
    headers: list[str] | None = None
    for raw in path.read_text(encoding='utf-8').splitlines():
        line = raw.strip()
        if not line:
            continue
        if line.startswith('#'):
            if headers is None and '\t' in line:
                headers = [c.strip() for c in line.lstrip('#').strip().split('\t')]
            continue
        cols = [c.strip() for c in raw.split('\t')]
        if headers is None:
            raise RuntimeError(f'{path}: missing header row')
        if len(cols) != len(headers):
            raise RuntimeError(f'{path}: expected {len(headers)} columns, got {len(cols)}: {raw}')
        row = dict(zip(headers, cols))
        if row['case'] in bounds:
            raise ValueError(f"{path}: duplicate bounds for {row['case']}: keep one declaration")
        bounds[row['case']] = row
    return bounds


def check_case(res: dict[str, object], bound: dict[str, str]) -> list[str]:
    errs: list[str] = []
    cold = res['cold']
    warm = res['warm']
    why = res['why']
    assert isinstance(cold, dict) and isinstance(warm, dict) and isinstance(why, list)

    if not res['parity']:
        errs.append('parity mismatch vs sift.enable_agg=off')

    req_prov = bound['provider']
    if not res['n_rows']:
        errs.append('empty result: exercise the nonempty fixture')
    if cold['workers'] != warm['workers']:
        errs.append('workers: keep the launch topology fixed across cold and warm trials')
    for label, trial in [('cold', cold), ('warm', warm)]:
        errs.extend(f'{label} {error}' for error in trial['errors'])
        if req_prov != '-' and not set(req_prov.split('|')).intersection(trial['providers']):
            errs.append(f"{label} provider {trial['providers']}: exercise {req_prov}")
        for key in ('temp_read', 'temp_written', 'spills', 'spill_bytes'):
            val = trial[key]
            if val is None:
                if key in ('temp_read', 'temp_written') or 'Sift Aggregate' in trial['providers']:
                    errs.append(f'{label} {key} unavailable: publish a nonnegative counter')
            elif type(val) is not int or val < 0:
                errs.append(f'{label} {key}={val!r}: publish a nonnegative counter')
            elif val:
                errs.append(f'{label} {key}={val}: expected no spill')
        for key, limit in [('plan_blks', label + '_plan_max'), ('exec_blks', label + '_exec_max'),
                           ('scope_kept', 'scope_kept_max'), ('heap_vet_rows', 'heap_vet_max'),
                           ('peak_mem', 'peak_mem_max'), ('aio_batches', 'aio_max')]:
            actual = trial[key]
            if bound[limit] == '-':
                continue
            try:
                cap = int(bound[limit])
            except ValueError:
                errs.append(f'{label} {limit}={bound[limit]!r}: invalid integer bound')
                continue
            if cap < 0:
                errs.append(f'{label} {limit}={bound[limit]!r}: invalid integer bound')
                continue
            if actual is None:
                if cap or key in ('plan_blks', 'exec_blks') or (key in ('peak_mem', 'aio_batches') and 'Sift Aggregate' in trial['providers']):
                    errs.append(f'{label} {key} unavailable: instrument the required provider')
            elif type(actual) is not int or actual < 0:
                errs.append(f'{label} {key}={actual!r}: publish a nonnegative counter')
            elif actual > cap:
                errs.append(f'{label} {key}={actual}: required max {bound[limit]}')

        if bound['min_pruned_pct'] != '-':
            try:
                min_pct = float(bound['min_pruned_pct'])
            except ValueError:
                errs.append(f"{label} invalid min_pruned_pct={bound['min_pruned_pct']!r}")
            else:
                if not (0.0 <= min_pct <= 100.0):
                    errs.append(f"{label} invalid min_pruned_pct={bound['min_pruned_pct']!r}")
                else:
                    scanned, pruned = trial['grans_scanned'], trial['grans_pruned']
                    if (type(scanned) is not int or type(pruned) is not int
                            or scanned < 0 or pruned < 0):
                        errs.append(f'{label} pruning unavailable: scanned={scanned}, pruned={pruned}')
                    elif scanned + pruned == 0:
                        errs.append(f'{label} pruning denominator is zero: scanned={scanned}, pruned={pruned}')
                    elif pruned * 100 < min_pct * (scanned + pruned):
                        errs.append(f'{label} pruning below minimum: scanned={scanned}, pruned={pruned}')

    # Check sift.explain_why unexpected refusals
    allowed_refusals = set()
    if bound['allow_refusals'] != '-':
        allowed_refusals |= {s.strip() for s in bound['allow_refusals'].split(',') if s.strip()}
    used_arms = [w['arm'] for w in why if w.get('used')]
    has_sift_provider = bool(warm['providers'])
    if req_prov != '-' and not used_arms and not has_sift_provider:
        errs.append(f'sift.explain_why reports no used arm: {why}')
    unexpected = []
    for w in why:
        if w.get('used'):
            continue
        arm = str(w.get('arm', ''))
        slug = str(w.get('slug', ''))
        if slug in ALLOWED_REFUSAL_SLUGS and (used_arms or has_sift_provider):
            continue
        if f'{arm}:{slug}' in allowed_refusals or slug in allowed_refusals:
            continue
        unexpected.append(f'{arm}:{slug}')
    if unexpected:
        errs.append(f'unexpected explain_why refusals: {", ".join(unexpected)}')

    return errs


def selftest(bounds):
    name = '10_scan_star_dim_join'
    bound = bounds[name]
    blocks = {'Shared Hit Blocks': 1, 'Shared Read Blocks': 0, 'Temp Read Blocks': 0, 'Temp Written Blocks': 0}
    memory = {'Peak Memory': int(bound['peak_mem_max']), 'Memory Budget': 1 << 20,
              'Async Read Batches': 0, 'Spill Count': 0, 'Spill Bytes': 0}
    aggregate = {'I/O and Memory': memory, 'Execution': {}, 'Granules': {'Scanned': 1},
                 'Scope Work': {'Rows Checked Against Heap': 0}}
    node = dict(blocks, **{'Node Type': 'Custom Scan', 'Custom Plan Provider': 'Sift Aggregate',
                          'Actual Loops': 1, 'Scope Granules Kept': 1, 'Sift': aggregate})

    def extract():
        return extract_explain({'Planning': blocks, 'Plan': node})

    good = extract()
    result = dict(name=name, cold=good, warm=good, parity=True, why=[], n_rows=1)
    assert not check_case(result, bound)
    for owner, key, value, reason in [
        (memory, 'Peak Memory', None, 'unavailable'),
        (memory, 'Peak Memory', 0, 'unavailable'),
        (memory, 'Memory Budget', 0, 'unavailable'),
        (memory, 'Spill Count', None, 'unavailable'),
        (memory, 'Spill Count', 1, 'spills'),
        (memory, 'Peak Memory', memory['Peak Memory'] + 1, 'peak_mem'),
        (aggregate['Granules'], 'Scanned', 0, 'empty scan'),
        (node, 'Custom Plan Provider', 'Other', 'provider'),
        (node, 'Actual Loops', 0, 'provider'),
        (node, 'Temp Read Blocks', 1, 'temp_read'),
        (node, 'Temp Written Blocks', 1, 'temp_written'),
        (aggregate, 'Execution', {'Workers Planned': 2}, 'Workers Launched'),
    ]:
        before, owner[key] = owner[key], value
        for label in ('cold', 'warm'):
            errors = check_case(dict(result, **{label: extract()}), bound)
            assert any(label in e and reason in e for e in errors), (name, key, errors)
        owner[key] = before
    gather = dict(blocks, **{'Node Type': 'Gather', 'Actual Loops': 1, 'Workers Planned': 2,
                             'Workers Launched': 1, 'Plans': [node]})
    node['Parallel Aware'] = True
    node['Workers'] = [{'Worker Number': 0, 'Actual Loops': 1}]
    doc = {'Planning': blocks, 'Plan': gather}
    assert not extract_explain(doc)['errors']
    node['Workers'].clear()
    assert any('every launched' in e for e in extract_explain(doc)['errors'])

    # Active pruning denominator, equality, missing, invalid, and dash checks.
    def prune_trial(granules_dict, storage_parts=None):
        agg = {'I/O and Memory': dict(memory), 'Execution': {}, 'Granules': granules_dict,
               'Scope Work': {'Rows Checked Against Heap': 0}}
        if storage_parts is not None:
            agg['Storage Parts'] = storage_parts
        n = dict(blocks, **{'Node Type': 'Custom Scan', 'Custom Plan Provider': 'Sift Aggregate',
                            'Actual Loops': 1, 'Scope Granules Kept': 1, 'Sift': agg})
        return extract_explain({'Planning': blocks, 'Plan': n})

    for pct, g_dict, s_parts, expected_err in [
        ('50', {'Scanned': 0, 'Answered From Stored Aggregates': 5}, None, 'denominator is zero'),
        ('50', {'Scanned': 0}, {'Write Buffer Slabs Read': 3}, 'denominator is zero'),
        ('0', {'Scanned': 0, 'Answered From Stored Aggregates': 5}, None, 'denominator is zero'),
        ('50', {'Scanned': 3, 'Pruned By Zone': 2}, None, 'pruning below minimum'),
        ('50', {'Scanned': 2, 'Pruned By Zone': None}, None, 'unavailable'),
        ('50', {'Scanned': 2, 'Pruned By Zone': -1}, None, 'unavailable'),
        ('50', {'Scanned': 2, 'Pruned By Zone': True}, None, 'unavailable'),
        ('50', {}, {'Write Buffer Slabs Read': 3}, 'unavailable'),
        ('-1', {'Scanned': 2, 'Pruned By Zone': 2}, None, 'invalid min_pruned_pct'),
        ('101', {'Scanned': 2, 'Pruned By Zone': 2}, None, 'invalid min_pruned_pct'),
        ('nan', {'Scanned': 2, 'Pruned By Zone': 2}, None, 'invalid min_pruned_pct'),
        ('abc', {'Scanned': 2, 'Pruned By Zone': 2}, None, 'invalid min_pruned_pct'),
        ('50', {'Scanned': 2, 'Pruned By Zone': 2}, None, None),
        ('0', {'Scanned': 2}, None, None),
        ('-', {'Scanned': 0, 'Answered From Stored Aggregates': 5}, None, None),
    ]:
        t = prune_trial(g_dict, s_parts)
        b_prune = dict(bound, min_pruned_pct=pct)
        errs = check_case(dict(result, cold=t, warm=t), b_prune)
        if expected_err is None:
            assert not errs, (pct, g_dict, errs)
        else:
            for label in ('cold', 'warm'):
                assert any(label in e and expected_err in e for e in errs), (pct, g_dict, label, errs)

    # Cold/warm counter validation: missing, negative, non-int, and distinct cold/warm bounds.
    for key in ('plan_blks', 'exec_blks', 'temp_read', 'temp_written', 'spills', 'spill_bytes', 'peak_mem', 'aio_batches'):
        for bad_val in (None, -1, True):
            for label in ('cold', 'warm'):
                bad_trial = dict(good, **{key: bad_val})
                errs = check_case(dict(result, **{label: bad_trial}), bound)
                assert any(label in e and key in e for e in errs), (key, bad_val, label, errs)
    for bad_blocks in ({'Shared Hit Blocks': None, 'Shared Read Blocks': 0, 'Temp Read Blocks': 0, 'Temp Written Blocks': 0},
                       {'Shared Hit Blocks': -1, 'Shared Read Blocks': 0, 'Temp Read Blocks': 0, 'Temp Written Blocks': 0}):
        ex_bad = extract_explain({'Planning': bad_blocks, 'Plan': node})
        assert ex_bad['plan_blks'] is None and any('Shared Hit Blocks' in e for e in ex_bad['errors']), ex_bad

    # All 32 bounds: exact equality, cold/warm overrun, and provider-specific 0 vs '-' semantics.
    assert len(bounds) == 32, len(bounds)
    for case_name, b in bounds.items():
        prov = b['provider'].split('|')[0]
        is_agg = prov == 'Sift Aggregate'

        def make_trial(prefix):
            return {
                'errors': [],
                'workers': [],
                'plan_blks': int(b[prefix + '_plan_max']),
                'exec_blks': int(b[prefix + '_exec_max']),
                'temp_read': 0,
                'temp_written': 0,
                'providers': [prov],
                'scope_kept': None if b['scope_kept_max'] == '-' else int(b['scope_kept_max']),
                'scope_total': None,
                'grans_scanned': 1 if is_agg else None,
                'grans_pruned': 0 if is_agg else None,
                'heap_vet_rows': None if b['heap_vet_max'] == '-' or (not is_agg and int(b['heap_vet_max']) == 0) else int(b['heap_vet_max']),
                'peak_mem': int(b['peak_mem_max']) if is_agg else None,
                'aio_batches': int(b['aio_max']) if is_agg else None,
                'spills': 0 if is_agg else None,
                'spill_bytes': 0 if is_agg else None,
            }

        cold_t, warm_t = make_trial('cold'), make_trial('warm')
        base_res = dict(name=case_name, cold=cold_t, warm=warm_t, parity=True, why=[], n_rows=1)
        assert not check_case(base_res, b), (case_name, check_case(base_res, b))

        # Cold-only and warm-only overruns fail on the exact trial.
        for prefix, key in (('cold', 'plan_blks'), ('cold', 'exec_blks'), ('warm', 'plan_blks'), ('warm', 'exec_blks')):
            over = dict(base_res[prefix], **{key: base_res[prefix][key] + 1})
            errs = check_case(dict(base_res, **{prefix: over}), b)
            assert any(prefix in e and key in e for e in errs), (case_name, prefix, key, errs)
            other = 'warm' if prefix == 'cold' else 'cold'
            assert not any(other in e for e in errs), (case_name, prefix, key, errs)

        # Provider-specific zero vs dash semantics: Sift Aggregate with aio_max=0 still requires aio_batches.
        if is_agg and b['aio_max'] == '0':
            errs = check_case(dict(base_res, warm=dict(warm_t, aio_batches=None)), b)
            assert any('warm' in e and 'aio_batches' in e and 'unavailable' in e for e in errs), (case_name, errs)
        if b['scope_kept_max'] == '-':
            assert not check_case(dict(base_res, warm=dict(warm_t, scope_kept=999999)), b), case_name

    print('f2-perf-gate selftest: ok')


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--selftest', action='store_true')
    ap.add_argument('--db', default=os.environ.get('F2_PERF_DB', 'f2_perf_gate'))
    ap.add_argument('--gen', type=Path, default=DEFAULT_GEN)
    ap.add_argument('--bounds', type=Path, default=DEFAULT_BOUNDS)
    ap.add_argument('--no-load', action='store_true')
    ap.add_argument('--keep-db', action='store_true')
    ap.add_argument('--measure', action='store_true', help='print measured metrics without failing on missing bounds')
    ap.add_argument('--only', default='', help='regex filter on case names')
    ap.add_argument('--workers', type=int, default=0, help='max_parallel_workers_per_gather of the sessions: the bounds hold at 0, so a parallel run goes with --measure (its plans and parity)')
    args = ap.parse_args()

    cases = parse_cases()
    names = [c['name'] for c in cases]
    if len(set(names)) != len(names):
        raise ValueError('duplicate SQL case: give each statement a unique name')
    bounds = load_bounds(args.bounds) if not args.measure else {}
    if not args.measure and set(names) - bounds.keys():
        raise ValueError(f'missing case bounds: {sorted(set(names) - bounds.keys())}')
    if bounds.keys() - set(names):
        raise ValueError(f'missing SQL dispatch: {sorted(bounds.keys() - set(names))}')
    if args.selftest:
        selftest(bounds)
        return 0
    if args.only:
        rx = re.compile(args.only)
        cases = [c for c in cases if rx.search(c['name'])]
    if not cases:
        print('ERROR: no cases matched', file=sys.stderr)
        return 2

    env = dict(os.environ)
    env.setdefault('PGUSER', 'postgres')
    env.setdefault('LC_ALL', 'C')

    t0 = time.monotonic()
    if not args.no_load:
        r = run_cmd(['psql', '-X', '-q', '-v', 'ON_ERROR_STOP=1', '-d', 'postgres',
                     '-c', f'DROP DATABASE IF EXISTS {args.db} WITH (FORCE)',
                     '-c', f'CREATE DATABASE {args.db}'], env=env)
        if r.returncode != 0:
            print(f'ERROR creating database {args.db}: {r.stderr}', file=sys.stderr)
            return 2
        r = run_cmd(['psql', '-X', '-q', '-v', 'ON_ERROR_STOP=1', '-d', args.db,
                     '-c', 'CREATE EXTENSION IF NOT EXISTS pg_sift',
                     '-f', str(args.gen)], env=env)
        if r.returncode != 0:
            print(f'ERROR loading {args.gen}: {r.stderr}', file=sys.stderr)
            return 2
    load_s = time.monotonic() - t0

    failures = 0

    try:
        if args.measure:
            print('case\tproviders\tcold_plan\twarm_plan\tcold_exec\twarm_exec\tscope_kept\tscope_total\tgr_scan\tgr_prune\theap_vet\tpeak_mem\taio\ttemp_w\tparity\twhy_refusals')
        for c in cases:
            res = run_case(args.db, c, env, args.workers)
            cold = res['cold']
            warm = res['warm']
            why = res['why']
            assert isinstance(cold, dict) and isinstance(warm, dict) and isinstance(why, list)
            provs = '|'.join(warm['providers']) or '-'  # type: ignore[arg-type]
            refusals = ','.join(f"{w['arm']}:{w['slug']}" for w in why if not w.get('used')) or '-'
            topology = [f"{label} workers {trial['workers']}: exercise {args.workers} workers"
                        for label, trial in [('cold', cold), ('warm', warm)]
                        if args.workers and (args.workers, args.workers) not in trial['workers']]
            if args.measure:
                print(
                    f"{c['name']}\t{provs}\t{cold['plan_blks']}\t{warm['plan_blks']}\t"
                    f"{cold['exec_blks']}\t{warm['exec_blks']}\t"
                    f"{warm['scope_kept'] if warm['scope_kept'] is not None else '-'}\t"
                    f"{warm['scope_total'] if warm['scope_total'] is not None else '-'}\t"
                    f"{warm['grans_scanned']}\t{warm['grans_pruned']}\t"
                    f"{warm['heap_vet_rows']}\t{warm['peak_mem']}\t{warm['aio_batches']}\t"
                    f"{warm['temp_written']}\t{res['parity']}\t{refusals}"
                )
                errors = topology + cold['errors'] + warm['errors']
                if errors or not res['parity']:
                    failures += 1
                    print(f"FAIL {c['name']}: {errors} parity={res['parity']}", file=sys.stderr)
                continue

            errs = check_case(res, bounds[c['name']]) + topology
            if errs:
                failures += 1
                print(f"FAIL {c['name']}: {'; '.join(errs)}")
            else:
                print(
                    f"PASS {c['name']}: provider={provs} plan={cold['plan_blks']}/{warm['plan_blks']} "
                    f"exec={cold['exec_blks']}/{warm['exec_blks']} vet={warm['heap_vet_rows']} "
                    f"mem={warm['peak_mem']} aio={warm['aio_batches']}"
                )
    finally:
        if not args.no_load and not args.keep_db:
            run_cmd(['psql', '-X', '-q', '-d', 'postgres', '-c', f'DROP DATABASE IF EXISTS {args.db} WITH (FORCE)'], env=env)

    elapsed = time.monotonic() - t0
    if not args.measure:
        total = len(cases)
        passed = total - failures
        print(f'f2-perf-gate: {passed}/{total} PASS (load={load_s:.2f}s, total={elapsed:.2f}s)')
    else:
        print(f'# measured {len(cases)} cases (load={load_s:.2f}s, total={elapsed:.2f}s)', file=sys.stderr)
    return 1 if failures else 0


if __name__ == '__main__':
    sys.exit(main())
