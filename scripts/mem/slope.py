#!/usr/bin/env python3
"""The memory slope gate: what an operation holds against the rows of its table, measured at 3 sizes in fresh backends (test/mem/slope.tsv).

PostgreSQL's sorts, hashes and aggregates honour work_mem and its maintenance honours maintenance_work_mem, so the memory of a statement does not follow the table.
The tables and their indexes are built by one process (max_parallel_maintenance_workers 0): a parallel build splits the heap between its processes as they run, so the segments the cases start from, and the slope of a merge or a VACUUM over them, differed from build to build.
Every measurement is a backend of its own, on tables of N, 2N and 4N rows with work_mem and maintenance_work_mem at 1 MB.
--compact uses 256 kB work_mem on smaller fixtures and retries failed sampled slopes twice: the SETUP of the case runs in a session that
disconnects (what the operation reads is what a fresh backend finds), the measured backend connects, runs the WARM statements the case declares, returns what the C
library can give back (sift._test_malloc_stats(true)) and has the backend sample its own anonymous memory every 100 microseconds (sift._test_rss_peak_start: a timer signal in the backend, so
no other process decides which part of a statement is seen); the peak of that memory (the minimum within a pass) above that baseline is the cost of the operation at that size. The slope in bytes a row is the difference of the peaks of the largest and the smallest size
over the difference of the rows, so no size depends on the one measured before it and no case on the one that ran before it (--shard and --reverse give the same slopes).
A case passes when its slope is at most its ceiling, the slope of its BASIS: `exact` is the same measurement with the bytes the memory scopes of sift counted
(sift._test_mem_highwater(): the peak of each scope in the measured backend, summed), which does not depend on where the allocator places its blocks or on when a sampler is scheduled (the
same on 5.0.2, on the tree and on every flavour that runs the gate); `sampled` is the resident peak above, for the cases whose scopes count none or only a part of the growth (the memory is PostgreSQL's, a
table's, outside them: growth outside the scopes stays gated); `contexts` is the leak kind. A row is on `exact` when its scopes count 3 B/row or more and most of its sampled slope, and its ceiling is that slope plus max(2 B/row, 15%): measured on the release
and on the tree, a row that grew since the release is a regression to fix, not a ceiling to raise. Status `clean`: the ceiling is the noise (CLEAN) and three runs stayed under it with margin. Status `open`: a case that
grows with the data today has the largest of three runs plus 15 percent as its ceiling (a defect to fix, and its row goes to clean with the fix); a case whose slope is far under
its open ceiling fails too, so that a fix is not left unrecorded. Status `noise`: the slope moves from run to run with where the allocator places its blocks (or has no sign);
the ceiling is the largest of three runs plus 15 percent and there is no floor. An open or noise row says why in its REASON column.

  scripts/mem/slope.py run [--compact] [--rows N] [--only RE] [--shard I/N] [--reverse]   one SLOPE line a case: SLOPE name kind bytes/row ceiling status PASS|FAIL, and TIME name seconds
                       [--save-vectors FILE]                                    also writes what each slope case measured at each size (JSON, by case name)
                       [--replay FILE]                                          offline: every case from FILE, no backend measured (never mixed with measured cases;
                                                                                 the TAP gates measure: selftest rejects a replay in test/t/mem/slope_exact.sh)
  scripts/mem/slope.py list [--only RE] [--shard I/N]                          the names of the cases of a shard (MIN_ROWS > 0 cases in shard 1, remaining cases weight-balanced across the others)
  scripts/mem/slope.py determinism [--rows N] --only RE                        the cases run forward, forward again and in reverse, each size measured once: no slope of the memory scopes of sift (exact bytes, not sampled) differs by more than max(2 B/row, 15%)
  scripts/mem/slope.py compare FILE FILE                                       the SLOPE lines of two runs, the same rule
  scripts/mem/slope.py selftest
  scripts/mem/slope.py replay FILE

Replay consumes a JSON array of trials: case, planned, launched, budget_bytes, expected (sum IDs to checkpoint totals),
maximum (gauge IDs to independently computed capacities) and snapshots (two or more live row sets from sift.resource_usage() and the last summary, restricted to the phase's declared resources).

A plain UPDATE or DELETE of {m} on the `sampled` basis (reported as `net_trigger`) is gated on what sift adds to PostgreSQL: the heap queues an AFTER ROW trigger event for every row it changes (16 B/row an UPDATE,
12 B/row a DELETE) before any index reads it. The same statement runs on a heap copy {c} with a no-op row trigger and no sift index (CONTROL_SETUP), and the case passes when its slope less that control slope is
at most min(ceiling, NET_CEILING) and the memory scopes of sift (exact) grow at most NET_SCOPES B/row; the ceilings are not raised.

Kind `plateau`: a case whose memory rises to a bound within the first sizes and holds it (the VACUUM of a sift_table rises 80 B/row to 100,000 rows and then stays at 10.3 to 10.9 MB), measured by the slope between the
second and the third size: the slope over all three is where the bend falls, which moves with the allocator and the host (15 to 20 B/row on x86, 26 on arm64, for 4 B/row beyond the bend).

TSV columns: NAME KIND CEILING BASIS STATUS SETUP OPERATION [WARM] [REASON] [MIN_ROWS]; {f} {d} the tables of the case, {m} {s} a copy it may change, {c} a heap copy with a no-op row trigger, {n} its rows. Reads PGHOST, PGPORT,
PGUSER, PGDATABASE like psql, MEM_SLOPE_MWM (maintenance_work_mem, 1MB), MEM_SLOPE_RUNS (1), MEM_SLOPE_SHARD (I/N) and MEM_SLOPE_TSV (another table of cases); needs Linux (/proc) and an installed pg_sift and
pg_sift_test. Kind `leak` repeats a statement in one backend and asserts that the memory its contexts hold (pg_backend_memory_contexts) does not follow the number of statements.
"""
from pathlib import Path
import concurrent.futures, contextlib, io, json, math, os, re, subprocess, sys, time
from typing import NamedTuple

CLEAN = 12                 # bytes a row: the noise of a 150,000-row difference is 1.8 MB
LEAK_KB = 512              # kB the contexts of a backend may hold more after 60 repeats than after 10
VARIANCE_ROWS, VARIANCE_PCT = 2.0, 0.15   # two runs of a case differ by at most max(2 B/row, 15%)
NET_CEILING = 6            # bytes a row that sift adds to a heap UPDATE or DELETE, above PostgreSQL's own trigger queue
NET_SCOPES = 2             # bytes a row of its memory scopes
TRIGGER_DML = re.compile(r"\s*(update|delete\s+from)\s+\{m\}(?=[\s;]|$)", re.I)
RUNS = int(os.environ.get("MEM_SLOPE_RUNS", "1"))
WORK_MEM = os.environ.get("MEM_SLOPE_WM")
ASYNC_OFF = "set sift.async_maintenance='off';\n"
BUILD_SETTINGS = ASYNC_OFF + "set max_parallel_maintenance_workers=0;\n"
SETTINGS = ASYNC_OFF + f"set maintenance_work_mem='{os.environ.get('MEM_SLOPE_MWM', '1MB')}'; set max_parallel_workers_per_gather=0; set max_parallel_maintenance_workers=0;\n"
TSV = os.environ.get("MEM_SLOPE_TSV") or os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..", "test", "mem", "slope.tsv")
STATUSES, KINDS, BASES = ("clean", "open", "noise"), ("slope", "plateau", "leak"), ("exact", "sampled", "contexts")


