#!/usr/bin/env python3
"""Where the time of a GitHub run of the workflow `ci` went.

  scripts/ci/times.py RUN...              one table per run: every job (queue, run, test step, lanes, lane minutes, the longest
                                          tests) and the slowest tests of the run
  scripts/ci/times.py --audit RUN...      full slowdown audit across every job: non-PG/build jobs (with ccache hit rate and lint
                                          slowest), non-batch sub-jobs, installcheck batches, slow-sql/slow-step telemetry and
                                          SQL tests missing from scripts/ci/regress-times.tsv
  scripts/ci/times.py --regress plain|assert|asan RUN...      the seconds of each regression test on that server (PostgreSQL 18, x86), the median of the runs:
                                          scripts/ci/regress-times.tsv, -cassert.tsv or -asan.tsv
  scripts/ci/times.py --weights [--tier quick|full] RUN...    scripts/ci/weights-*.tsv from the passing jobs of the runs (the median of the runs that passed a job:
                                          name three or more; a major that passed a job in no run gets the mean of its sibling slices)

The job logs come from `gh api` and are kept in --cache (default $TMPDIR/ci-times) so that a run is fetched once. The test times are the
`ci: STATUS ID N s (LANE)` lines scripts/ci.sh prints; a failed job is left out of the weights (--fail-fast ends it early).
"""
import argparse, glob, json, os, re, statistics, subprocess, tempfile
from collections import defaultdict
from datetime import datetime

JOB_LINE = re.compile(r'ci: (PASS|FAIL) (\S+) (\d+) s \((\w+)\)')
SLOW_SQL_LINE = re.compile(r'ci: slow-sql (\S+) ([0-9.]+)s \((\S+)\)')
SQL_MS_LINE = re.compile(r'ci: sql-ms \S+((?: \S+=\d+)+)')
REGRESS_JOBS = {'plain': re.compile(r'^pg18-x86_64.*PostgreSQL 18(?! Format 1)'), 'assert': re.compile(r'^PostgreSQL 18 \(assertions\)'), 'asan': re.compile(r'ASan\+UBSan leak set')}
SLOW_STEP_LINE = re.compile(r'ci: slow-step (\S+) (\d+)s')
WALL_LINE = re.compile(r'wall (\d+)s \((\d+) lanes\)')
PG_NAME = re.compile(r'PostgreSQL (\d+)')
PG_TEST_JOB = re.compile(r'(?:^|/ )PostgreSQL ')
CCACHE_HITS = re.compile(r'Hits:\s+(\d+)\s*/\s*(\d+)\s*\(([0-9.]+%)\)')
LINT_SLOWEST = re.compile(r'(?:^|\n)(?:\S+Z )?slowest (\S+ \(\d+s\).*)')
REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
GH_REPO = None


def detect_repo():
    """owner/repo from origin remote when gh has no default repo configured (multiple remotes)."""
    r = subprocess.run(['git', '-C', REPO_ROOT, 'remote', 'get-url', 'origin'], capture_output=True, text=True)
    if r.returncode == 0:
        m = re.search(r'github\.com[:/]([^/]+/[^/]+?)(?:\.git)?$', r.stdout.strip())
        if m:
            return m.group(1)
    return None


def gh(*args):
    cmd = ['gh', *args]
    if GH_REPO and args and args[0] == 'run':
        cmd = ['gh', args[0], args[1], '-R', GH_REPO, *args[2:]]
    return subprocess.run(cmd, check=True, capture_output=True, text=True).stdout


def ts(s):
    return datetime.fromisoformat(s.replace('Z', '+00:00')) if s and not s.startswith('0001') else None


def minutes(a, b):
    return (b - a).total_seconds() / 60 if a and b else 0.0


def seconds(a, b):
    return int((b - a).total_seconds()) if a and b else 0


def run_jobs(run):
    return json.loads(gh('run', 'view', str(run), '--json', 'jobs,createdAt,event,headBranch,headSha,conclusion'))


def job_log(run, job_id, cache):
    path = os.path.join(cache, f'{run}-{job_id}.log')
    if not os.path.exists(path):
        endpoint = f'repos/{GH_REPO}/actions/jobs/{job_id}/logs' if GH_REPO else f'repos/{{owner}}/{{repo}}/actions/jobs/{job_id}/logs'
        out = gh('api', '--allow-escape-sequences', endpoint)
        with open(path, 'w') as f:
            f.write(re.sub(r'\x1b\[[0-9;]*m', '', out))
    return open(path).read()


def full_tier(job):
    return 'full tier' in job['name']


