#!/usr/bin/env python3
"""Focused scaling suite: time against size at 4-5 points on small tables, the log-log slope asserted against a target.

  bench/scaling/scaling.py list
  bench/scaling/scaling.py run [--only units,groups,...] [--quick] [--gate] [--sizes units=64,128,256] [--reps 5] [--out FILE] [--keep]

Uses the cluster of PGHOST/PGPORT/PGDATABASE (any with pg_sift installed; the first-plan rows of a case need a testing build, which can keep one session out of the shared tables); every case lives in the schema scal_<case>, dropped at the end.
Per size and engine: one warm-up and --reps runs of EXPLAIN (ANALYZE, TIMING OFF), median Planning + Execution Time.
Engines: sift (btrees absent; sequential scans off so that the sift plan is the one measured) and native (sift GUCs off; only for cases with native=True).
One CSV line per point, then one SLOPE line per (case, query, engine); exit status 1 if a sift line is FAIL."""
import argparse, importlib.util, glob, os, re, subprocess, sys, time

H = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, H)
from model import Case, Query, TARGETS, FLOOR_MS, verdict          # noqa: E402

ENGINES = {
    'sift': ['enable_seqscan=off', 'sift.enable_col_scan=on'],             # col_scan: the index scan of sift_col (point lookups, IN lists, ORDER BY .. LIMIT)
    'native': ['sift.enable_agg=off', 'sift.enable_scan=off', 'sift.enable_col_scan=off'],
}
COMMON = ["work_mem='4GB'", 'max_parallel_workers_per_gather=0', "statement_timeout=0"]      # a large work_mem; one worker so that time is work


def psql(sql, check=True):
    r = subprocess.run(['psql', '-X', '-q', '-At', '-v', f'ON_ERROR_STOP={int(check)}'], input=sql, capture_output=True, text=True)
    if check and r.returncode:
        raise RuntimeError(f'psql: {r.stderr[:1500]}')
    return r.stdout + (r.stderr if not check else '')


def drop_schema(name):
    """batched transactions (50 tables per DROP TABLE): one DROP SCHEMA over thousands of partitions runs out of lock slots (max_locks_per_transaction)"""
    psql(f"select format('drop table %s', string_agg(c.oid::regclass::text, ', ')) from ("
         f"select c.oid, c.relispartition, row_number() over (partition by c.relispartition order by c.oid) - 1 as rn "
         f"from pg_class c join pg_namespace n on n.oid = c.relnamespace where n.nspname = 'scal_{name}' and c.relkind in ('r', 'p')"
         f") c group by c.relispartition, c.rn / 50 order by c.relispartition desc, c.rn / 50 \\gexec\ndrop schema if exists scal_{name} cascade;")


def load_cases(gate=False, quick=False):
    cases = {}
    for f in sorted(glob.glob(os.path.join(H, 'cases', '*.py'))):
        spec = importlib.util.spec_from_file_location('cases_' + os.path.basename(f)[:-3], f)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        selected = getattr(mod, 'GATE', []) if gate else mod.CASES
        if gate and quick:
            selected = getattr(mod, 'GATE_QUICK', selected)
        for c in selected:
            cases[c.name] = c
    return cases


nosift = set()
RETRIES = 2


