#!/usr/bin/env bash
# Every entry point of the tests and benchmarks has a budget (scripts/run/budgets.tsv: wall seconds and peak tmpfs MB) and runs under it (scripts/run/budget.sh).
#   - a script in scripts/ that starts a cluster or a workload (it names pgtest.sh, pgbench, pg_ctl or initdb; the check-* lint scripts excepted) and a fuzz driver in test/fuzz
#     needs a row `script:NAME` / `fuzz:NAME`: a new runner states how long it may take before it is merged. A helper that has no run of its own says so in its row (wall and tmpfs `-`).
#   - a row names a file that exists (a deleted runner takes its row with it); tap:NAME names a test/t file; the TAP files without a row run under tap:default.
#   - a single run is at most 1800 s, a gate (ci.sh, release.sh, stability.sh, gate:*) at most 2700 s, tmpfs at most 3072 MB.
#   scripts/check/budgets.sh [--selftest]
set -euo pipefail
here=$(cd "$(dirname "$0")/../.." && pwd)
exec python3 -I - "$here" "${1:-}" <<'PY'
import glob, os, re, subprocess, sys

root, arg = sys.argv[1], sys.argv[2]
RUN, GATE, MB = 1800, 2700, 3072
GATES = {'script:ci.sh', 'script:release.sh', 'script:run/stability.sh'}
STARTS = re.compile(r'pgtest\.sh|pgbench|pg_ctl|initdb')
NON_RUNNERS = ('scripts/check/', 'scripts/bpr/', 'scripts/load/', 'scripts/perf/', 'scripts/gen/')


def problems(files, rows):
    """files: {path: text} of scripts/, test/fuzz and test/t; rows: {name: (wall, mb, what)}."""
    out = []
    for name, (wall, mb, what) in rows.items():
        helper = what.startswith('a helper')
        if (wall == '-') != helper or (mb == '-') != helper:
            out.append(f'{name}: wall and tmpfs are `-` only for a helper (what: "a helper ...")')
            continue
        if helper:
            continue
        cap = GATE if name in GATES or name.startswith('gate:') else RUN
        if int(wall) > cap or int(mb) > MB:
            out.append(f'{name}: {wall} s / {mb} MB is over the cap ({cap} s, {MB} MB): cut the work (smaller data, fewer seeds a run, shards), do not raise the row')
        kind, _, target = name.partition(':')
        path = {'script': f'scripts/{target}', 'fuzz': f'test/fuzz/{target}'}.get(kind)
        if path and path not in files:
            out.append(f'{name}: {path} does not exist (a deleted runner takes its row with it)')
        if kind == 'tap' and target != 'default' and not any(f'test/t/{target}.{e}' in files for e in ('sh', 'pl')):
            out.append(f'{name}: test/t/{target}.sh does not exist')
    for path, text in files.items():
        base = os.path.basename(path)
        if path.startswith('scripts/') and not path.startswith(NON_RUNNERS) and path.endswith(('.sh', '.py')) and text.startswith('#!') and STARTS.search(text):
            rel = path[len('scripts/'):]
            if f'script:{rel}' not in rows:
                out.append(f'{path}: starts clusters or workloads and has no row `script:{rel}` in scripts/run/budgets.tsv (wall seconds, tmpfs MB, the measurement; at most {RUN} s)')
        if path.startswith('test/fuzz/') and path.endswith('.py') and path.count('/') == 2 and "__main__" in text and f'fuzz:{base}' not in rows:
            out.append(f'{path}: a fuzz driver with no row `fuzz:{base}` in scripts/run/budgets.tsv')
    return out


def table(text):
    rows, counts = {}, {}
    for line in text.splitlines():
        if line and not line.startswith('#'):
            f = line.split('\t')
            rows[f[0]] = (f[1], f[2], f[3] if len(f) > 3 else '')
            counts[f[0]] = counts.get(f[0], 0) + 1
    return rows, counts


def parse_pool(spec):
    seeds = []
    for part in spec.split(','):
        if re.fullmatch(r'[0-9]+-[0-9]+', part):
            a, b = map(int, part.split('-', 1))
            if a > b:
                return None
            seeds.extend(range(a, b + 1))
        elif re.fullmatch(r'[0-9]+', part):
            seeds.append(int(part))
        else:
            return None
    return seeds if seeds else None


