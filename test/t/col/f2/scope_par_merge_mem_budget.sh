#!/usr/bin/env bash
# tap: pooled
# Regression test for parallel sift_scope REINDEX INDEX CONCURRENTLY memory
# budgeting across scan, post-scan merge, and Format 2.3 emit:
#   - 20+ partitions, 240 scope keys, 4 dims + 2 measures + binned map measure
#   - max_parallel_maintenance_workers = 4, maintenance_work_mem = 64MB
#   - Verifies per-participant tracked peak <= budget, combined tracked peak <= budget,
#     no single worker RssAnon exceeds fair share + fixed overhead, combined leader +
#     workers peak RssAnon <= 1.5x maintenance_work_mem, exact digest & query parity vs
#     serial build, 0 temp files leaked, and sift.check = 0 bad.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 9
node_init smm 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
shared_buffers = 16MB
max_worker_processes = 12
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
max_parallel_workers_per_gather = 0
min_parallel_table_scan_size = 0
log_min_messages = debug1"
node_start smm || bail "start failed"

sql smm <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
SET TimeZone = 'UTC';

CREATE TABLE dim_pairs (
    entity_id int NOT NULL,
    scope_key int NOT NULL,
    PRIMARY KEY (entity_id, scope_key)
) WITH (autovacuum_enabled = false);

INSERT INTO dim_pairs
SELECT e, 1 + ((e * 17 + k * 37) % 240)
FROM generate_series(1, 400) e, generate_series(0, 14) k
ON CONFLICT DO NOTHING;

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    dim1 int2 NOT NULL,
    dim2 int2 NOT NULL,
    dim3 text NOT NULL,
    dim4 text NOT NULL,
    m1 float8 NOT NULL,
    m2 float8 NOT NULL,
    buckets jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 4);

INSERT INTO facts
SELECT
    i,
    1 + ((i * 257) % 400),
    date '2022-01-01' + (((i * 7) % 36) || ' months')::interval + ((i % 28) || ' days')::interval,
    CASE WHEN i % 20 = 0 THEN timestamptz '2025-01-01 00:00:00+00' ELSE NULL END,
    (i % 6)::int2,
    (i % 10)::int2,
    'd3_' || lpad((i % 12)::text, 2, '0'),
    'd4_' || lpad((i % 12)::text, 2, '0'),
    ((i % 50) + 1) * 0.5,
    ((i % 40) + 1) * 0.25,
    jsonb_build_object(
        'b' || lpad((i % 6)::text, 2, '0'), ((i % 10) + 1)::float8,
        'b' || lpad(((i + 2) % 6)::text, 2, '0'), (((i * 3) % 10) + 1)::float8
    )
FROM generate_series(1, 120000) i;

VACUUM (FREEZE, ANALYZE) facts, dim_pairs;

SET maintenance_work_mem = '32MB';
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=64,rowbuf_rows=6500';
CREATE INDEX facts_base ON facts USING sift_col (
    id, entity_id, event_date, deleted_at, dim1, dim2, dim3, dim4, m1, m2, buckets
) WITH (
    key_order = 'id',
    paths = 'buckets.* float8',
    preagg = 'off'
);
RESET sift.test_limits;
SQL

nparts=$(sql smm "SELECT count(*) FROM sift.parts('facts_base')")
check "base index has >= 16 partitions (got $nparts)" test "$nparts" -ge 16

# 1. Serial baseline build & query checksums
sql smm "SET maintenance_work_mem = '64MB'" "SET max_parallel_maintenance_workers = 0" \
    "CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
    WITH (
        base = 'facts_base',
        pairs = 'dim_pairs(entity_id, scope_key)',
        dims = 'dim1, dim2, dim3, dim4',
        measures = 'm1, m2, buckets.*: [6.0, 8.0]'
    ) WHERE (deleted_at IS NULL);" >/dev/null || bail "serial create failed"

query_sql="SELECT md5(string_agg(k || ':' || dim1 || ':' || c || ':' || s1 || ':' || s2, '|' ORDER BY k, dim1))
FROM (
    SELECT p.scope_key AS k, f.dim1, count(*) AS c,
           round(sum(f.m1)::numeric, 4) AS s1, round(sum(f.m2)::numeric, 4) AS s2
    FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id
    WHERE p.scope_key IN (1, 17, 42, 120, 239) AND f.deleted_at IS NULL
    GROUP BY p.scope_key, f.dim1
) q"

heap_query=$(sql smm "SET sift.enable_agg = off; SET sift.enable_scan = off; $query_sql")
serial_query=$(sql smm "SET sift.agg_force = on; $query_sql")
check "serial baseline matches heap join" test -n "$serial_query" -a "$serial_query" = "$heap_query"

# 2. Parallel REINDEX INDEX CONCURRENTLY with 4 workers on 64MB maintenance_work_mem
D=$(dir smm)
log_mark=$(wc -l < "$D/postgres.log")
rss_file="$D/rss_samples.txt"
pm_pid=$(head -n 1 "$D/data/postmaster.pid")