def med(x):
    x = sorted(x)
    return x[len(x) // 2]


def explain(sql, sets, reps):
    pre = ''.join(f'set {s};\n' for s in COMMON + sets)
    body = ''.join(f"explain (analyze, buffers, timing off, summary on, costs off) {sql};\nselect '#END';\n" for _ in range(reps + 1))
    out = psql(pre + body, check=False).split('#END')[:-1]
    if len(out) != reps + 1 or any('Execution Time' not in o for o in out):
        return None, '\n'.join(out)[-600:]
    f = lambda c, k: float(re.search(k + r': ([0-9.]+) ms', c).group(1))
    first = re.search(r'Planning:\n\s+Buffers: shared ([^\n]+)', out[0])     # the first statement of the backend: nothing of the index is cached yet
    fb = sum(int(n) for n in re.findall(r'(?:hit|read)=(\d+)', first.group(1))) if first else None
    return ([f(c, 'Planning Time') for c in out[1:]], [f(c, 'Execution Time') for c in out[1:]], out[-1], fb), None


def node(plan):
    if 'Custom Scan (Sift ' in plan:
        return 'SiftAgg'
    m = re.search(r'(?:Index(?: Only)? Scan|Bitmap Heap Scan|Seq Scan|Custom Scan \((Sift [^)]+)\))[^\n]*', plan)
    return (m.group(1) or m.group(0).split(' on ')[0].split(' using ')[0]).replace(' ', '_') if m else 'other'


def uses_sift(plan, name):
    """a sift node, or a scan of an index of a sift access method (an index scan of sift_col names only the index)"""
    idx = ', '.join(f"'{i}'" for i in set(re.findall(r'(?: using|Bitmap Index Scan on) (\w+)', plan)))
    return 'sift' in plan.lower() or bool(idx) and psql(f"select bool_or(a.amname like 'sift%') from pg_class c join pg_am a on a.oid = c.relam "
                                                        f"where c.relnamespace = 'scal_{name}'::regnamespace and c.relname in ({idx})").strip() == 't'


def run(args):
    cases = load_cases(args.gate, args.quick)
    only = args.only.split(',') if args.only else list(cases)
    sizes_override = {k: [int(v) for v in s.split(',')] for k, s in (a.split('=') for a in args.sizes)}
    rows, failed = {}, False
    print('case,query,engine,size,plan_ms,exec_ms,units,pruned,node', flush=True)
    for name in only:
        try:
            failed |= run_case(name, cases[name], args, rows, sizes_override)
        except RuntimeError as e:
            print(f'{name},,,,,,,,ERROR', flush=True)
            print(f'# {name}: {e}', file=sys.stderr)
            failed = True
            try:
                drop_schema(name)
            except RuntimeError:
                pass
    summary(rows, failed)




def run_case(name, c, args, rows, sizes_override):
    failed = False
    sizes = sizes_override.get(name) or (c.sizes[:c.quick] if args.quick else c.sizes)
    for size in sizes:
        setup = size == sizes[0] or c.per_size
        if setup:
            t0 = time.time()
            drop_schema(name)
            psql(f'create schema scal_{name};')
            psql(f'set search_path = scal_{name}, public; {c.setup(size if c.per_size else max(sizes))}')
            print(f'# {name}: built for {size if c.per_size else max(sizes)} {c.unit} in {time.time() - t0:.0f}s', file=sys.stderr, flush=True)
        psql(f'set search_path = scal_{name}, public; {c.at(size)}')
        for n, chk in enumerate(c.check(size) if c.check and setup else []):
            res = {e: psql('\n'.join(f'set {x};' for x in COMMON + [f'search_path = scal_{name}, public'] + ENGINES[e]) + f'\n{chk}', check=False).strip() for e in ENGINES}
            # the same answer under both engines, and a boolean check says true ('t')
            same = len(set(res.values())) == 1 and 'ERR' not in res['sift'] and res['sift'] != 'f'
            print(f'CHECK {name}@{size}#{n} {"ok" if same else "MISMATCH " + str(res)}', flush=True)
            failed |= not same
        for q in c.queries:
            for eng in ENGINES if c.native else ['sift']:
                r, err = explain(q.sql(size), [f'search_path = scal_{name}, public'] + ENGINES[eng], args.reps)
                if r is None:
                    print(f'{name},{q.name},{eng},{size},,,,,ERROR', flush=True)
                    print(f'# {name}/{q.name}/{eng}@{size}: {err}', file=sys.stderr)
                    if eng == 'sift' and q.target:
                        failed = True
                    continue
                pl, ex, plan, fb = r
                g = lambda k, none='': m.group(1) if (m := re.search(k, plan)) else none
                units, pruned = g(r'Units: (\d+)'), g(r'(\d+) pruned', '0')
                p, e = med(pl), med(ex)
                prev = rows.get((name, q.name, eng, q.target), [None])[-1]
                for _ in range(RETRIES if eng == 'sift' and q.target and c.per_size and prev else 0):
                    # the schema of a size is gone once the next is built, so a point that grew more than the bound allows is measured again now, and keeps its best time
                    if p + e < FLOOR_MS or p + e <= prev[1] * (size / prev[0]) ** TARGETS[q.target] or not uses_sift(plan, name):
                        break
                    r2, _ = explain(q.sql(size), [f'search_path = scal_{name}, public'] + ENGINES[eng], args.reps)
                    print(f'# {name}/{q.name}@{size}: {p + e:.3f} ms against {prev[1]:.3f} at {prev[0]}, measured again' + (f': {med(r2[0]) + med(r2[1]):.3f} ms' if r2 else ''), file=sys.stderr, flush=True)
                    if r2 and med(r2[0]) + med(r2[1]) < p + e:
                        p, e = med(r2[0]), med(r2[1])
                if eng == 'sift' and q.needs_sift and not uses_sift(plan, name):
                    print(f'# {name}/{q.name}@{size}: the plan does not use sift ({node(plan)}): the time below is not the index', file=sys.stderr)
                    nosift.add((name, q.name))
                    failed = True
                print(f'{name},{q.name},{eng},{size},{p:.3f},{e:.3f},{units},{pruned},{node(plan)}', flush=True)
                rows.setdefault((name, q.name, eng, q.target), []).append((size, p + e))
                if q.first_plan:
                    # the first plan of a fresh backend: folded from the segment's leaf statistics block (the shared table of the server is off for the session), and
                    # taken from that shared table, which the statement above has filled (the default of a server)
                    sets = [f'search_path = scal_{name}, public'] + ENGINES[eng]
                    for label, extra in (('first-plan buffers', ['sift.enable_shared_cache = off']), ('first-plan buffers, shared', [])):
                        r1, _ = explain(q.sql(size), sets + extra, 0)
                        if r1 is not None and r1[3] is not None:
                            rows.setdefault((name, f'{q.name}[{label}]', eng, None if q.first_plan == 'info' else q.first_plan), []).append((size, r1[3]))
                if q.units and units:
                    rows.setdefault((name, q.name + '[units]', eng, None if q.units == 'info' else q.units), []).append((size, int(units)))
    # a noisy neighbour on a shared runner lifts every repetition of one point (they run back to back): a failing slope is measured again, up to RETRIES times, and each size keeps its
    # best time. A regression is in every pass, so it still fails; a plan that does not use sift is not timed again (it fails whatever the time)
    for q in c.queries:
        key = (name, q.name, 'sift', q.target)
        for _ in range(RETRIES if q.target and not c.per_size else 0):
            if key not in rows or (name, q.name) in nosift or verdict(rows[key], q.target)[2] != 'FAIL':
                break
            again = []
            for size, best in rows[key]:
                psql(f'set search_path = scal_{name}, public; {c.at(size)}')
                r, _ = explain(q.sql(size), [f'search_path = scal_{name}, public'] + ENGINES['sift'], args.reps)
                again.append((size, min(best, med(r[0]) + med(r[1])) if r else best))
            print(f'# {name}/{q.name}: measured again, {len(rows[key])} points', file=sys.stderr, flush=True)
            rows[key] = again
    if not args.keep:
        drop_schema(name)
    return failed


def summary(rows, failed):
    for (name, qn, eng, target), pts in rows.items():
        if len(pts) < 2:
            continue
        slope, last, v = verdict(pts, target)
        v = 'NOSIFT' if eng == 'sift' and (name, qn) in nosift else v
        extra = pts[-1][1] + slope * pts[-1][0] * 63 if target == 'plan' else pts[-1][1] * (64 ** max(last, 0))
        if '[first-plan buffers' in qn:
            print(f'POINTS {name}/{qn} ' + ' '.join(f'{n}={int(b)}' for n, b in pts), flush=True)
        unit = "units" if qn.endswith("[units]") else "buffers" if "[first-plan buffers" in qn else "ms"
        # a failing line carries its points: the log of the job is all there is on a runner that keeps no files
        print(f'SLOPE {name}/{qn} {eng} slope={slope:.2f} last={last:.2f} target={target or "-"} {v} x64={extra:.1f}{unit}'
              + (f' points={" ".join(f"{n}:{b:.3g}" for n, b in pts)}' if v == 'FAIL' else ''), flush=True)
        failed |= eng == 'sift' and v == 'FAIL'
    sys.exit(1 if failed else 0)


if __name__ == '__main__':
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest='cmd', required=True)
    sub.add_parser('list')
    r = sub.add_parser('run')
    r.add_argument('--only'); r.add_argument('--quick', action='store_true'); r.add_argument('--gate', action='store_true', help='the cases of the CI gate (GATE of cases/*.py): small, 8-page units'); r.add_argument('--keep', action='store_true')
    r.add_argument('--sizes', action='append', default=[]); r.add_argument('--reps', type=int, default=5)
    a = ap.parse_args()
    if a.cmd == 'list':
        for n, c in load_cases().items():
            print(n, c.sizes, [q.name for q in c.queries])
    else:
        run(a)