def stability_problems(plan_text, files, rows, row_counts):
    out = []
    pools = {}
    pool_slots = {}
    pool_count = {}
    steps = {}
    regress_shards = []
    for lineno, line in enumerate(plan_text.splitlines(), 1):
        if not line or line.startswith('#'):
            continue
        f = line.split('\t')
        if f[0] == '@pool':
            if len(f) != 3 or not f[1] or not f[2]:
                out.append(f'stability.tsv:{lineno}: malformed @pool line')
                continue
            key, spec = f[1], f[2]
            if key in pools:
                out.append(f'stability.tsv:{lineno}: duplicate @pool {key}')
                continue
            seeds = parse_pool(spec)
            if seeds is None:
                out.append(f'stability.tsv:{lineno}: invalid @pool {key} seeds {spec!r}')
                continue
            pools[key] = seeds
            continue
        if len(f) != 5:
            out.append(f'stability.tsv:{lineno}: expected 5 tab-separated columns, got {len(f)}')
            continue
        step, budget, cluster, est, cmd = f
        if not step:
            out.append(f'stability.tsv:{lineno}: empty step label')
        elif step in steps:
            out.append(f'stability.tsv:{lineno}: duplicate step label {step}')
        else:
            steps[step] = (budget, cluster, est, cmd)
        if cluster not in ('0', '1'):
            out.append(f'stability.tsv:{lineno} ({step}): cluster must be 0 or 1, got {cluster!r}')
        if not re.fullmatch(r'[1-9][0-9]*', est):
            out.append(f'stability.tsv:{lineno} ({step}): est_s must be a positive integer, got {est!r}')
        if not cmd.strip():
            out.append(f'stability.tsv:{lineno} ({step}): empty command')
            continue

        # Unique runnable budget lookup
        cnt = row_counts.get(budget, 0)
        if cnt == 0:
            out.append(f'stability.tsv:{lineno} ({step}): budget {budget!r} not found in scripts/run/budgets.tsv')
        elif cnt > 1:
            out.append(f'stability.tsv:{lineno} ({step}): budget {budget!r} appears {cnt} times in scripts/run/budgets.tsv')
        else:
            wall, mb, _ = rows[budget]
            if wall == '-' or mb == '-':
                out.append(f'stability.tsv:{lineno} ({step}): budget {budget!r} is a helper row, not runnable')

        # Target command match
        kind, _, target = budget.partition(':')
        if kind == 'tap':
            if not re.search(rf'(?:^|\s)scripts/pgtest\.sh\s+tap\s+{re.escape(target)}(?:\s|$)', cmd):
                out.append(f'stability.tsv:{lineno} ({step}): command does not invoke scripts/pgtest.sh tap {target}')
            if not any(f'test/t/{target}.{e}' in files for e in ('sh', 'pl')):
                out.append(f'stability.tsv:{lineno} ({step}): tap target test/t/{target}.sh does not exist')
        elif kind == 'fuzz':
            if not re.search(rf'(?:^|\s)test/fuzz/{re.escape(target)}(?:\s|$)', cmd):
                out.append(f'stability.tsv:{lineno} ({step}): command does not invoke test/fuzz/{target}')
            if f'test/fuzz/{target}' not in files:
                out.append(f'stability.tsv:{lineno} ({step}): fuzz target test/fuzz/{target} does not exist')
        elif kind == 'script':
            if not re.search(rf'(?:^|\s)scripts/{re.escape(target)}(?:\s|$)', cmd):
                out.append(f'stability.tsv:{lineno} ({step}): command does not invoke scripts/{target}')
            if f'scripts/{target}' not in files:
                out.append(f'stability.tsv:{lineno} ({step}): script target scripts/{target} does not exist')
        elif budget == 'regress:shard':
            m = re.search(r'(?:^|\s)scripts/pgtest\.sh\s+regress\s+--shard(?:=|\s+)([1-9][0-9]*)/([1-9][0-9]*)(?:\s|$)', cmd)
            if not m:
                out.append(f'stability.tsv:{lineno} ({step}): regress:shard command must use scripts/pgtest.sh regress --shard I/N')
            else:
                idx, total = int(m.group(1)), int(m.group(2))
                if idx > total:
                    out.append(f'stability.tsv:{lineno} ({step}): regress shard {idx}/{total} out of range')
                else:
                    regress_shards.append((idx, total, step))

        # Seed placeholders
        for raw in re.findall(r'\{seeds:[^}]*\}', cmd):
            m = re.fullmatch(r'\{seeds:([a-z0-9-]+):([0-9]+):([0-9]+)\}', raw)
            if not m:
                out.append(f'stability.tsv:{lineno} ({step}): malformed seed placeholder {raw}')
        step_slots = set()
        for key, scnt, sslot in re.findall(r'\{seeds:([a-z0-9-]+):([0-9]+):([0-9]+)\}', cmd):
            n_seeds, slot = int(scnt), int(sslot)
            if key not in pools:
                out.append(f'stability.tsv:{lineno} ({step}): unknown @pool {key}')
                continue
            if n_seeds <= 0:
                out.append(f'stability.tsv:{lineno} ({step}): seed count must be positive for pool {key}')
                continue
            if key in pool_count and pool_count[key] != n_seeds:
                out.append(f'stability.tsv:{lineno} ({step}): pool {key} mixes seed counts {pool_count[key]} and {n_seeds}')
            else:
                pool_count[key] = n_seeds
            step_slots.add((key, slot))
        for key, slot in step_slots:
            prev = pool_slots.setdefault(key, {}).get(slot)
            if prev is not None and prev != step:
                out.append(f'stability.tsv:{lineno} ({step}): pool {key} slot {slot} already used by {prev}')
            pool_slots[key][slot] = step

    if not steps:
        out.append('stability.tsv: no executable steps defined')
    if regress_shards:
        totals = {t for _, t, _ in regress_shards}
        if len(totals) != 1:
            out.append(f'stability.tsv: regress:shard steps disagree on shard count: {sorted(totals)}')
        else:
            total = next(iter(totals))
            seen_idx = {}
            for idx, _, step in regress_shards:
                if idx in seen_idx:
                    out.append(f'stability.tsv: duplicate regress shard {idx}/{total} ({seen_idx[idx]} and {step})')
                seen_idx[idx] = step
            missing = [i for i in range(1, total + 1) if i not in seen_idx]
            if missing:
                out.append(f'stability.tsv: missing regress shard(s) {missing} of {total}')
    for key, seeds in pools.items():
        used = pool_slots.get(key)
        if not used:
            out.append(f'stability.tsv: @pool {key} is unused')
            continue
        expected_slots = list(range(len(used)))
        if sorted(used) != expected_slots:
            out.append(f'stability.tsv: @pool {key} slots {sorted(used)} are not contiguous 0..{len(used) - 1}')
        cnt = pool_count.get(key, 0)
        if cnt * len(used) > len(seeds):
            out.append(f'stability.tsv: @pool {key} window {len(used)}x{cnt} exceeds pool size {len(seeds)}')
    return out