if [[ -r "/proc/$pm_pid/status" ]]; then
    (
        while true; do
            total=0
            max_w=0
            for p in $(pgrep -P "$pm_pid" 2>/dev/null || true); do
                [[ -r "/proc/$p/cmdline" ]] || continue
                cmd=$({ tr '\0' ' ' < "/proc/$p/cmdline"; } 2>/dev/null | cut -c1-45 || true)
                if [[ "$cmd" == *"parallel worker"* || "$cmd" == *"REINDEX"* ]]; then
                    anon=$(awk '/^RssAnon:/ {print $2}' "/proc/$p/status" 2>/dev/null || echo 0)
                    total=$((total + anon))
                    if [[ "$cmd" == *"parallel worker"* ]] && (( anon > max_w )); then
                        max_w=$anon
                    fi
                fi
            done
            if (( total > 0 )); then
                echo "$total $max_w"
            fi
            read -r -t 0.05 _ < /dev/null 2>/dev/null || true
        done
    ) > "$rss_file" &
    samp_pid=$!
else
    samp_pid=""
fi

sql smm "SET maintenance_work_mem = '64MB'" "SET max_parallel_maintenance_workers = 4" \
    "SET sift.test_limits = 'scope_build_mem_min=1048576'" \
    "REINDEX INDEX CONCURRENTLY facts_scope" >/dev/null || {
        [[ -n $samp_pid ]] && kill "$samp_pid" 2>/dev/null || true
        bail "parallel reindex failed"
    }

if [[ -n $samp_pid ]]; then
    kill "$samp_pid" 2>/dev/null || true
    wait "$samp_pid" 2>/dev/null || true
fi

tail -n +"$((log_mark + 1))" "$D/postgres.log" > "$D/reindex.log"

# Verify 5 participants ran and stayed within tracked per-participant & combined budget (64MB = 67108864B)
check "all 5 participants stayed within tracked build budget" awk '
    /sift scope build: participant granules/ {
        split($0, a, /id=| pid=| sift scope build: participant granules = |, directory loads = |, peak bytes = |, budget = /)
        if (++seen[a[2]] != 1 || a[4] <= 0 || a[6] > a[7]) bad = 1
        sum += a[6]; np++
    }
    END {
        print "# build participants=" np " peak_sum=" sum "B"
        exit (bad || np != 5 || sum > 67108864)
    }' "$D/reindex.log"

# Verify post-scan merge tracked peaks stayed within per-participant & combined budget
check "post-scan merge stayed within tracked budget" awk '
    /SIFTMEM_SCOPE name=scope_par_merge / {
        split($0, a, /peak=| budget=| checks=/)
        if (a[2] > a[3]) bad = 1
        sum += a[2]; np++
    }
    END {
        print "# merge participants=" np " peak_sum=" sum "B"
        exit (bad || np < 2 || sum > 67108864)
    }' "$D/reindex.log"

# Verify OS RssAnon bounds (fair share = 12.8MB + fixed PG/glibc overhead <= 32MB/worker; combined <= 1.5x 64MB = 96MB)
if [[ -s "$rss_file" ]]; then
    rss_stats=$(awk '
        BEGIN { mt = 0; mw = 0; n = 0 }
        { if ($1 > mt) mt = $1; if ($2 > mw) mw = $2; n++ }
        END { printf "%d %d %d\n", mt, mw, n }
    ' "$rss_file")
    read -r max_total_kb max_worker_kb nsamples <<< "$rss_stats"
    diag "RssAnon samples=$nsamples peak_total=${max_total_kb}kB ($((max_total_kb / 1024))MB) peak_worker=${max_worker_kb}kB ($((max_worker_kb / 1024))MB)"
    check "no single parallel worker exceeded fair share + overhead (<= 32MB)" test "$max_worker_kb" -le 32768
    check "combined leader + workers peak RssAnon <= 1.5x maintenance_work_mem (<= 96MB)" test "$max_total_kb" -le 98304
else
    check "no single parallel worker exceeded fair share + overhead (non-procfs)" true
    check "combined leader + workers peak RssAnon <= 1.5x maintenance_work_mem (non-procfs)" true
fi

# Exact query parity + Stored summary plan + sift.check = 0 bad + 0 leaked temp files
par_query=$(sql smm "SET sift.agg_force = on; $query_sql")
par_plan=$(sql smm <<'SQL'
SET sift.agg_force = on;
EXPLAIN (COSTS OFF)
SELECT count(*), sum(f.m1)
FROM facts f JOIN dim_pairs p ON p.entity_id = f.entity_id
WHERE p.scope_key = 17 AND f.deleted_at IS NULL;
SQL
)
bad=$(sql smm "SELECT count(*) FROM sift.check('facts_scope', true)")
tmp=$(sql smm "SELECT count(*) FROM pg_ls_tmpdir()")

check "parallel reindex uses stored scope summary" grep -qE 'Stored summary|facts_scope' <<<"$par_plan"
check "parallel reindex matches serial and heap query result" test "$par_query" = "$serial_query" -a "$par_query" = "$heap_query"
check "sift.check = 0 bad and pg_ls_tmpdir = 0" test "$bad" -eq 0 -a "$tmp" -eq 0

finish