def is_pg_test(job):
    return bool(PG_TEST_JOB.search(job['name']))


def quick_tier(job):
    # the shards of the quick tier (reusable workflow jobs are prefixed with "<bin> / "; assertions jobs run a subset)
    return is_pg_test(job) and not re.search('full tier|assertions', job['name'])


def flavour(job):
    # the column of the weights a job feeds: its PostgreSQL major and arm64 each have their own timings
    return 'arm' if 'arm64' in job['name'] else int(PG_NAME.search(job['name'])[1])


FLAVOURS = (17, 18, 19, 'arm')
FALLBACK = {17: (18,), 18: (17,), 19: (18, 17), 'arm': (18, 17)}


def parse(log):
    jobs = [(m[2], m[1], int(m[3])) for m in JOB_LINE.finditer(log)]
    wall = WALL_LINE.search(log)
    return jobs, (int(wall[1]), int(wall[2])) if wall else (0, 0)


def parse_inner(log):
    sqls = [(float(m[2]), m[1], m[3]) for m in SLOW_SQL_LINE.finditer(log)]
    steps = [(int(m[2]), m[1]) for m in SLOW_STEP_LINE.finditer(log)]
    return sqls, steps


def step_minutes(job, prefix):
    for s in job['steps']:
        if s['name'].startswith(prefix):
            return minutes(ts(s['startedAt']), ts(s['completedAt']))
    return 0.0


def report(run, cache):
    d = run_jobs(run)
    t0 = ts(d['createdAt'])
    ends = [ts(j['completedAt']) for j in d['jobs'] if ts(j['completedAt'])]
    work = [j for j in d['jobs'] if ts(j['startedAt']) and ts(j['completedAt'])]
    total = sum(minutes(ts(j['startedAt']), ts(j['completedAt'])) for j in work)
    print(f"\n## Run {run}: {d['event']} {d['headBranch']} {d['headSha'][:9]}, {d['conclusion']}\n")
    print(f"Dispatch to the last job: {minutes(t0, max(ends)):.0f} min; runner time {total:.0f} min over {len(work)} jobs.\n")
    print('| job | queue | run | test step | lanes | tests | lane min | longest tests (s) | failed |')
    print('|---|--:|--:|--:|--:|--:|--:|---|---|')
    slow = []
    for j in sorted(work, key=lambda j: (not full_tier(j), j['name'])):
        s, e = ts(j['startedAt']), ts(j['completedAt'])
        row = f"| {j['name']} | {minutes(t0, s):.0f} | {minutes(s, e):.0f} |"
        if is_pg_test(j):
            tests, (wall, lanes) = parse(job_log(run, j['databaseId'], cache))
            top = sorted(tests, key=lambda t: -t[2])[:3]
            slow += [(t[2], t[0], j['name']) for t in tests if t[1] == 'PASS']
            bad = [t[0] for t in tests if t[1] != 'PASS']
            step = step_minutes(j, 'Full test tier') or step_minutes(j, 'Quick test tier')
            row += f" {step:.0f} | {lanes} | {len(tests)} | {sum(t[2] for t in tests) / 60:.0f} | {', '.join(f'{t[0]} {t[2]}' for t in top)} | {', '.join(bad[:4])}{' ...' if len(bad) > 4 else ''} |"
        else:
            row += ' | | | | | |'
        print(row)
    print('\nSlowest tests of the run (lane seconds):\n')
    print('| s | test | job |\n|--:|---|---|')
    for secs, test, name in sorted(slow, reverse=True)[:15]:
        print(f'| {secs} | {test} | {name} |')


def unmeasured_sql():
    tsv = os.path.join(REPO_ROOT, 'scripts', 'ci', 'regress-times.tsv')
    sql_dir = os.path.join(REPO_ROOT, 'test', 'sql')
    if not (os.path.exists(tsv) and os.path.isdir(sql_dir)):
        return []
    known = {line.split('\t', 1)[0] for line in open(tsv) if line.strip() and not line.startswith('#')}
    all_sql = {os.path.relpath(p, sql_dir)[:-4] for p in glob.glob(os.path.join(sql_dir, '**', '*.sql'), recursive=True)}
    return sorted(all_sql - known)