if arg == '--selftest':
    ok = {'script:run/soak.sh': ('900', '1500', 'x')}
    files = {'scripts/run/soak.sh': '#!/bin/sh\npgbench', 'scripts/check/x.sh': '#!/bin/sh\npgtest.sh', 'scripts/lib.sh': '#!/bin/sh\necho', 'test/fuzz/f.py': "__main__", 'test/t/a.sh': ''}
    assert not problems(files, {**ok, 'fuzz:f.py': ('600', '500', 'x'), 'tap:a': ('300', '500', 'x'), 'tap:default': ('1200', '2000', 'x')}), 'a clean table was refused'
    for why, f, r in [
        ('a runner without a row', files, {'fuzz:f.py': ('1', '1', 'x')}),
        ('a fuzz driver without a row', files, ok),
        ('a row of a deleted script', files, {**ok, 'fuzz:f.py': ('1', '1', 'x'), 'script:gone.sh': ('1', '1', 'x')}),
        ('a run over the cap', files, {**ok, 'fuzz:f.py': ('1801', '1', 'x')}),
        ('a gate over the cap', files, {**ok, 'fuzz:f.py': ('1', '1', 'x'), 'gate:g': ('2701', '1', 'x')}),
        ('tmpfs over the cap', files, {**ok, 'fuzz:f.py': ('1', '3073', 'x')}),
        ('a dash without a helper', files, {**ok, 'fuzz:f.py': ('-', '-', 'x')}),
        ('a tap row of no file', files, {**ok, 'fuzz:f.py': ('1', '1', 'x'), 'tap:b': ('1', '1', 'x')}),
    ]:
        assert problems(files, r), f'not refused: {why}'

    srows = {'tap:a': ('300', '500', 'x'), 'fuzz:f.py': ('600', '500', 'x'), 'regress:shard': ('1800', '2000', 'x'), 'script:h.sh': ('-', '-', 'a helper')}
    scounts = {k: 1 for k in srows}
    good_plan = (
        '@pool\tp\t1-4\n'
        'step-a\ttap:a\t0\t10\tSEEDS={seeds:p:2:0} scripts/pgtest.sh tap a\n'
        'step-b\tfuzz:f.py\t1\t20\tpython3 -I test/fuzz/f.py --seeds {seeds:p:2:1}\n'
    )
    assert not stability_problems(good_plan, files, srows, scounts), f'clean stability plan refused: {stability_problems(good_plan, files, srows, scounts)}'
    for why, plan, rc_map in [
        ('stale budget ID', '@pool\tp\t1-4\ns\ttap:stale\t0\t10\tscripts/pgtest.sh tap a\n', scounts),
        ('duplicate budget row', good_plan, {**scounts, 'tap:a': 2}),
        ('helper budget row', 's\tscript:h.sh\t0\t10\tscripts/h.sh\n', scounts),
        ('mismatched tap target', 's\ttap:a\t0\t10\tscripts/pgtest.sh tap other\n', scounts),
        ('mismatched fuzz target', 's\tfuzz:f.py\t1\t10\tpython3 -I test/fuzz/other.py\n', scounts),
        ('duplicate step label', 's\ttap:a\t0\t10\tscripts/pgtest.sh tap a\ns\ttap:a\t0\t10\tscripts/pgtest.sh tap a\n', scounts),
        ('unknown pool', 's\ttap:a\t0\t10\tSEEDS={seeds:missing:1:0} scripts/pgtest.sh tap a\n', scounts),
        ('unused pool', '@pool\tp\t1-4\n@pool\tu\t1-4\ns\ttap:a\t0\t10\tSEEDS={seeds:p:2:0} scripts/pgtest.sh tap a\n', scounts),
        ('slot gap', '@pool\tp\t1-4\ns\ttap:a\t0\t10\tSEEDS={seeds:p:2:1} scripts/pgtest.sh tap a\n', scounts),
        ('duplicate slot across steps', '@pool\tp\t1-4\ns1\ttap:a\t0\t10\tSEEDS={seeds:p:2:0} scripts/pgtest.sh tap a\ns2\tfuzz:f.py\t1\t10\tpython3 -I test/fuzz/f.py --seeds {seeds:p:2:0}\n', scounts),
        ('window exceeds pool', '@pool\tp\t1-2\ns\ttap:a\t0\t10\tSEEDS={seeds:p:3:0} scripts/pgtest.sh tap a\n', scounts),
        ('empty plan', '# only comments\n', scounts),
        ('regress without --shard', 'regress-1\tregress:shard\t1\t650\tscripts/pgtest.sh regress\n', scounts),
        ('duplicate regress shard', 'regress-1\tregress:shard\t1\t650\tscripts/pgtest.sh regress --shard 1/2\nregress-2\tregress:shard\t1\t650\tscripts/pgtest.sh regress --shard 1/2\n', scounts),
        ('incomplete regress shards', 'regress-1\tregress:shard\t1\t650\tscripts/pgtest.sh regress --shard 1/2\n', scounts),
    ]:
        assert stability_problems(plan, files, srows, rc_map), f'stability not refused: {why}'
    print('check-budgets selftest: ok')
    sys.exit(0)

names = subprocess.run(['git', '-C', root, 'ls-files', 'scripts', 'test/fuzz', 'test/t'], capture_output=True, text=True, check=True).stdout.split()
files = {f: open(os.path.join(root, f), errors='replace').read() for f in names if os.path.isfile(os.path.join(root, f))}
rows, row_counts = table(open(os.path.join(root, 'scripts/run/budgets.tsv')).read())
bad = problems(files, rows)
plan_path = os.path.join(root, 'scripts/run/stability.tsv')
if os.path.isfile(plan_path):
    bad.extend(stability_problems(open(plan_path).read(), files, rows, row_counts))
if bad:
    print('\n'.join(bad))
print(f'check-budgets: {len(bad)} problem(s), {len(rows)} rows; {sum(1 for f in files if f.startswith("test/t/") and f.endswith((".sh", ".pl")))} TAP files, those without a row run under tap:default')
sys.exit(1 if bad else 0)
PY
