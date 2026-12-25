#!/usr/bin/env python3
"""The legacy memory gate: the kinds the slope gate of scripts/mem/slope.py does not measure, each in exact bytes of memory contexts, never a resident-memory peak (test/mem/slope-legacy.tsv): leakx, cap, evict, pinned, and the idle series.
The memory of a merge against the rows is proven in exact bytes by test/t/col/merge/exact_memory.sh.

Each case runs in a new backend with work_mem and maintenance_work_mem at 1 MB, on tables of N, 2N and 4N rows (50,000 by default). A clean leakx case has the ceiling 0 and may not grow
the memory of the contexts of its backend by more than LEAK_KB over its repeats; an open one (a defect to fix, and its row goes to clean with the fix) keeps the ceiling in kB it was measured at, and a case far under it fails too,
so that a fix is not left unrecorded.

  scripts/mem/slope-legacy.py run [--rows N] [--only RE]   one SLOPE line a case: SLOPE name kind result PASS|FAIL
  scripts/mem/slope-legacy.py idle [--rows N] [--statements M] [--mode sift|off|plain] [--db NAME]   one backend runs the statements of test/mem/idle-series.tsv in turn M times in all (12000): the memory its contexts hold
                                                          grows by under IDLE_CTX_KB in the last 1000 (a pooled backend is steady)
  scripts/mem/slope-legacy.py selftest

Reads PGHOST, PGPORT, PGUSER, PGDATABASE like psql; needs Linux (/proc) and an installed pg_sift. Kind `cap` runs its statements in one backend with sift.backend_cache_kb at
the ceiling (kB) and asserts that the caches hold at most that; the same statements under a budget no case reaches must hold more, or the case measures nothing.
"""
import functools, os, re, subprocess, sys

CLEAN = 12                 # bytes a row: the noise of a 150,000-row difference is 1.8 MB
BOUNDED = "'sift cache unit buffers'"   # a fixed count of spare buffers (UNIT_KEEP of UNIT_KEEP_BYTES, col/f1/seg/seg.c): it grows to its 16 MB while repeats find larger units, and no further
DEFAULT_BUDGET_KB = 16 * 1024    # sift.backend_cache_kb at its default: what a normal workload holds is what a budget far above it holds
FREE_BUDGET_KB = 1024 * 1024     # a budget no case reaches
IDLE_CTX_KB = 1024        # kB its contexts may grow over the same statements
IDLE_CACHE_KB = 4096      # sift.backend_cache_kb of the idle series: at the default 256 MB the caches fill about 1 kB a statement for the whole series (+620 kB over its last 1000 statements on one host, +1052 on a hosted one), which a window of 1000 statements does not tell from a leak; at 4 MB they are full long before it
LEAK_KB = 512              # kB the contexts of a backend may hold more after 25 repeats than after 10
SETTINGS = f"set work_mem='1MB'; set maintenance_work_mem='{os.environ.get('MEM_SLOPE_MWM', '1MB')}'; set max_parallel_workers_per_gather=0; set max_parallel_maintenance_workers=0;\n"
TSV = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..", "test", "mem", "slope-legacy.tsv")
os.environ["LC_ALL"] = "C"


