#!/usr/bin/env python3
"""Deterministic structural performance regression gate for Format 2 (f2-perf-gate)."""
from __future__ import annotations

import argparse
import json
import math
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


def extract_explain(doc: dict) -> dict[str, object]:
    planning = doc.get('Planning') or {}
    plan_blks = int(planning.get('Shared Hit Blocks', 0)) + int(planning.get('Shared Read Blocks', 0))
    plan_temp = int(planning.get('Temp Read Blocks', 0)) + int(planning.get('Temp Written Blocks', 0))
    root = doc['Plan']
    exec_blks = int(root.get('Shared Hit Blocks', 0)) + int(root.get('Shared Read Blocks', 0))
    nodes = walk_nodes(root)

    providers: list[str] = []
    temp_written = int(planning.get('Temp Written Blocks', 0))
    scope_kept: int | None = None
    scope_total: int | None = None
    grans_scanned = 0
    grans_pruned = 0
    heap_vet_rows = 0
    peak_mem = 0
    aio_batches = 0

    for n in nodes:
        if n.get('Node Type') == 'Custom Scan' and n.get('Custom Plan Provider'):
            p = str(n['Custom Plan Provider'])
            if p not in providers:
                providers.append(p)
        temp_written += int(n.get('Temp Written Blocks', 0))
        if 'Scope Granules Kept' in n:
            val = int(n['Scope Granules Kept'])
            scope_kept = val if scope_kept is None else scope_kept + val
        if 'Scope Granules Total' in n:
            val = int(n['Scope Granules Total'])
            scope_total = val if scope_total is None else scope_total + val
        if 'Rows Checked Against Heap' in n:
            heap_vet_rows += int(n['Rows Checked Against Heap'])
        if 'Peak Memory' in n:
            peak_mem = max(peak_mem, int(n['Peak Memory']))

        sift = n.get('Sift') or {}
        gr = sift.get('Granules') or {}
        grans_scanned += int(gr.get('Scanned', 0))
        grans_pruned += (
            int(gr.get('Pruned By Zone Map', 0))
            + int(gr.get('Pruned By Skip Index', 0))
            + int(gr.get('Pruned By Search', 0))
            + int(gr.get('Pruned By Dictionary', 0))
        )
        sw = sift.get('Scope Work') or {}
        if 'Rows Checked Against Heap' in sw:
            heap_vet_rows += int(sw['Rows Checked Against Heap'])
        iom = sift.get('I/O and Memory') or {}
        if 'Peak Memory' in iom:
            peak_mem = max(peak_mem, int(iom['Peak Memory']))
        if 'Async Read Batches' in iom:
            aio_batches += int(iom['Async Read Batches'])

    return {
        'plan_blks': plan_blks,
        'exec_blks': exec_blks,
        'plan_temp': plan_temp,
        'temp_written': temp_written,
        'providers': providers,
        'scope_kept': scope_kept,
        'scope_total': scope_total,
        'grans_scanned': grans_scanned,
        'grans_pruned': grans_pruned,
        'heap_vet_rows': heap_vet_rows,
        'peak_mem': peak_mem,
        'aio_batches': aio_batches,
        'plan_ms': float(doc.get('Planning Time', 0.0)),
        'exec_ms': float(doc.get('Execution Time', 0.0)),
    }


def values_equal(a: object, b: object, tol: float = 1e-9) -> bool:
    if type(a) is type(b) and isinstance(a, (str, bool, type(None))):
        return a == b
    if isinstance(a, (int, float)) and isinstance(b, (int, float)) and not isinstance(a, bool) and not isinstance(b, bool):
        return math.isclose(float(a), float(b), rel_tol=tol, abs_tol=tol)
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(values_equal(x, y, tol) for x, y in zip(a, b))
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(values_equal(a[k], b[k], tol) for k in a)
    if isinstance(a, str) and isinstance(b, str):
        return a == b
    try:
        return math.isclose(float(a), float(b), rel_tol=tol, abs_tol=tol)  # type: ignore[arg-type]
    except (TypeError, ValueError):
        return a == b


def row_sort_key(row: dict) -> str:
    return json.dumps(row, sort_keys=True, separators=(',', ':'))


