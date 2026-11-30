#!/usr/bin/env bash
# A pooled backend is steady (scripts/mem/slope-legacy.py idle, test/mem/idle-series.tsv): one backend runs 25 kinds of statements (aggregates, lookup joins, count distinct, search, partitions,
# writes, VACUUM, merges, verify, index builds) in turn, and measures the exact bytes of its memory contexts after warm-up.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}

[[ -r /proc/self/status ]] || { echo '1..0 # SKIP needs /proc'; exit 0; }
node_init is 34 "autovacuum = off
max_parallel_workers_per_gather = 0
shared_buffers = 64MB
max_wal_size = 1GB
sift.async_maintenance = off"
node_start is || bail "start failed"
sql is "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"

STATEMENTS=$(knob SIFT_IDLE_STATEMENTS 12000 250)
ROWS=$(knob SIFT_IDLE_ROWS 50000 10000)
CACHE_KB=$(knob SIFT_IDLE_CACHE_KB 4096 1024)
export PGHOST=$(node_sock is) PGPORT=$(port is) PGUSER=postgres PGDATABASE=$(node_db is)

if ((STATEMENTS < 1050)); then
	out=$(python3 -I - "$REPO" "$ROWS" "$CACHE_KB" "$STATEMENTS" <<'PYTHON'
import pathlib
import runpy
import subprocess
import sys

repo, rows, cache_kb, total = sys.argv[1:]
repo = pathlib.Path(repo)
fixture = runpy.run_path(str(repo / "scripts/mem/slope-legacy.py"))
n = int(rows) * 2
session = ["psql", "-XAtq", "-v", "ON_ERROR_STOP=1"]
subprocess.run(session + ["-c", "CREATE EXTENSION pg_sift_test"], check=True)
fixture["build_tables"](n)
fixture["copy_table"](n)

fmt = dict(f=f"f{n}", d=f"d{n}", m=f"m{n}", p="ptc")
setup, operations = [], []
for line in (repo / "test/mem/idle-series.tsv").read_text().splitlines():
    if line and not line.startswith("#"):
        kind, sql, *_ = line.split("\t")
        (setup if kind == "setup" else operations).append(sql.format(**fmt))

statements = [fixture["PTC"], "SET client_min_messages = warning; SET work_mem = '4MB'",
              "SET max_parallel_workers_per_gather = 0", f"SET sift.backend_cache_kb = {int(cache_kb)}",
              "SELECT sift._test_thp_disable()", *setup]
sample = "SELECT sum(total_bytes) AS {name} FROM pg_backend_memory_contexts"
warmup, total = 50, int(total)
for i in range(total):
    if i == warmup:
        statements.append(sample.format(name="baseline") + " \\gset")
    statements.append(operations[i % len(operations)])
sql = "\n".join(statement.rstrip().rstrip(";") + (";" if not statement.endswith("\\gset") else "")
                for statement in statements)
sql += "\n\\o\n" + sample.format(name="final") + " \\gset\nSELECT :final - :baseline;\n"
out = subprocess.run(session, input="\\o /dev/null\n" + sql, check=True, text=True, stdout=subprocess.PIPE)
growth = int(out.stdout.strip())
budget = fixture["IDLE_CTX_KB"] * 1024 * (total - warmup) // 1000
verdict = "PASS" if growth < budget else "FAIL"
print(f"SLOPE idle_series idle sift {total} statements of {len(operations)} kinds: "
      f"contexts {growth:+d} bytes over the last {total - warmup} (under {budget}); {verdict}")
PYTHON
	)
else
	out=$(python3 -I "$REPO/scripts/mem/slope-legacy.py" idle --rows "$ROWS" --statements "$STATEMENTS" --cache-kb "$CACHE_KB" 2>"$(dir is)/idle.err")
fi
plan 2
check "the series ran" grep -q '^SLOPE idle_series ' <<<"$out"
line=$(grep '^SLOPE idle_series ' <<<"$out")
if [[ $line == *" PASS" ]]; then ok "${line#SLOPE }"; else not_ok "${line#SLOPE }"; fi
finish