def psql():
    return subprocess.Popen(["psql", "-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=0"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True, bufsize=1)


def script(sql):
    p = psql()
    out, _ = p.communicate(sql)
    return out


def anon_kb(pid):
    try:
        for l in open(f"/proc/{pid}/status"):
            if l.startswith("RssAnon"):
                return int(l.split()[1])
    except FileNotFoundError:
        pass
    return 0


def build_tables(n):
    script(f"""
drop table if exists f{n}, d{n} cascade;
create table d{n} as select g as id, g % 7 as cls, 'dim' || g as label from generate_series(1, {n}) g;
alter table d{n} add primary key (id);
create index d{n}_col on d{n} using sift_col (id, cls);
vacuum (freeze, analyze) d{n};
create table f{n} as
select g as id, g as k_hi, g % 5000 as k_mid, g % 10 as k_lo, (array['DE','FR','US','BR','JP','AR','CL','PE'])[1 + g % 8] as cat,
       'name' || (g::bigint * 7919) % 1000000 as txt, ((g::bigint * 7919) % 29500)::numeric / 100 as amount, (g::bigint * 7919 % 29500)::float8 / 100 as fl,
       timestamp '2025-01-01' + (g::bigint * 311 % 31536000) * interval '1 second' as ts,
       (array['wireless','portable','compact','premium','rugged','slim','smart','classic'])[1 + g % 8] || ' ' ||
       (array['charger','speaker','headphones','keyboard','lamp','monitor','camera'])[1 + (g / 8) % 7] || ' w' || (g % 20000) as title
from generate_series(1, {n}) g;
alter table f{n} add primary key (id);
create index f{n}_col on f{n} using sift_col (k_hi, k_mid, k_lo, cat, txt, amount, fl, ts) with (connect = 'k_hi -> d{n}(id)');
create index f{n}_bm on f{n} using sift (title);
vacuum analyze f{n};
""")


def copy_table(n):
    script(f"""
set max_parallel_maintenance_workers = 0;
drop table if exists m{n}, s{n} cascade;
create table m{n} as select * from f{n};
alter table m{n} add primary key (id);
create index m{n}_col on m{n} using sift_col (k_hi, k_mid, k_lo, cat, txt, amount, fl, ts);
create index m{n}_bm on m{n} using sift (title);
vacuum analyze m{n};
""")


def read_cases(only):
    cases = []
    for l in open(TSV, encoding="utf-8").read().split("\n"):
        if not l.strip() or l.startswith("#"):
            continue
        p = l.split("\t")
        name, kind, ceiling, status, setup, op = p[0], p[1], int(p[2]), p[3], p[4].replace("\\n", "\n"), p[5].replace("\\n", "\n")
        if only is None or re.search(only, name):
            cases.append((name, kind, ceiling, status, setup, op))
    return cases


CTX_BY_PATH = """select m.name, p.name as parent, m.level, m.total_bytes from pg_backend_memory_contexts m
  left join pg_backend_memory_contexts p on p.path[cardinality(p.path)] = m.path[cardinality(m.path) - 1]"""
CTX_BY_PARENT = "select name, parent, level, total_bytes from pg_backend_memory_contexts"


@functools.cache
def contexts_sql():
    """the contexts with their parent's name: PostgreSQL 18 replaced the parent column of pg_backend_memory_contexts by path"""
    has_path = script("select count(*) from pg_attribute where attrelid = 'pg_backend_memory_contexts'::regclass and attname = 'path';").strip()
    return CTX_BY_PATH if has_path == "1" else CTX_BY_PARENT


def held_sql(roots, select):
    """kB held by the memory contexts named in roots and by everything under them"""
    names = ", ".join(f"'{r}'" for r in roots)
    return f"""with recursive ctx as ({contexts_sql()}),
keys(root, name, level) as (select name, name, level from ctx where name in ({names})
  union select k.root, c.name, c.level from ctx c join keys k on c.parent = k.name and c.level = k.level + 1)
{select};"""


CACHES = ("sift cache dictionaries", "sift cache dimensions", "sift cache segments",
          "sift cache f2 table part pins", "sift cache f2 stores", "sift cache plan snapshots", "sift cache value store view")
def cache_held_sql():
    return held_sql(CACHES, """select 'HELD', coalesce(sum(c.total_bytes), 0) / 1024 from ctx c
where c.name in (select root from keys) or exists (select 1 from keys k where c.parent = k.name and c.level = k.level + 1)""")


def cache_held_kb(n, op, budget_kb):
    fmt = dict(f=f"f{n}", d=f"d{n}", n=n)
    out = script(SETTINGS + f"set sift.backend_cache_kb = {budget_kb};\n" + op.format(**fmt) + "\n" + cache_held_sql())
    m = re.search(r"HELD\|(\d+)", out)
    if not m:
        raise RuntimeError("cap: " + out.strip()[-200:])
    return int(m.group(1))



def leakx_case(n, name, setup, op):
    """one statement a transaction of its own (VACUUM, a merge) repeated 25 times in a backend: the memory of its contexts after the 25th over the 10th"""
    copy_table(n)
    fmt = dict(f=f"f{n}", d=f"d{n}", m=f"m{n}", s=f"s{n}", n=n)
    probe = lambda i: f"insert into leakres select {i}, sum(total_bytes)/1024 from pg_backend_memory_contexts where name not in ({BOUNDED});\ninsert into leakctx select {i}, name, sum(total_bytes)/1024 from pg_backend_memory_contexts where name not in ({BOUNDED}) group by 2;\n"
    steps = "".join(op.format(**fmt) + "\n" + (probe(i) if i in (10, 25) else "") for i in range(1, 26))
    out = script(SETTINGS + "create temp table leakres(i int, kb bigint); create temp table leakctx(i int, name text, kb bigint);\n"
                 + setup.format(**fmt) + "\n" + steps + "select string_agg(i || ':' || kb, ' ' order by i) from leakres;\n"
                 + "select 'GROWER ' || a.name || ' ' || (b.kb - a.kb) from leakctx a join leakctx b using (name) where a.i = 10 and b.i = 25 and b.kb > a.kb order by b.kb - a.kb desc limit 3;")
    print("   ", " ".join(re.findall(r"GROWER .*", out)).replace("GROWER ", "| "), flush=True)
    m = re.search(r"10:(\d+) 25:(\d+)", out)
    if not m:
        raise RuntimeError("leakx: " + out.strip()[-200:])
    return int(m.group(2)) - int(m.group(1))


def held_by_sql():
    return held_sql(CACHES[:3], """select 'HELD ' || :'tag' || ' ' || coalesce(string_agg(n || '=' || kb, ' ' order by n), '') from (select r n,
  (select coalesce(sum(c.total_bytes), 0) / 1024 from ctx c where c.name = r or exists (select 1 from keys k where k.root = r and c.parent = k.name and c.level = k.level + 1)) kb
  from (select distinct root r from keys) x) y""")
EVICT_ROWS = "select d.label, count(distinct f.txt), sum(f.amount) from {f} f join {d} d on d.id = f.k_hi group by 1 order by 1 limit 20;"


def held_by(n, a, b, budget_kb):
    fmt = dict(f=f"f{n}", d=f"d{n}", n=n)
    out = script(SETTINGS + f"set sift.backend_cache_kb = {budget_kb};\n" + a.format(**fmt) + "\n\\set tag A\n" + held_by_sql() + "\n"
                 + b.format(**fmt) + "\n\\set tag B\n" + held_by_sql())
    got = {}
    for tag, rest in re.findall(r"HELD (\w) (.*)", out):
        got[tag] = {k.split()[-1]: int(v.split(".")[0]) for k, v in (kv.split("=") for kv in re.findall(r"sift cache \w+ ?\w*=\d+", rest))}
    if "A" not in got or "B" not in got:
        raise RuntimeError("evict: " + out.strip()[-200:])
    return got


def rows_at(n, budget_kb):
    fmt = dict(f=f"f{n}", d=f"d{n}", n=n)
    return script(SETTINGS + f"set sift.backend_cache_kb = {budget_kb};\n" + EVICT_ROWS.format(**fmt))


def evict_case(n, a, b):
    """statement a fills one cache, b another: under a budget no case reaches both stay; for some budget b makes a's cache give way to its own, and the rows a budget gives are those of none"""
    free = held_by(n, a, b, FREE_BUDGET_KB)
    kept = free["A"].get("dimensions", 0)
    if not (kept > 0 and free["B"].get("dimensions") == kept and free["B"].get("segments", 0) > 0):
        return False, f"a budget no case reaches did not keep both caches: {free}"
    for permille in range(1000, 1100, 4):
        budget = kept * permille // 1000
        got = held_by(n, a, b, budget)
        if got["A"].get("dimensions", 0) > 0 and got["B"].get("dimensions", 0) < got["A"]["dimensions"] and got["B"].get("segments", 0) > 0:
            same = rows_at(n, 1024) == rows_at(n, FREE_BUDGET_KB) == rows_at(n, budget)
            return same, f"budget {budget} kB: lookup {got['A']['dimensions']} -> {got['B']['dimensions']} kB for segments {got['B']['segments']} kB; rows {'equal' if same else 'DIFFER'}"
    return False, f"no budget made the segment cache take room from the lookup cache: {free}"


PIN_PRESSURE = ["select d.label, count(*) from {f} f join {d} d on d.id = f.k_hi group by 1 order by 2 desc, 1 limit 1;",
                "select count(distinct txt) from {f};", "select count(*) from {f} where title @@> 'portable speaker';"]


def pinned_case(n, budget_kb):
    """a cursor on a search holds the segment bytes it reads; with the budget far under what the caches would hold, statements that fill them do not take those bytes: the cursor returns all its rows"""
    fmt = dict(f=f"f{n}", d=f"d{n}")
    cur = "select id from {f} where title @@> 'wireless charger' order by id;".format(**fmt)
    count = script(SETTINGS + "select count(*) from {f} where title @@> 'wireless charger';".format(**fmt)).strip().splitlines()[-1]
    out = script(SETTINGS + f"set sift.backend_cache_kb = {budget_kb};\nbegin;\ndeclare c cursor for {cur[:-1]};\n\\echo FIRST\nfetch 10 from c;\n\\echo PRESSURE\n"
                 + "\n".join(q.format(**fmt) for q in PIN_PRESSURE) + "\n\\set tag P\n" + held_by_sql() + "\n\\echo REST\nfetch all from c;\n\\echo END\ncommit;\n")
    first, rest = out.split("FIRST\n", 1)[1].split("PRESSURE")[0], out.split("REST\n", 1)[1].split("END")[0]
    nrows = sum(1 for r in (first + rest).splitlines() if r.strip().isdigit())
    held = re.search(r"HELD P .*sift cache segments=(\d+)", out)
    return nrows if held and int(held.group(1)) > 0 else -1, int(count)


def run(rows, only):
    sizes = [rows, rows * 2, rows * 4]
    cases = read_cases(only)
    if not os.path.exists("/proc/self/status"):
        print("SKIP needs /proc")
        return 0
    for n in sizes:
        build_tables(n)
    bad = 0
    for name, kind, ceiling, status, setup, op in cases:
        try:
            if kind == "pinned":
                got, want = pinned_case(sizes[1], ceiling)
                ok = got == want > 0
                print(f"SLOPE {name} pinned a cursor kept its segments in the cache at a budget of {ceiling} kB while other statements filled it: {got} of {want} rows {'PASS' if ok else 'FAIL'}", flush=True)
            elif kind == "evict":
                ok, what = evict_case(sizes[1], setup, op)
                print(f"SLOPE {name} evict {what} {'PASS' if ok else 'FAIL'}", flush=True)
            elif kind == "cap":
                script(setup.format(f=f"f{sizes[1]}", d=f"d{sizes[1]}", n=sizes[1]))
                held, free, default = (cache_held_kb(sizes[1], op, b) for b in (ceiling, FREE_BUDGET_KB, DEFAULT_BUDGET_KB))
                ok = held <= ceiling < free and default <= DEFAULT_BUDGET_KB
                print(f"SLOPE {name} cap {held} kB held at a budget of {ceiling} kB, {free} kB with no budget reached and {default} kB at the default {'PASS' if ok else 'FAIL'}", flush=True)
            elif kind == "leakx":
                grown = leakx_case(sizes[0], name, setup, op)
                limit = ceiling if status == "open" else LEAK_KB
                ok = grown <= limit and (status != "open" or grown > limit * 0.4)
                print(f"SLOPE {name} leak {grown} kB over 15 repeats, at most {limit} kB [{status}] {'PASS' if ok else 'FAIL'}", flush=True)
        except RuntimeError as e:
            ok = False
            print(f"SLOPE {name} {kind} ERROR {e}", flush=True)
        bad += not ok
    return 1 if bad else 0


IDLE_TSV = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..", "test", "mem", "idle-series.tsv")
PTC = """drop table if exists ptc cascade; create table ptc (id int, k int, cat text, amount numeric) partition by range (id);
select format('create table ptc_%s partition of ptc for values from (%s) to (%s)', g, g*2, (g+1)*2) from generate_series(0, 999) g \\gexec
insert into ptc select g, g % 100, 'c' || g % 7, g % 1000 from generate_series(0, 1999) g;
create index ptc_col on ptc using sift_col (k, cat, amount); vacuum analyze ptc;"""


PLAIN_TABLES = """create table f{n} as select g as id, g as k_hi, g % 5000 as k_mid, g % 10 as k_lo, (array['DE','FR','US','BR','JP','AR','CL','PE'])[1 + g % 8] as cat,
 'name' || (g::bigint * 7919) % 1000000 as txt, ((g::bigint * 7919) % 29500)::numeric / 100 as amount, (g::bigint * 7919 % 29500)::float8 / 100 as fl,
 timestamp '2025-01-01' + (g * 311 % 31536000) * interval '1 second' as ts,
 (array['wireless','portable','compact','premium','rugged','slim','smart','classic'])[1 + g % 8] || ' ' ||
 (array['charger','speaker','headphones','keyboard','lamp','monitor','camera'])[1 + (g / 8) % 7] || ' w' || (g % 20000) as title from generate_series(1, {n}) g;
alter table f{n} add primary key (id); create index f{n}_k on f{n} (k_mid, k_lo); create index f{n}_t on f{n} using gin (to_tsvector('simple', title)); vacuum analyze f{n};
create table d{n} as select g as id, g % 7 as cls, 'dim' || g as label from generate_series(1, {n}) g; alter table d{n} add primary key (id); vacuum analyze d{n};
create table m{n} as select * from f{n}; alter table m{n} add primary key (id); vacuum analyze m{n};"""
PLAIN_PTC = PTC.replace(" using sift_col (k, cat, amount)", " (k, cat)")


def idle_series(rows, total, mode, db, cache_kb=IDLE_CACHE_KB):
    """one backend, the statements of test/mem/idle-series.tsv in turn (mode sift; off: the sift statements with sift.enable_scan and sift.enable_agg off, minus those that call sift functions; plain: in a database
    without the extension, the forms of the PLAIN column): its anonymous memory, the memory of its contexts and (with the extension) what malloc has given out, every 50 statements. With the extension the backend gets no transparent
    huge pages: under THP=always its memory grows by steps of 2 MB (AnonHugePages reached 94 MB of 115 MB in a run) when the kernel has huge pages to give, and a step is the whole band"""
    n = rows * 2
    os.environ["PGDATABASE"] = "postgres"
    script(f"drop database if exists {db}; create database {db};")
    os.environ["PGDATABASE"] = db
    if mode == "plain":
        script("set client_min_messages=warning;\n" + PLAIN_TABLES.format(n=n) + "\n" + PLAIN_PTC)
    else:
        script("create extension pg_sift; create extension pg_sift_test;")
        build_tables(n)
        copy_table(n)
        script("set client_min_messages=warning;\n" + PTC)
    fmt = dict(f=f"f{n}", d=f"d{n}", m=f"m{n}", p="ptc")
    lines = [(l.rstrip("\n").split("\t") + ["", ""])[:3] for l in open(IDLE_TSV, encoding="utf-8") if l.strip() and not l.startswith("#")]
    pick = lambda l: (l[2] or l[1]) if mode == "plain" else l[1]
    skip = lambda l: l[2] == "-" and mode != "sift"
    setup = [pick(l).format(**fmt) for l in lines if l[0] == "setup"]
    stmts = [pick(l).format(**fmt) for l in lines if l[0] != "setup" and not skip(l)]
    p = psql()
    errors = []

    def q(sql):
        p.stdin.write(sql.rstrip().rstrip(";") + ";\n\\echo DONE\n")
        out = []
        for l in iter(p.stdout.readline, ""):
            if "DONE" in l:
                break
            out.append(l)
        r = "".join(out)
        if "ERROR" in r:
            errors.append(sql[:60] + ": " + r.strip()[:100])
        return r

    pid = int(q("select pg_backend_pid()").strip().splitlines()[-1])
    q("set client_min_messages=warning; set max_parallel_workers_per_gather=0; set work_mem='4MB'")
    if mode != "plain":
        q("select sift._test_thp_disable()")
        q(f"set sift.backend_cache_kb = {cache_kb}")
    if mode == "off":
        q("set sift.enable_scan = off; set sift.enable_agg = off")
    for st in setup:
        q(st)
    series = {}
    for i in range(1, total + 1):
        q(stmts[(i - 1) % len(stmts)])
        if i % 50 == 0:
            ctx = int(float(q("select sum(total_bytes) / 1024 from pg_backend_memory_contexts").strip().splitlines()[-1]))
            held = int(re.search(r"inuse=(\d+)", q("select sift._test_malloc_stats()")).group(1)) // 1024 if mode != "plain" else 0
            series[i] = (anon_kb(pid), ctx, held)
            q(f"insert into idle_snap select {i}, name, sum(total_bytes) / 1024 from pg_backend_memory_contexts group by 2")
            print(f"SERIES {mode} {i} {series[i][0]} {series[i][1]} {series[i][2]}", flush=True)
    a, b = total - 1000, total
    grow = lambda lo, hi, k: q(f"select string_agg(n || ' ' || d, '; ') from (select coalesce(y.name, x.name) n, coalesce(y.kb, 0) - coalesce(x.kb, 0) d from (select * from idle_snap where i = {lo}) x "
                               f"full join (select * from idle_snap where i = {hi}) y on x.name = y.name where coalesce(y.kb, 0) <> coalesce(x.kb, 0) order by 2 desc limit {k}) z").strip()
    growers = grow(a, b, 5)
    print(f"GROWERS 1000 -> {total - 1000} statements: {grow(1000, total - 1000, 8)}", flush=True)
    p.stdin.write("\\q\n")
    p.wait()
    ctx = series[b][1] - series[a][1]
    ok = ctx < IDLE_CTX_KB and not errors
    print(f"SLOPE idle_series idle {mode} {total} statements of {len(stmts)} kinds: contexts {ctx:+d} kB over the last 1000 (under {IDLE_CTX_KB}); growers {growers}; "
          f"{len(errors)} errors {errors[:2]} {'PASS' if ok else 'FAIL'}", flush=True)
    return 0 if ok else 1


def selftest():
    assert os.path.exists(IDLE_TSV)
    for c in read_cases(None):
        assert c[1] in ("leakx", "cap", "evict", "pinned") and c[3] in ("clean", "open"), c[0]
        assert c[1] in ("cap", "evict", "pinned") or (c[3] == "clean") == (c[2] <= CLEAN), c[0]
    print("mem-slope selftest: ok")
    return 0


if __name__ == "__main__":
    if sys.argv[1:2] == ["selftest"]:
        sys.exit(selftest())
    rows = int(sys.argv[sys.argv.index("--rows") + 1]) if "--rows" in sys.argv else 50000
    only = sys.argv[sys.argv.index("--only") + 1] if "--only" in sys.argv else None
    if sys.argv[1:2] == ["idle"]:
        arg = lambda name, dflt: sys.argv[sys.argv.index(name) + 1] if name in sys.argv else dflt
        sys.exit(idle_series(rows, int(arg("--statements", 12000)), arg("--mode", "sift"), arg("--db", "idle_" + arg("--mode", "sift")), int(arg("--cache-kb", IDLE_CACHE_KB))))
    sys.exit(run(rows, only))