def rows_match(on_rows: list[dict], off_rows: list[dict]) -> bool:
    s_on = sorted(on_rows, key=row_sort_key)
    s_off = sorted(off_rows, key=row_sort_key)
    return values_equal(s_on, s_off)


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
        "SELECT coalesce(jsonb_agg(to_jsonb(r)), '[]'::jsonb)::text FROM r_on r;",
        "SELECT '__OFF_BEGIN__';",
        'SET sift.enable_agg = off;',
        f'CREATE TEMP TABLE r_off AS {sql};',
        "SELECT coalesce(jsonb_agg(to_jsonb(r)), '[]'::jsonb)::text FROM r_off r;",
        'DROP TABLE r_on, r_off;',
        'RESET sift.enable_agg;',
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
    on_rows = json.loads(section('__ON_BEGIN__', '__OFF_BEGIN__'))
    off_rows = json.loads(section('__OFF_BEGIN__', None))

    cold = extract_explain(cold_json)
    warm = extract_explain(warm_json)
    parity = rows_match(on_rows, off_rows)

    return {
        'name': case['name'],
        'cold': cold,
        'warm': warm,
        'why': why_rows,
        'parity': parity,
        'n_rows': len(on_rows),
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

    # Check Custom Plan Provider
    req_prov = bound['provider']
    if req_prov != '-':
        allowed = [p.strip() for p in req_prov.split('|')]
        warm_provs: list[str] = warm['providers']  # type: ignore[assignment]
        if not any(p in allowed for p in warm_provs):
            errs.append(f'provider {warm_provs} does not match required {req_prov}')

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

    # Strict zero temp written blocks
    if int(cold['temp_written']) != 0 or int(warm['temp_written']) != 0:  # type: ignore[arg-type]
        errs.append(f"Temp Written Blocks non-zero (cold={cold['temp_written']}, warm={warm['temp_written']})")

    # Buffer & counter ceilings
    checks = [
        ('cold_plan_blks', int(cold['plan_blks']), bound['cold_plan_max']),
        ('warm_plan_blks', int(warm['plan_blks']), bound['warm_plan_max']),
        ('cold_exec_blks', int(cold['exec_blks']), bound['cold_exec_max']),
        ('warm_exec_blks', int(warm['exec_blks']), bound['warm_exec_max']),
        ('heap_vet_rows', int(warm['heap_vet_rows']), bound['heap_vet_max']),
        ('peak_mem_bytes', int(warm['peak_mem']), bound['peak_mem_max']),
        ('aio_batches', int(warm['aio_batches']), bound['aio_max']),
    ]
    for label, actual, limit_s in checks:
        if limit_s != '-' and actual > int(limit_s):
            errs.append(f'{label}={actual} > max {limit_s}')

    if bound['scope_kept_max'] != '-':
        kept = warm['scope_kept']
        if kept is None:
            errs.append('Scope Granules Kept missing in plan')
        elif int(kept) > int(bound['scope_kept_max']):  # type: ignore[arg-type]
            errs.append(f"Scope Granules Kept={kept} > max {bound['scope_kept_max']}")

    if bound['min_pruned_pct'] != '-':
        scanned = int(warm['grans_scanned'])  # type: ignore[arg-type]
        pruned = int(warm['grans_pruned'])  # type: ignore[arg-type]
        total = scanned + pruned
        pct = (100.0 * pruned / total) if total > 0 else 0.0
        if pct < float(bound['min_pruned_pct']):
            errs.append(f'granules pruned {pct:.1f}% < min {bound["min_pruned_pct"]}% (scanned={scanned}, pruned={pruned})')

    return errs


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--db', default=os.environ.get('F2_PERF_DB', 'f2_perf_gate'))
    ap.add_argument('--gen', type=Path, default=DEFAULT_GEN)
    ap.add_argument('--bounds', type=Path, default=DEFAULT_BOUNDS)
    ap.add_argument('--no-load', action='store_true')
    ap.add_argument('--keep-db', action='store_true')
    ap.add_argument('--measure', action='store_true', help='print measured metrics without failing on missing bounds')
    ap.add_argument('--only', default='', help='regex filter on case names')
    ap.add_argument('--workers', type=int, default=0, help='max_parallel_workers_per_gather of the sessions: the bounds hold at 0, so a parallel run goes with --measure (its plans and parity)')
    args = ap.parse_args()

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

    cases = parse_cases()
    if args.only:
        rx = re.compile(args.only)
        cases = [c for c in cases if rx.search(c['name'])]
    if not cases:
        print('ERROR: no cases matched', file=sys.stderr)
        return 2

    bounds = load_bounds(args.bounds) if not args.measure and args.bounds.is_file() else {}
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
                continue

            if c['name'] not in bounds:
                print(f"FAIL {c['name']}: missing row in {args.bounds}")
                failures += 1
                continue
            errs = check_case(res, bounds[c['name']])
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