class Case(NamedTuple):
    name: str
    kind: str
    ceiling: int
    basis: str
    status: str
    setup: str
    op: str
    warm: str
    reason: str
    min_rows: int = 0
os.environ["LC_ALL"] = "C"


def psql():
    return subprocess.Popen(["psql", "-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=0"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True, bufsize=1)


def script(sql):
    p = psql()
    out, _ = p.communicate(sql)
    return out


def prepare(sql, settings=SETTINGS):
    """a session of its own that disconnects: what the next backend finds is what this one left in the database, not in its memory"""
    out = script(settings + sql)
    err = next((l for l in out.splitlines() if "ERROR" in l), None)
    if err:
        raise RuntimeError("setup: " + err.strip())


def send(p, sql, marker):
    """sql then a marker line: what psql printed in between, and the first error"""
    p.stdin.write(sql + f"\n\\echo {marker}\n")
    out = []
    for l in iter(p.stdout.readline, ""):
        if marker in l:
            break
        out.append(l)
    return out, next((l.strip() for l in out if "ERROR" in l), None)


PEAK_STOP = "select 'PEAK', sift._test_rss_peak_stop();"


def num_of(out, tag):
    return int(next(l for l in out if l.startswith(tag + "|")).strip().split("|")[1])


def measure_mb(setup, warm, op, settings=SETTINGS):
    """setup, then warm (`=`: op itself), in a session of its own, so that the server holds what it holds after those whatever ran before; then a new backend:
    SETTINGS, no transparent huge pages, what malloc can return, op; the peak anonymous memory above what it held before op, in MB. The backend samples its own memory
    (sift._test_rss_peak_start): a reader outside it takes its samples when the runner schedules it, and a statement of 20 ms may fall between two of them"""
    prepare(setup + "\n" + (op if warm.strip() == "=" else warm), settings)
    p = psql()
    out, err = send(p, settings + f"select sift._test_thp_disable();\nselect sift._test_malloc_stats(true);\n{PEAK_STOP}\nselect 'BASE', sift._test_rss_peak_start();", "WARMDONE")
    if err:
        raise RuntimeError("warm: " + err)
    base = num_of(out, "BASE")
    _, err = send(p, op, "OPDONE")
    out, hw_err = send(p, PEAK_STOP + "\nselect 'SCOPE', scope, peak from sift._test_mem_highwater() where parent is null;", "HWDONE")
    p.stdin.write("\\q\n")
    p.wait()
    if err or hw_err:
        raise RuntimeError("op: " + (err or hw_err))
    scopes = {l.split("|")[1]: int(l.strip().split("|")[2]) for l in out if l.startswith("SCOPE|")}
    return (num_of(out, "PEAK") - base) / 1024.0, sum(scopes.values()) / 1048576.0, scopes


def scope_breakdown(name, sizes, first, runs_by_size):
    """what moved: for each memory scope the peak bytes of the run that gave the size's exact value (the smallest total), at every size, and its slope; the slopes of the
    scopes add up to the exact slope of the case. The largest of the runs of a size is shown where it differs"""
    chosen = [min(runs, key=lambda r: sum(r.values())) for runs in runs_by_size]
    rows = sizes[-1] - sizes[first]
    names = sorted({k for c in chosen for k in c} | {k for runs in runs_by_size for r in runs for k in r},
                   key=lambda k: (-abs(chosen[-1].get(k, 0) - chosen[first].get(k, 0)), k))
    mb = lambda v: f"{v / 1048576.0:.2f}"
    lines = []
    for k in names:
        vals = [c.get(k, 0) for c in chosen]
        if not any(vals):
            continue
        high = [max(r.get(k, 0) for r in runs) for runs in runs_by_size]
        spread = f" (largest run {'/'.join(mb(v) for v in high)})" if high != vals else ""
        lines.append(f"SCOPES {name} {k} {'/'.join(mb(v) for v in vals)} MB at {'/'.join(str(n) for n in sizes)} rows, {(vals[-1] - vals[first]) * 1.0 / rows:.1f} B/row{spread}")
    return lines


def build_tables(n, need_d=True, need_bm=True):
    bm = f"create index f{n}_bm on f{n} using sift (title);\n" if need_bm else ""
    dim = f"""create table d{n} as select g as id, g % 7 as cls, 'dim' || g as label from generate_series(1, {n}) g;
alter table d{n} add primary key (id);
create index d{n}_col on d{n} using sift_col (id, cls);
vacuum analyze d{n};
""" if need_d else ""
    script(BUILD_SETTINGS + f"""
drop table if exists f{n}, d{n} cascade;
create table f{n} as
select g as id, g as k_hi, g % 5000 as k_mid, g % 10 as k_lo, (array['DE','FR','US','BR','JP','AR','CL','PE'])[1 + g % 8] as cat,
       'name' || (g::bigint * 7919) % 1000000 as txt, ((g::bigint * 7919) % 29500)::numeric / 100 as amount, (g::bigint * 7919 % 29500)::float8 / 100 as fl,
       timestamp '2025-01-01' + (g::bigint * 311 % 31536000) * interval '1 second' as ts,
       (array['wireless','portable','compact','premium','rugged','slim','smart','classic'])[1 + g % 8] || ' ' ||
       (array['charger','speaker','headphones','keyboard','lamp','monitor','camera'])[1 + (g / 8) % 7] || ' w' || (g % 20000) as title
from generate_series(1, {n}) g;
alter table f{n} add primary key (id);
create index f{n}_col on f{n} using sift_col (k_hi, k_mid, k_lo, cat, txt, amount, fl, ts);
{bm}vacuum analyze f{n};
{dim}""")


def copy_table(n, m, need_bm=True):
    """the scratch tables of a case dropped, and m: {m} made again, a copy of f{n} with its indexes"""
    bm = f"create index m{n}_bm on m{n} using sift (title);\n" if need_bm else ""
    script(BUILD_SETTINGS + f"drop table if exists m{n}, s{n} cascade;\n" + (f"""
create table m{n} as select * from f{n};
alter table m{n} add primary key (id);
create index m{n}_col on m{n} using sift_col (k_hi, k_mid, k_lo, cat, txt, amount, fl, ts);
{bm}vacuum analyze m{n};
""" if m else ""))


def control_table(n):
    script(BUILD_SETTINGS + f"""
drop table if exists c{n} cascade;
create table c{n} as select * from f{n};
alter table c{n} add primary key (id);
create or replace function mem_slope_noop() returns trigger language plpgsql as $$ begin return null; end $$;
create trigger c{n}_noop after update or delete on c{n} for each row execute function mem_slope_noop();
vacuum analyze c{n};
""")


def case_uses_d(c):
    return uses("{d}", c.setup, c.warm, c.op)


def case_uses_bm(c):
    return uses("_bm", c.setup, c.warm, c.op) or uses("@@>", c.setup, c.warm, c.op)


def case_weight(c):
    if c.kind == "leak":
        return 1
    if c.kind == "slope" and c.basis == "sampled" and TRIGGER_DML.match(c.op):
        return 4
    if uses("{m}", c.setup, c.warm, c.op):
        return 3
    if uses("{s}", c.setup, c.warm, c.op) or "create table" in (c.setup + c.op).lower():
        return 2
    return 1


def shard_cases(entries, shard):
    """group MIN_ROWS > 0 cases into shard 1 so other shards avoid large fixture builds; balance remaining cases across the other shards by weight"""
    if shard is None or shard[1] == 1:
        return [c for c, _ in entries]
    i, n = shard
    large = [c for c, mr in entries if mr > 0]
    rest = [c for c, mr in entries if mr == 0]
    buckets = [[] for _ in range(n)]
    weights = [0] * n
    start = 1 if large else 0
    if large:
        buckets[0].extend(large)
    for c in sorted(rest, key=lambda c: (-case_weight(c), c.name)):
        j = min(range(start, n), key=lambda k: (weights[k], len(buckets[k]), k))
        buckets[j].append(c)
        weights[j] += case_weight(c)
    chosen = {c.name for c in buckets[i - 1]}
    return [c for c, _ in entries if c.name in chosen]


def read_cases(only, shard=None, compact=False):
    entries = []
    for l in open(TSV, encoding="utf-8").read().split("\n"):
        if not l.strip() or l.startswith("#"):
            continue
        p = (l.split("\t") + [""] * 10)[:10]
        raw_min = int(p[9] or 0)
        c = Case(p[0], p[1], int(p[2]), p[3], p[4], *(x.replace("\\n", "\n") for x in p[5:8]), p[8], raw_min)
        entries.append((c, raw_min))
    return [c for c in shard_cases(entries, shard) if only is None or re.search(only, c.name)]


def parse_shard(spec):
    if not spec:
        return None
    i, n = (int(x) for x in spec.split("/"))
    assert 1 <= i <= n, f"shard {spec}"
    return i, n


def fixed_window(owner, sizes, trials, budget):
    """Each trial is one complete 1x/4x/16x run, with an independent high water at each size."""
    if not trials or len(sizes) != 3 or sizes[0] <= 0 or list(sizes) != [sizes[0] * k for k in (1, 4, 16)]:
        raise ValueError(f"{owner}: exercise all three input sizes at 1x/4x/16x")
    for run in trials:
        if len(run) != len(sizes):
            raise ValueError(f"{owner}: measure every scale")
        for n, (peak, work) in zip(sizes, run):
            if type(peak) is not int or not 0 <= peak <= budget:
                raise ValueError(f"{owner} at {n}: bound the live peak {peak} to {budget} bytes")
            if type(work) is not int or work <= 0:
                raise ValueError(f"{owner} at {n}: measure useful work on nonempty input")
        for (peak, work), (next_peak, next_work) in zip(run, run[1:]):
            if next_peak > peak:
                raise ValueError(f"{owner}: remove retained input growth ({peak} to {next_peak} bytes)")
            if next_work > 5 * work:
                raise ValueError(f"{owner}: bound adjacent work ({work} to {next_work}) to 5x")


def allowance(slope):
    return max(VARIANCE_ROWS, VARIANCE_PCT * abs(slope))


def gated(basis, sampled, exact):
    return exact if basis == "exact" else sampled


def verdict(slope, ceiling, status):
    if status == "open":
        return "PASS" if CLEAN < ceiling and slope <= ceiling and slope > ceiling * 0.4 else "FAIL"
    return "PASS" if slope <= ceiling else "FAIL"


def uses(key, *sql):
    return any(key in s for s in sql)


def slope_case(sizes, name, setup, warm, op, first=0, control=False, repeats=RUNS, work_mem=WORK_MEM or "1MB"):
    settings = SETTINGS + f"set work_mem='{work_mem}';\n"
    peaks, highs, exact, scopes = [], [], [], []
    for n in sizes:
        fmt = dict(f=f"f{n}", d=f"d{n}", m=f"c{n}" if control else f"m{n}", s=f"s{n}", n=n)
        runs = []
        for _ in range(repeats):
            if control:
                control_table(n)
            elif uses("{m}", setup, warm, op) or uses("{s}", setup, warm, op):
                copy_table(n, uses("{m}", setup, warm, op), uses("_bm", setup, warm, op) or uses("@@>", setup, warm, op))
            runs.append(measure_mb(setup.removeprefix("@other ").format(**fmt), warm if warm == "=" else warm.format(**fmt), op.format(**fmt), settings))
        peaks.append(min(r[0] for r in runs))
        highs.append(max(r[0] for r in runs))
        exact.append(min(r[1] for r in runs))
        scopes.append([r[2] for r in runs])
    return per_row(sizes, peaks, first), peaks, highs, per_row(sizes, exact, first), scopes


def per_row(sizes, mb, first=0):
    return (mb[-1] - mb[first]) * 1048576.0 / (sizes[-1] - sizes[first])


def report_slope(sizes, c, peaks, highs, scopes, net=None):
    """the SLOPE line of a slope or plateau case from what its backends measured at each size: no PostgreSQL, so a recorded vector gives the line the live run gave"""
    first = 1 if c.kind == "plateau" else 0
    slope, exact = per_row(sizes, peaks, first), per_row(sizes, [min(sum(r.values()) for r in runs) / 1048576.0 for runs in scopes], first)
    v = verdict(gated(c.basis, slope, exact), c.ceiling, c.status) if net is None else net_verdict(slope - net, exact, c)
    shown = '/'.join(f'{p:.1f}' for p in peaks)
    basis = c.basis if net is None else f"net_trigger (control {net:.0f} B/row, net {slope - net:.0f} B/row, at most {min(c.ceiling, NET_CEILING)}; scopes at most {NET_SCOPES})"
    return v == "PASS", (f"SLOPE {c.name} slope {slope:.0f} B/row (peaks {shown} MB at {'/'.join(str(s) for s in sizes)} rows{', slope from ' + str(sizes[1]) if c.kind == 'plateau' else ''}), "
                         f"memory scopes {exact:.1f} B/row, ceiling {c.ceiling} [{c.status}] on {basis} {v}"), slope, [f"{p:.1f}" if p == h else f"{p:.1f}-{h:.1f}" for p, h in zip(peaks, highs)], exact, \
        scope_breakdown(c.name, sizes, first, scopes) if v == "FAIL" and c.basis == "exact" else []


def replay_vectors(cases, vectors):
    """offline re-evaluation: every case from the vector `run --save-vectors` recorded for it, none measured. Its lines are REPLAY, not SLOPE: a gate that reads
    SLOPE lines (test/t/mem/*.sh) cannot pass on a vector it did not measure"""
    missing = [c.name for c in cases if c.name not in vectors]
    if missing:
        raise ValueError(f"no recorded vector for {', '.join(missing)}")
    def replayed(sizes, c, work_mem):
        ok, line, *rest = report_slope(c=c, **vectors[c.name])
        return (ok, "REPLAY " + line.removeprefix("SLOPE "), *rest)
    return run_cases(0, cases, runner=replayed)


def leak_case(n, name, op, work_mem):
    fmt = dict(f=f"f{n}", d=f"d{n}", n=n)
    sql = op.format(**fmt).rstrip(";")
    out = script(SETTINGS + f"""set work_mem='{work_mem}';
create temp table leakres(i int, kb bigint);
do $$ declare i int; begin for i in 1..60 loop execute $q${sql}$q$; if i in (10, 60) then insert into leakres select i, sum(total_bytes)/1024 from pg_backend_memory_contexts; end if; end loop; end $$;
select string_agg(i || ':' || kb, ' ' order by i) from leakres;""")
    m = re.search(r"10:(\d+) 60:(\d+)", out)
    if not m:
        raise RuntimeError("leak: " + out.strip()[-200:])
    return int(m.group(2)) - int(m.group(1))


def drop_scratch():
    """drop every per-case table left behind in public, keeping only the shared f{n} and d{n} fixtures"""
    script(
        "do $$ declare r record; begin "
        "for r in select tablename from pg_tables where schemaname = 'public' and tablename !~ '^[fd][0-9]+$' "
        "loop execute 'drop table if exists ' || quote_ident(r.tablename) || ' cascade'; end loop; end $$;"
    )


def run_case(sizes, c, work_mem, recorded=None):
    """one SLOPE line, and whether the case passed"""
    try:
        if c.kind == "leak":
            grown = leak_case(sizes[1], c.name, c.op, work_mem)
            ok = grown <= LEAK_KB
            return ok, f"SLOPE {c.name} leak {grown} kB over 50 repeats, at most {LEAK_KB} kB {'PASS' if ok else 'FAIL'}", None, None, None, []
        _, peaks, highs, _, scopes = slope_case(sizes, c.name, c.setup, c.warm, c.op, 1 if c.kind == "plateau" else 0, work_mem=work_mem)
        vector = dict(sizes=list(sizes), peaks=peaks, highs=highs, scopes=scopes, net=trigger_net(sizes, c, work_mem))
        if recorded is not None:
            recorded[c.name] = vector
        return report_slope(c=c, **vector)
    finally:
        drop_scratch()


def trigger_net(sizes, c, work_mem):
    """the slope the same statement has on a heap with a no-op row trigger (PostgreSQL's own queue), or None for a case that is not a heap trigger DML"""
    if c.kind != "slope" or c.basis != "sampled" or not TRIGGER_DML.match(c.op):
        return None
    return slope_case(sizes, c.name, c.setup, c.warm, c.op, control=True, work_mem=work_mem)[0]


def net_verdict(net, exact, c):
    return "PASS" if verdict(net, min(c.ceiling, NET_CEILING), c.status) == "PASS" and exact <= NET_SCOPES else "FAIL"


def run_cases(rows, cases, compact=False, runner=run_case):
    bad = 0
    for c in cases:
        t0 = time.time()
        try:
            case_sizes = sizes_of(max(c.min_rows, rows))
            work_mem = WORK_MEM or ("256kB" if compact and not c.min_rows else "1MB")
            max_attempts = 3 if compact and c.basis == "sampled" else 1
            for attempt in range(max_attempts):
                ok, line, *_, breakdown = runner(case_sizes, c, work_mem)
                if ok or attempt == max_attempts - 1:
                    break
                print("RETRY " + line.removeprefix("SLOPE "), flush=True)
        except RuntimeError as e:
            ok, line, breakdown = False, f"SLOPE {c.name} {c.kind} ERROR {e}", []
        print("\n".join([line, *breakdown]), flush=True)
        print(f"TIME {c.name} {time.time() - t0:.1f}", flush=True)
        bad += not ok
    return bad


def sizes_of(rows):
    return [rows, rows * 2, rows * 4]


def build_all(rows, cases):
    by_size = {}
    for c in cases:
        for n in sizes_of(max(c.min_rows, rows)):
            need_d, need_bm = by_size.get(n, (False, False))
            by_size[n] = (need_d or case_uses_d(c), need_bm or case_uses_bm(c))
    if not by_size:
        return
    with concurrent.futures.ThreadPoolExecutor(len(by_size)) as ex:
        for f in [ex.submit(build_tables, n, need_d, need_bm) for n, (need_d, need_bm) in sorted(by_size.items())]:
            f.result()


def run(rows, only, shard, reverse, compact, save=None, replay=None):
    cases = read_cases(only, shard, compact)
    cases = cases[::-1] if reverse else cases
    if replay:
        return 1 if replay_vectors(cases, json.loads(Path(replay).read_text(encoding="utf-8"))) else 0
    if not os.path.exists("/proc/self/status"):
        print("SKIP needs /proc")
        return 0
    build_all(rows, cases)
    recorded = {} if save else None
    bad = run_cases(rows, cases, compact, runner=lambda sizes, c, work_mem: run_case(sizes, c, work_mem, recorded))
    if save:
        Path(save).write_text(json.dumps(recorded, sort_keys=True), encoding="utf-8")
    return 1 if bad else 0


def spread_ok(a, b):
    return abs(a - b) <= max(VARIANCE_ROWS, VARIANCE_PCT * max(abs(a), abs(b)))


def slopes_of(text):
    return {m[1]: float(m[2]) for m in re.finditer(r"^SLOPE (\S+) slope (-?\d+) B/row", text, re.M)}


def compare(a_text, b_text, what="compare"):
    a, b = slopes_of(a_text), slopes_of(b_text)
    bad = 0
    for name in sorted(a.keys() | b.keys()):
        ok = name in a and name in b and spread_ok(a[name], b[name])
        print(f"SLOPE {name} {what} {a.get(name)} B/row against {b.get(name)} B/row, at most max({VARIANCE_ROWS:.0f} B/row, {VARIANCE_PCT:.0%}) apart {'PASS' if ok else 'FAIL'}")
        bad += not ok
    return 1 if bad else 0


def determinism(rows, only):
    """the same cases forward, forward again and in reverse, in fresh backends: what a slope depends on is the case, not the order or the run. Each size is measured
    once: the least of two runs, which the gate takes against a sampler's noise, would hide a run that differs"""
    cases = [c for c in read_cases(only) if c.kind == "slope"]
    build_all(rows, cases)
    runs = {k: {} for k in ("first", "again", "reverse")}
    for tag, order in (("first", cases), ("again", cases), ("reverse", cases[::-1])):
        for c in order:
            runs[tag][c.name] = slope_case(sizes_of(max(c.min_rows, rows)), c.name, c.setup, c.warm, c.op, repeats=1)
    bad = 0
    for name in (c.name for c in cases):
        exact = [runs[t][name][3] for t in runs]
        sampled = "/".join(f"{runs[t][name][0]:.0f}" for t in runs)
        peaks = "; ".join("/".join(f"{p:.1f}" for p in runs[t][name][1]) for t in runs)
        ok = all(spread_ok(exact[0], e) for e in exact[1:])
        print(f"SLOPE {name} determinism {'/'.join(f'{e:.0f}' for e in exact)} B/row of memory scopes (first, again, reverse), at most max({VARIANCE_ROWS:.0f} B/row, {VARIANCE_PCT:.0%}) apart; "
              f"sampled peaks {sampled} B/row ({peaks} MB) {'PASS' if ok else 'FAIL'}", flush=True)
        bad += not ok
    return 1 if bad else 0


def check_snapshots(phase, digest, trial):
    """Validate coherent barriers and the last summary against independently counted fixture totals."""
    def require(ok, reason):
        if not ok:
            raise ValueError(f"{phase['id']} ({phase['fixture']}): {reason}")

    workers, planned = trial["launched"], trial["planned"]
    require(0 <= workers <= planned, "verify actual worker launch")
    participants = set(range(workers + 1))
    resources = {r["id"]: r for r in phase["resources"]}
    slots = {(i, k) for i in [None, *participants] for k in resources}
    last = {}
    execution = None
    initial_seq = {}
    barriers = trial["snapshots"]
    require(len(barriers) >= 3, "publish two live checkpoints and a final summary")
    for key, spec in resources.items():
        if spec["reduction"] == "sum":
            require(key in trial["expected"] and len(trial["expected"][key]) == len(barriers),
                    f"{key}: provide independent counts for every checkpoint")
        else:
            require(key in trial["maximum"] and type(trial["maximum"][key]) is int,
                    f"{key}: specify the independently computed window capacity")
    for index, snapshot in enumerate(barriers):
        final = index == len(barriers) - 1
        rows = {}
        for r in snapshot:
            key, pid = r["resource_id"], r["participant_id"]
            require(key in resources, f"bind {key} in the phase registry")
            spec = resources[key]
            identity = (r["schema_digest"], r["phase_id"], r["path_id"], r["unit"], r["owner_id"])
            require(identity == (digest, phase["id"], phase["variant"], spec["unit"], spec["site"]),
                    f"{key}: match the registry digest, phase, path, unit and owner")
            operation = (r["registry_epoch"], r["db_oid"], r["leader_pid"], r["leader_start"],
                         r["generation"], r["phase_seq"], r["pass_no"])
            if execution is None:
                execution = operation
            require(r["operation_id"] == phase["operation"] and r["generation"] and execution == operation,
                    "read one operation generation, phase and pass")
            require(r["source"] == ("last" if final else "live"), "capture live barriers before completion")
            require(r["scope"] == ("aggregate" if pid is None else "participant"), "separate aggregate and participant")
            require((r["planned"], r["launched"], r["attached"]) == (planned, workers, workers),
                    "report every launched worker")
            require(r["measurement_state"] == "measured", f"{key}: publish a complete measurement")
            require(r["status"] == "complete" if final else r["status"] in ("running", "waiting", "spilling"),
                    f"{key}: report a successful phase")
            require(not final or r["finished"] == workers, "finish every launched worker")
            slot = (pid, key)
            require(slot not in rows, f"{slot}: charge a shared owner only once")
            rows[slot] = r
            initial_seq.setdefault(slot, r["update_seq"])
            if index == len(barriers) - 2:
                require(r["update_seq"] > initial_seq[slot], f"{slot}: advance between live barriers")
            gauge = spec["reduction"] == "gauge"
            field = "total" if spec["reduction"] == "sum" else "concurrent_peak"
            value = r[field]
            require(type(value) is int and value >= 0, f"{slot}: report {field} even at zero")
            if slot in last:
                prev = last[slot]
                require(r["participant_pid"] == prev["participant_pid"], f"{slot}: keep the same participant")
                require(r["update_seq"] >= prev["update_seq"] and value >= prev[field],
                        f"{slot}: preserve monotone checkpoints")
                require(r["update_seq"] != prev["update_seq"] or r == prev, f"{slot}: publish each change")
            if spec["kind"] == "hard":
                require(r["bound_state"] == "finite" and type(r["effective_bound"]) is int and
                        value <= r["effective_bound"], f"{slot}: enforce the declared limit before admission")
            if gauge:
                require(type(r["current_value"]) is int and 0 <= r["current_value"] <= value,
                        f"{slot}: measure current and peak together")
                require(not final or r["current_value"] == 0, f"{slot}: release the live window")
                if r["reserved"] is not None:
                    require(r["current_value"] <= r["reserved"] <= value, f"{slot}: conserve reservations")
                    require(not final or not r["reserved"], f"{slot}: return the reservation")
        require(rows.keys() == slots, f"report all workers and metrics, missing {slots - rows.keys()}")
        for key, spec in resources.items():
            total = rows[None, key]
            parts = [rows[i, key] for i in participants]
            if spec["reduction"] == "sum":
                require(total["total"] == sum(p["total"] for p in parts), f"{key}: fold each participant once")
                require(total["total"] == trial["expected"][key][index], f"{key}: match the fixture count")
            else:
                peak = total["concurrent_peak"]
                require(max(p["concurrent_peak"] for p in parts) <= peak <= trial["maximum"][key],
                        f"{key}: verify the concurrent peak against the fixture capacity")
                if spec["reduction"] == "gauge":
                    require(total["current_value"] == sum(p["current_value"] for p in parts),
                            f"{key}: account for each live owner once")
                    if any(r["reserved"] is not None for r in [total, *parts]):
                        require(all(type(p["reserved"]) is int for p in parts) and
                                total["reserved"] == sum(p["reserved"] for p in parts),
                                f"{key}: reconcile reservations with the aggregate")
                if spec["unit"] == "bytes":
                    require(total["concurrent_peak"] <= trial["budget_bytes"], f"{key}: enforce the byte budget")
        last = rows


def replay(path):
    root = Path(__file__).resolve().parents[2]
    inventory = json.loads(subprocess.check_output([root / "scripts/gen/limits.sh", "--inventory"]))
    phases = {p["case"]: p for p in inventory["phases"]}
    trials = json.loads(path.read_text())
    if not trials:
        raise ValueError("record at least one diagnostic trial")
    for trial in trials:
        if trial["case"] not in phases:
            raise ValueError(f"{trial['case']}: register a fixture before replay")
        check_snapshots(phases[trial["case"]], inventory["schema_digest"], trial)
    print(f"resource checkpoints: {len(trials)} trials passed")


def snapshot_selftest():
    from copy import deepcopy
    specs = [("grant", "bytes", "gauge"), ("claims", "count", "sum"), ("spill", "bytes", "sum"),
             ("retained", "rows", "gauge")]
    resources = [dict(id=k, unit=u, reduction=m, site="owner", kind="hard" if m == "gauge" else "model")
                 for k, u, m in specs]
    phase = dict(id="group", operation="group", fixture="grouped", variant="hash", resources=resources)
    cap = 65536
    trial = dict(planned=4, launched=1, budget_bytes=cap, maximum={"grant": cap, "retained": 0},
                 expected={"claims": [1, 1, 2, 2], "spill": [0] * 4}, snapshots=[])
    for step in (1, 1, 2, 3):
        snapshot = []
        for pid in (None, 0, 1):
            for key, unit, mode in specs:
                current = cap if key == "grant" and step < 3 and pid in (None, step - 1) else 0
                peak = cap if key == "grant" and (pid != 1 or step > 1) else 0
                count = min(step, 2) if pid is None else int(pid < step)
                snapshot.append(dict(schema_digest="schema", phase_id="group", path_id="hash", owner_id="owner",
                                     operation_id="group", generation=1, registry_epoch="epoch", db_oid=1,
                                     leader_pid=10, leader_start="start", phase_seq=1, pass_no=1,
                                     participant_pid=None if pid is None else 10 + pid, participant_id=pid,
                                     scope="aggregate" if pid is None else "participant",
                                     source="last" if step == 3 else "live", planned=4, launched=1, attached=1,
                                     finished=int(step == 3), status="complete" if step == 3 else "waiting",
                                     resource_id=key, unit=unit, update_seq=step, measurement_state="measured",
                                     bound_state="finite", effective_bound=cap,
                                     concurrent_peak=peak if mode == "gauge" else None,
                                     current_value=current if mode == "gauge" else None,
                                     reserved=current if key == "grant" else None,
                                     total=count if key == "claims" else 0))
        trial["snapshots"].append(snapshot)
    check_snapshots(phase, "schema", trial)
    empty = deepcopy(trial)
    empty["expected"]["claims"] = [0] * 4
    for snapshot in empty["snapshots"]:
        for row in snapshot:
            row["total"] = 0
    check_snapshots(phase, "schema", empty)

    def reject(bad, reason):
        try:
            check_snapshots(phase, "schema", bad)
        except ValueError as e:
            assert reason in str(e), e
        else:
            raise AssertionError("accepted " + reason)

    for reason, participants, key, changes in [
        ("unit", [None], "grant", dict(unit="pages")),
        ("complete measurement", [None], "grant", dict(measurement_state="unavailable")),
        ("limit before admission", [None], "grant", dict(concurrent_peak=cap + 1)),
        ("fold each", [0], "claims", dict(total=2)),
        ("conserve reservations", [0], "grant", dict(reserved=cap + 1)),
        ("account for each", [1], "grant", dict(current_value=cap, concurrent_peak=cap, reserved=cap)),
        ("fixture count", [None, 0], "claims", dict(total=0)),
        ("fixture count", [None, 0], "spill", dict(total=1)),
        ("fixture capacity", [None, 0], "retained", dict(concurrent_peak=1, current_value=1)),
        ("operation generation", [None], "claims", dict(generation=2)),
        ("operation generation", [None], "claims", dict(pass_no=2)),
        ("reconcile reservations", [1], "grant", dict(reserved=1, concurrent_peak=1)),
        ("report concurrent_peak", [0], "grant", dict(concurrent_peak=None)),
    ]:
        bad = deepcopy(trial)
        for row in bad["snapshots"][0]:
            if row["participant_id"] in participants and row["resource_id"] == key:
                row.update(changes)
        reject(bad, reason)
    bad = deepcopy(trial)
    bad["snapshots"][0] = [r for r in bad["snapshots"][0] if r["participant_id"] != 1]
    reject(bad, "all workers")
    bad = deepcopy(trial)
    bad["snapshots"][0].append(bad["snapshots"][0][0])
    reject(bad, "only once")
    bad = deepcopy(trial)
    bad["maximum"]["grant"] = cap - 1
    reject(bad, "fixture capacity")
    trial["expected"]["spill"][-1] = 1
    reject(trial, "spill: match the fixture count")


def retry_policy_selftest():
    def replay_batch(cases, traces, compact=True):
        calls = {c.name: 0 for c in cases}

        def stub(sizes, c, wm):
            idx = calls[c.name]
            calls[c.name] += 1
            res = traces[c.name][idx]
            if isinstance(res, Exception):
                raise res
            return res

        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            bad = run_cases(16384, cases, compact=compact, runner=stub)
        out = buf.getvalue().splitlines()
        slopes = [l for l in out if l.startswith("SLOPE ")]
        scopes = [l for l in out if l.startswith("SCOPES ")]
        retries = [l for l in out if l.startswith("RETRY ")]
        return bad, calls, slopes, scopes, retries

    c_exact = Case("exact_fail", "slope", 12, "exact", "clean", "", "select 1;", "", "")
    c_leak = Case("ctx_leak", "leak", 12, "contexts", "clean", "", "select 1;", "", "")
    c_sampled = Case("sampled_retry", "slope", 12, "sampled", "clean", "", "select 1;", "", "")

    exact_fail = (False, "SLOPE exact_fail slope 5 B/row (peaks 0.1/0.2/0.3 MB at 16384/32768/65536 rows), memory scopes 40.0 B/row, ceiling 12 [clean] on exact FAIL",
                  5.0, ["0.1", "0.2", "0.3"], 40.0, ["SCOPES exact_fail s 0.00/0.00/1.00 MB at 16384/32768/65536 rows, 40.0 B/row"])
    exact_pass = (True, "SLOPE exact_fail slope 5 B/row (peaks 0.1/0.2/0.3 MB at 16384/32768/65536 rows), memory scopes 4.0 B/row, ceiling 12 [clean] on exact PASS",
                  5.0, ["0.1", "0.2", "0.3"], 4.0, [])
    leak_fail = (False, "SLOPE ctx_leak leak 1024 kB over 50 repeats, at most 512 kB FAIL", None, None, None, [])
    leak_pass = (True, "SLOPE ctx_leak leak 64 kB over 50 repeats, at most 512 kB PASS", None, None, None, [])
    samp_fail = (False, "SLOPE sampled_retry slope 25 B/row (peaks 0.1/0.2/1.4 MB at 16384/32768/65536 rows), memory scopes 0.0 B/row, ceiling 12 [clean] on sampled FAIL",
                 25.0, ["0.1", "0.2", "1.4"], 0.0, [])
    samp_pass = (True, "SLOPE sampled_retry slope 4 B/row (peaks 0.1/0.2/0.3 MB at 16384/32768/65536 rows), memory scopes 0.0 B/row, ceiling 12 [clean] on sampled PASS",
                 4.0, ["0.1", "0.2", "0.3"], 0.0, [])

    bad, calls, slopes, scopes, retries = replay_batch([c_exact], {"exact_fail": [exact_fail, exact_pass]}, compact=True)
    assert bad == 1 and calls == {"exact_fail": 1} and not retries and slopes == [exact_fail[1]] and scopes == exact_fail[5]

    bad, calls, slopes, scopes, retries = replay_batch([c_leak], {"ctx_leak": [leak_fail, leak_pass]}, compact=True)
    assert bad == 1 and calls == {"ctx_leak": 1} and not retries and slopes == [leak_fail[1]] and not scopes

    bad, calls, slopes, scopes, retries = replay_batch([c_sampled], {"sampled_retry": [samp_fail, samp_pass]}, compact=True)
    assert bad == 0 and calls == {"sampled_retry": 2} and len(retries) == 1 and slopes == [samp_pass[1]] and not scopes

    bad, calls, slopes, scopes, retries = replay_batch([c_sampled], {"sampled_retry": [samp_fail, samp_fail, samp_fail]}, compact=True)
    assert bad == 1 and calls == {"sampled_retry": 3} and len(retries) == 2 and slopes == [samp_fail[1]] and not scopes

    bad, calls, slopes, scopes, retries = replay_batch([c_sampled], {"sampled_retry": [samp_fail, samp_pass]}, compact=False)
    assert bad == 1 and calls == {"sampled_retry": 1} and not retries and slopes == [samp_fail[1]] and not scopes

    bad, calls, slopes, scopes, retries = replay_batch([c_sampled], {"sampled_retry": [RuntimeError("boom"), samp_pass]}, compact=True)
    assert bad == 1 and calls == {"sampled_retry": 1} and not retries and len(slopes) == 1 and " ERROR boom" in slopes[0] and not scopes

    bad, calls, slopes, scopes, retries = replay_batch(
        [c_exact, c_leak, c_sampled],
        {"exact_fail": [exact_fail, exact_pass], "ctx_leak": [leak_fail, leak_pass], "sampled_retry": [samp_fail, samp_pass]},
        compact=True,
    )
    assert bad == 2 and calls == {"exact_fail": 1, "ctx_leak": 1, "sampled_retry": 2}
    assert [l.split()[1] for l in slopes] == ["exact_fail", "ctx_leak", "sampled_retry"]
    assert sum(not l.endswith(" PASS") for l in slopes) == bad
    assert scopes == exact_fail[5] and len(retries) == 1

    f1_tsv = Path(__file__).resolve().parents[2] / "test/mem/slope-f1.tsv"
    f1_bases = [l.split("\t")[3] for l in f1_tsv.read_text(encoding="utf-8").splitlines() if l.strip() and not l.startswith("#")]
    assert f1_bases and all(b == "sampled" for b in f1_bases), f"slope-f1.tsv must stay sampled-only: {f1_bases}"


def replayed_in(gate):
    """the lines of a TAP gate that would take a slope from a recorded vector instead of measuring it (a replay, a vector read back); writing one (--save-vectors) is not reading it"""
    return [l.strip() for l in gate.splitlines() if re.search(r"replay|json\.load", l, re.I) and not l.lstrip().startswith("#")]


def exact_replay_selftest():
    """the exact verdicts of slope_exact.sh from recorded vectors: the gate itself measures every case (its CI path reads no vector)"""
    gate = Path(__file__).resolve().parents[2] / "test/t/mem/slope_exact.sh"
    assert not replayed_in(gate.read_text(encoding="utf-8")), f"{gate.name} must measure every case live, not replay: {replayed_in(gate.read_text(encoding='utf-8'))}"
    for line in ('out=$(slope "$(dir mx)/cases.tsv" --replay-from "$(dir mx)/probe.json" --replay merge_under=probe)',
                 'python3 -I "$REPO/scripts/mem/slope.py" run --replay "$(dir mx)/vectors.json"', "m.replay_vectors(cases, json.load(open(f)))"):
        assert replayed_in(line), line
    assert not replayed_in("# a comment may say --replay") and not replayed_in('out=$(slope "$(dir mx)/cases.tsv" --save-vectors "$(dir mx)/cases.vectors")')

    sizes = [30000, 60000, 120000]
    span = sizes[-1] - sizes[0]
    # the merge: its scopes grow 45 + 35 = 80 B/row while the resident peak falls; the update: 2 B/row of scopes while the resident peak rises 200 B/row
    merge = dict(sizes=sizes, peaks=[12.0, 9.0, 6.0], highs=[12.0, 9.5, 6.0], net=None, scopes=[
        [{"merge_window": 0, "merge_inputs": 0, "write_buffer": 131072}],
        [{"merge_window": 45 * 30000, "merge_inputs": 35 * 30000, "write_buffer": 131072}, {"merge_window": 45 * 40000, "merge_inputs": 35 * 30000, "write_buffer": 131072}],
        [{"merge_window": 45 * span, "merge_inputs": 35 * span, "write_buffer": 131072}]])
    flat = dict(sizes=sizes, peaks=[1.0, 10.0, 1.0 + 200 * span / 1048576.0], highs=[1.0, 10.0, 1.0 + 200 * span / 1048576.0], scopes=[
        [{"write_buffer": 131072}], [{"write_buffer": 131072 + 2 * 30000}], [{"write_buffer": 131072 + 2 * span}]])
    at, under = math.ceil(80 + allowance(80)), int(80 - allowance(80))
    cases = [Case("merge_at", "slope", at, "exact", "open", "", "select 1;", "", ""), Case("merge_under", "slope", under, "exact", "open", "", "select 1;", "", ""),
             Case("merge_clean", "slope", CLEAN, "exact", "clean", "", "select 1;", "", ""), Case("update_flat", "slope", CLEAN, "exact", "clean", "", "select 1;", "", "")]
    vectors = {"merge_at": merge, "merge_under": merge, "merge_clean": merge, "update_flat": flat}

    def replayed(cs, vs):
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            bad = replay_vectors(cs, vs)
        return bad, buf.getvalue().splitlines()

    bad, out = replayed(cases, vectors)
    lines = [l for l in out if l.startswith("REPLAY ")]
    scopes = [l for l in out if l.startswith("SCOPES ")]
    assert not [l for l in out if l.startswith("SLOPE ")], "a replayed case prints no SLOPE line: a gate that reads SLOPE lines measured them"
    assert [l.split()[1] for l in lines] == [c.name for c in cases]
    assert [l.rsplit(" ", 1)[1] for l in lines] == ["PASS", "FAIL", "FAIL", "PASS"] and bad == 2 == sum(not l.endswith(" PASS") for l in lines)
    assert "slope -70 B/row" in lines[1] and "memory scopes 80.0 B/row" in lines[1], "a falling resident peak does not pass an exact case"
    assert "slope 200 B/row" in lines[3] and "memory scopes 2.0 B/row" in lines[3], "a rising resident peak does not fail an exact case"
    for name in ("merge_under", "merge_clean"):
        own = [l for l in scopes if l.startswith(f"SCOPES {name} ")]
        assert len(own) >= 2 and abs(sum(float(re.search(r", (-?[0-9.]+) B/row", l)[1]) for l in own) - 80.0) < 0.2, own
    assert not [l for l in scopes if l.split()[1] in ("merge_at", "update_flat")], "a case that passes prints no scopes"
    assert "largest run" in next(l for l in scopes if " merge_window " in l), "the larger repeat of a size is shown, the smaller gives the slope"
    assert replayed([cases[0], cases[3]], vectors)[0] == 0
    try:
        replayed(cases, {k: v for k, v in vectors.items() if k != "merge_under"})
    except ValueError as e:
        assert "no recorded vector for merge_under" in str(e), e
    else:
        raise AssertionError("replayed a case without its vector")


def selftest():
    snapshot_selftest()
    retry_policy_selftest()
    exact_replay_selftest()
    sizes, budget = [4, 16, 64], 65536
    valid = [(budget, n) for n in sizes]
    fixed_window("group", sizes, [valid, valid], budget)
    for bad, reason in [
        ([(budget, 4), (budget + 1, 16), (0, 64)], "live peak"),
        ([(n, n) for n in sizes], "retained input"),
        ([(0, n * n) for n in sizes], "adjacent work"),
        ([(budget, 4), (budget, 0), (budget, 64)], "useful work"),
        ([(None, 4), *valid[1:]], "live peak"),
        (valid[:-1], "every scale"),
    ]:
        try:
            fixed_window("group", sizes, [valid, bad, valid], budget)
        except ValueError as e:
            assert reason in str(e), e
        else:
            raise AssertionError(f"accepted {reason}")

    assert verdict(5, CLEAN, "clean") == "PASS"
    assert verdict(CLEAN + 1, CLEAN, "clean") == "FAIL"
    assert verdict(90, 140, "open") == "PASS"
    assert verdict(160, 140, "open") == "FAIL"
    assert verdict(10, 140, "open") == "FAIL"
    assert verdict(-80, 64, "noise") == "PASS" and verdict(65, 64, "noise") == "FAIL"
    assert spread_ok(13, 11) and not spread_ok(13, 10) and spread_ok(200, 235) and not spread_ok(200, 240)
    with contextlib.redirect_stdout(io.StringIO()):
        assert compare("SLOPE a slope 10 B/row", "SLOPE a slope 12 B/row") == 0 and compare("SLOPE a slope 10 B/row", "SLOPE a slope 40 B/row") == 1
    assert scope_breakdown("x", [10, 20, 40], 0, [[{"a": 1048576, "b": 0}], [{"a": 1048576}, {"a": 3145728}], [{"a": 1048576, "b": 4194304}, {"a": 1048576, "b": 2097152}]]) == [
        "SCOPES x b 0.00/0.00/2.00 MB at 10/20/40 rows, 69905.1 B/row (largest run 0.00/0.00/4.00)",
        "SCOPES x a 1.00/1.00/1.00 MB at 10/20/40 rows, 0.0 B/row (largest run 1.00/3.00/1.00)"]
    assert gated("exact", 53, 73) == 73 and gated("sampled", 53, 73) == 53
    assert verdict(gated("sampled", 53, 73), 62, "open") == "PASS" and verdict(gated("exact", 53, 73), 62, "open") == "FAIL" and verdict(gated("exact", 53, 73), 84, "open") == "PASS"
    assert verdict(gated("exact", 3, 60), 61, "open") == "PASS" and verdict(gated("exact", 3, 62), 61, "open") == "FAIL" and verdict(gated("exact", 80, 4), 6, "clean") == "PASS"
    assert math.ceil(73.4 + allowance(73.4)) == 85 and allowance(4) == 2
    case = Case("x", "slope", 12, "sampled", "clean", "", "update {m} set a = 1;", "", "")
    assert net_verdict(6, 2, case) == "PASS" and net_verdict(7, 2, case) == "FAIL" and net_verdict(6, 3, case) == "FAIL"
    assert trigger_net([], case._replace(basis="exact"), 0) is None and trigger_net([], case._replace(op="select 1"), 0) is None
    assert [bool(TRIGGER_DML.match(s)) for s in ("update {m} set a = 1;", "delete from {m};", "update {s} set a = 1;", "select 1 from {m}")] == [True, True, False, False]
    cases = read_cases(None)
    names = [c.name for c in cases]
    assert len(names) == len(set(names)), "a case name twice"
    for c in cases:
        assert c.kind in KINDS and c.status in STATUSES and c.basis in BASES, c.name
        assert (c.basis == "contexts") == (c.kind == "leak"), f"{c.name}: a leak is measured in memory contexts, a slope is not"
        assert c.basis != "exact" or c.status != "noise", f"{c.name}: the memory scopes are exact, a noise row is a sampled one"
        assert (c.status == "clean") == (c.ceiling <= CLEAN), f"{c.name}: a clean row has a ceiling of at most {CLEAN}, any other has more"
        assert (c.status == "clean") == (not c.reason), f"{c.name}: an open or noise row says why in its REASON column, a clean row has none"
        assert c.op.strip() and "@other" not in c.warm + c.op, c.name
        assert not re.search(r"\{(?!f\}|d\}|m\}|s\}|n\})", c.setup + c.warm + c.op), f"{c.name}: placeholders are {{f}} {{d}} {{m}} {{s}} {{n}}"
        assert not re.search(r"(?i)\bset (work_mem|maintenance_work_mem)", c.setup + c.warm + c.op), f"{c.name}: the gate sets the memory settings"
    for k in (1, 2, 3, 4):
        assert sorted(c.name for i in range(1, k + 1) for c in read_cases(None, (i, k))) == sorted(names), f"{k} shards are the cases, each once"
        for i in range(1, k + 1):
            assert [c.name for c in read_cases(None, (i, k), compact=False)] == [c.name for c in read_cases(None, (i, k), compact=True)], f"shard {i}/{k} matches across compact"
    s4 = [read_cases(None, (i, 4), compact=True) for i in range(1, 5)]
    assert all(c.min_rows > 0 for c in s4[0]) and s4[0], "shard 1/4 holds the MIN_ROWS > 0 cases"
    assert all(c.min_rows == 0 for shard_list in s4[1:] for c in shard_list), "shards 2..4 hold no MIN_ROWS > 0 cases"
    assert read_cases("^merge$")[0].min_rows == 100000, "MIN_ROWS applies even without --compact"
    w = [sum(case_weight(c) for c in shard_list) for shard_list in s4[1:]]
    assert max(w) - min(w) <= 4, f"shards 2..4 weights skewed: {w}"
    assert case_uses_d(Case("a", "slope", 12, "sampled", "clean", "", "select 1 from {d};", "", "")) and not case_uses_d(case)
    assert case_uses_bm(Case("a", "slope", 12, "sampled", "clean", "", "select 1 from {f} where title @@> 'a';", "", ""))
    assert case_uses_bm(Case("a", "slope", 12, "sampled", "clean", "", "select sift.verify('{m}_bm');", "", "")) and not case_uses_bm(case)
    print("mem-slope selftest: ok")
    return 0


def arg(name, default=None):
    return sys.argv[sys.argv.index(name) + 1] if name in sys.argv else default


if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else "run"
    only, shard = arg("--only"), parse_shard(arg("--shard", os.environ.get("MEM_SLOPE_SHARD")))
    compact = "--compact" in sys.argv
    rows = int(arg("--rows", 16384 if compact else 50000))
    if cmd == "selftest":
        sys.exit(selftest())
    if cmd == "replay":
        sys.exit(replay(Path(sys.argv[2])))
    if cmd == "list":
        print("\n".join(c.name for c in read_cases(only, shard)))
        sys.exit(0)
    if cmd == "compare":
        sys.exit(compare(open(sys.argv[2]).read(), open(sys.argv[3]).read()))
    if cmd == "determinism":
        sys.exit(determinism(rows, only))
    sys.exit(run(rows, only, shard, "--reverse" in sys.argv, compact, arg("--save-vectors"), arg("--replay")))