def audit(run, cache, floor):
    d = run_jobs(run)
    t0 = ts(d['createdAt'])
    work = [j for j in d['jobs'] if ts(j['startedAt']) and ts(j['completedAt'])]
    ends = [ts(j['completedAt']) for j in work]
    wall_s = seconds(t0, max(ends)) if ends else 0
    print(f"\n## CI Slowdown Audit — Run {run} ({d['headBranch']} {d['headSha'][:10]}, {d['conclusion']}, wall {wall_s}s)\n")
    non_pg, non_batch, batches, slow_sqls, slow_steps = [], [], [], [], []
    for j in work:
        dur = seconds(ts(j['startedAt']), ts(j['completedAt']))
        log = job_log(run, j['databaseId'], cache)
        if is_pg_test(j):
            tests, _ = parse(log)
            for name, st, secs in tests:
                (batches if name.startswith('installcheck-batch') else non_batch).append((secs, st, name, j['name']))
            sqls, steps = parse_inner(log)
            slow_sqls += [(s, t, b, j['name']) for s, t, b in sqls]
            slow_steps += [(s, st, j['name']) for s, st in steps]
        else:
            note = []
            m = CCACHE_HITS.search(log)
            if m:
                note.append(f'ccache {m[1]}/{m[2]} ({m[3]})')
            if j['name'] == 'lint':
                lm = LINT_SLOWEST.search(log)
                if lm:
                    note.append(f'slowest: {lm[1]}')
            non_pg.append((dur, j['conclusion'], j['name'], '; '.join(note)))
    print('### Build & Non-PG Jobs (ranked by duration)\n')
    print('| s | status | job | notes |\n|--:|---|---|---|')
    for dur, st, name, note in sorted(non_pg, reverse=True):
        if dur >= floor or note:
            print(f'| {dur} | {st} | {name} | {note} |')
    print(f'\n### Slowest Non-Batch Sub-Jobs (>= {floor}s)\n')
    print('| s | status | test | job |\n|--:|---|---|---|')
    for secs, st, name, jname in sorted(non_batch, reverse=True)[:25]:
        if secs >= floor:
            print(f'| {secs} | {st} | {name} | {jname} |')
    print(f'\n### Slowest Regression Batches (>= {floor}s)\n')
    print('| s | status | batch | job |\n|--:|---|---|---|')
    for secs, st, name, jname in sorted(batches, reverse=True)[:20]:
        if secs >= floor:
            print(f'| {secs} | {st} | {name} | {jname} |')
    if slow_sqls:
        print('\n### Slowest Individual SQL Tests (ci: slow-sql)\n')
        print('| s | test | batch | job |\n|--:|---|---|---|')
        for secs, test, batch, jname in sorted(slow_sqls, reverse=True)[:25]:
            print(f'| {secs:.1f} | {test} | {batch} | {jname} |')
    if slow_steps:
        print('\n### Slowest Fast-Gate Steps (ci: slow-step)\n')
        print('| s | step | job |\n|--:|---|---|')
        for secs, step, jname in sorted(slow_steps, reverse=True)[:20]:
            print(f'| {secs} | {step} | {jname} |')
    missing = unmeasured_sql()
    if missing:
        print(f'\n### Unmeasured SQL Tests missing from scripts/ci/regress-times.tsv ({len(missing)})\n')
        print(', '.join(missing[:30]) + (' ...' if len(missing) > 30 else ''))


def med(v):
    return int(statistics.median(v))


def pick(per, test, flav):
    """The weight of a test on a flavour: the median of its passing times in the runs (one hosted run is noisy: the same test took 179 and 362 s beside different jobs),
    else the mean of the medians of its sibling slices (difftest-col-8 of difftest-col-N), else the median on the nearest flavour that has it, else the default 10."""
    mine = per[flav].get(test)
    if mine:
        return med(mine)
    family = re.sub(r'-\d+$', '', test)
    sib = [med(v) for t, v in per[flav].items() if t != test and re.sub(r'-\d+$', '', t) == family]
    if sib:
        return int(statistics.mean(sib))
    return next((med(per[o][test]) for o in FALLBACK[flav] if per[o].get(test)), 10)


def sql_seconds(log):
    return [(t, int(ms) / 1000) for m in SQL_MS_LINE.finditer(log) for t, ms in (p.rsplit('=', 1) for p in m[1].split())]


def regress(kind, runs, cache):
    per = defaultdict(list)
    for run in runs:
        for j in run_jobs(run)['jobs']:
            if REGRESS_JOBS[kind].search(j['name']):
                for test, secs in sql_seconds(job_log(run, j['databaseId'], cache)):
                    per[test].append(secs)
    print(f"# Seconds of each regression test inside its batch: the median of runs {' '.join(map(str, runs))} (scripts/ci/times.py --regress {kind}). TEST<TAB>SECONDS.")
    for test in sorted(per):
        print(f'{test}\t{statistics.median(per[test]):.2f}')


def weights(runs, cache, floor, in_tier):
    per = {f: defaultdict(list) for f in FLAVOURS}
    for run in runs:
        for j in run_jobs(run)['jobs']:
            if not in_tier(j) or not PG_NAME.search(j['name']):
                continue
            for test, status, secs in parse(job_log(run, j['databaseId'], cache))[0]:
                if status == 'PASS':
                    per[flavour(j)][test].append(secs)
    print('# job\tPostgreSQL 17 lane seconds\t18\t19\tarm64 (18): the median of the passing jobs of runs ' + ' '.join(map(str, runs)) + ' (scripts/ci/times.py --weights; name three or more); the shards are cut by these, the other jobs weigh 10')
    rows = [(test, *(pick(per, test, f) for f in FLAVOURS)) for test in set().union(*(set(per[f]) for f in FLAVOURS))]
    for row in sorted(rows, key=lambda r: (-max(r[1:]), r[0])):
        if max(row[1:]) >= floor:
            print('\t'.join(map(str, row)))


def selftest():
    per = {f: defaultdict(list) for f in FLAVOURS}
    per[18]['t'] = [100, 110, 400]       # the newest run is the noisy one
    per[18]['s-1'] = [50, 60, 70]
    per[18]['s-2'] = [90]
    per[17]['o'] = [30, 50]
    sqls, steps = parse_inner('ci: slow-sql agg/query_stream_join 145.3s (installcheck-batch1)\nci: slow-step fast-gate-assert/surface_sweep 580s\n')
    names_ok = (quick_tier({'name': 'pg18-x86_64 / PostgreSQL 18 (1/4)'})
                and quick_tier({'name': 'pg18-arm64 / PostgreSQL 18 arm64 (2/3)'})
                and not quick_tier({'name': 'pg18-x86_64 / Build pg18-x86_64 testing'})
                and not quick_tier({'name': 'PostgreSQL 18 (assertions) (1/2)'})
                and is_pg_test({'name': 'PostgreSQL 18 (assertions) (1/2)'}))
    inner_ok = sql_seconds('ci: sql-ms installcheck-batch1 agg/a=1500 col/f2/b=20\nci: sql-ms installcheck-x bm25/c=7\n') == [('agg/a', 1.5), ('col/f2/b', 0.02), ('bm25/c', 0.007)] and sqls == [(145.3, 'agg/query_stream_join', 'installcheck-batch1')] and steps == [(580, 'fast-gate-assert/surface_sweep')]
    ok = (pick(per, 't', 18) == 110 and pick(per, 's-3', 18) == int(statistics.mean([60, 90])) and pick(per, 'o', 18) == 40 and pick(per, 'none', 17) == 10
          and pick(per, 't', 'arm') == 110 and pick(per, 'o', 19) == 40 and names_ok and inner_ok)
    print('ci-times selftest: ' + ('the weight is the median of the runs, the mean of the sibling slices, the nearest flavour, else 10' if ok else 'FAIL: pick(), job match or inner parser differs'))
    return 0 if ok else 1


if __name__ == '__main__':
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('runs', nargs='*', type=int)
    ap.add_argument('--selftest', action='store_true')
    ap.add_argument('--weights', action='store_true')
    ap.add_argument('--regress', choices=REGRESS_JOBS)
    ap.add_argument('--audit', action='store_true', help='full slowdown audit across all jobs, sub-jobs, builds, lint and inner slow telemetry')
    ap.add_argument('--tier', choices=('quick', 'full'), default='quick', help='the jobs the weights come from (--weights)')
    ap.add_argument('--floor', type=int, default=20, help='seconds under which a job weighs the default (--weights) or is hidden (--audit)')
    ap.add_argument('--repo', default=None, help='GitHub OWNER/REPO (default: origin remote)')
    ap.add_argument('--cache', default=os.path.join(tempfile.gettempdir(), 'ci-times'))
    a = ap.parse_args()
    if a.selftest:
        raise SystemExit(selftest())
    ap.error('name the runs') if not a.runs else None
    GH_REPO = a.repo or detect_repo()
    os.makedirs(a.cache, exist_ok=True)
    if a.regress:
        regress(a.regress, a.runs, a.cache)
    elif a.weights:
        weights(a.runs, a.cache, a.floor, quick_tier if a.tier == 'quick' else full_tier)
    elif a.audit:
        for r in a.runs:
            audit(r, a.cache, a.floor)
    else:
        for r in a.runs:
            report(r, a.cache)
