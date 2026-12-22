#!/usr/bin/env bash
# Format 2.4 Lane F24-A: SEC_PREAGG_CELL_COUNTS (capability bit 52, SIFT_F24_PREAGG_CELL_COUNTS).
# Verifies:
#   1. Ceiling 2.3 suppresses bit 52 and SEC_PREAGG_CELL_COUNTS; existing 2.4 index stays readable
#      and continues DML + derived refresh under ceiling 2.3 without stamping bit 52.
#   2. Raising ceiling to 2.4 stamps bit 52 on subsequent writes/rewrites with mixed old/new parts
#      reading/writing cleanly and passing sift.check().
#   3. Cold I/O reduction via pg_buffercache: rejected summaries inspect only ledger + part header
#      (0 Zstd data pages) while covered queries stay 100% stored.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 10
n=f24cc

node_init "$n" 0 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start "$n" || bail "start failed"

set_ceiling() {
	local val=$1
	sql "$n" "ALTER SYSTEM SET sift.format_write_ceiling = '$val'" "SELECT pg_reload_conf()" >/dev/null || bail "set ceiling $val"
	wait_for "[[ \$(sql $n \"SHOW sift.format_write_ceiling\") == $val ]]" 10
}

sql "$n" <<'SQL' >/dev/null || bail "setup"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_buffercache;

CREATE FUNCTION public.meta_caps(regclass, OUT major int, OUT minor int, OUT compat int8, OUT ro_compat int8)
RETURNS record AS '$libdir/pg_sift', 'sift_test_f2_meta_caps' LANGUAGE C STRICT;

CREATE FUNCTION public.clear_meta_flags(regclass, int8, int8) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_clear_meta_flags' LANGUAGE C STRICT;

CREATE TABLE waves(seq int PRIMARY KEY, port int, bank int, lane int, pin int, signal jsonb);
INSERT INTO waves
SELECT i, i / 4, i % 8, i % 29, i % 31, jsonb_build_object('a', i % 23, 'b', i % 17, 'c', i % 13)
FROM generate_series(0, 16383) i;

CREATE TABLE pins(port int PRIMARY KEY, lid int);
INSERT INTO pins SELECT i, i % 5 FROM generate_series(0, 4095, 24) i;
VACUUM (FREEZE, ANALYZE) waves, pins;
SQL

# 1. Under ceiling 2.3: bit 52 stays unset on new sift_preagg
set_ceiling 2.3
sql "$n" <<'SQL' >/dev/null || bail "build 2.3"
CREATE INDEX waves_col_23 ON waves USING sift_col(seq, port, bank, lane, pin, signal)
WITH (key_order='port', paths='signal.* float8', preagg='off');
CREATE INDEX pa_23 ON waves USING sift_preagg(port, bank)
WITH (base='waves_col_23', unnest='signal.*',
      measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule', refresh='manual');
SQL

out=$(sql "$n" "SELECT (compat & (1::int8 << 52)) = 0, minor <= 3, (SELECT count(*) FROM sift.check('pa_23', true)) = 0 FROM public.meta_caps('pa_23')")
check "ceiling 2.3 keeps bit 52 unset and passes sift.check" test "$out" = "t|t|t"

# 2. Under ceiling 2.4: new sift_preagg stamps bit 52 and passes sift.check
set_ceiling 2.4
sql "$n" <<'SQL' >/dev/null || bail "build 2.4"
CREATE INDEX waves_col_24 ON waves USING sift_col(seq, port, bank, lane, pin, signal)
WITH (key_order='port', paths='signal.* float8', preagg='off');
CREATE INDEX pa_one ON waves USING sift_preagg(port, bank)
WITH (base='waves_col_24', unnest='signal.*',
      measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule', refresh='manual');
CREATE INDEX pa_two ON waves USING sift_preagg(port, lane)
WITH (base='waves_col_24', unnest='signal.*',
      measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule', refresh='manual');
CREATE INDEX pa_three ON waves USING sift_preagg(port, bank, lane, pin)
WITH (base='waves_col_24', unnest='signal.*',
      measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule', refresh='manual');
CREATE INDEX pa_four ON waves USING sift_preagg(port, pin)
WITH (base='waves_col_24', unnest='signal.*',
      measures='avg(value), count(distinct seq), count(distinct port), per_fact',
      granularity='granule', refresh='manual');
SQL

out=$(sql "$n" "SELECT (compat & (1::int8 << 52)) <> 0, minor = 4, (SELECT count(*) FROM sift.check('pa_one', true)) = 0 FROM public.meta_caps('pa_one')")
check "ceiling 2.4 stamps bit 52 atomically and passes sift.check" test "$out" = "t|t|t"

# 3. Cold I/O check via pg_buffercache: rejected summaries read only ledger + part header (<= 6 extra pages across 4 indexes)
sql "$n" "DROP INDEX pa_23, waves_col_23" "CHECKPOINT" >/dev/null || bail "prep cold"
cold=$(sql "$n" <<'SQL'
SET jit = off;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (FORMAT JSON)
SELECT lid, k, avg(v::float8), count(DISTINCT seq), count(DISTINCT port)
FROM waves JOIN pins USING (port) CROSS JOIN LATERAL jsonb_each(signal) t(k, v)
GROUP BY 1, 2;
SELECT pg_buffercache_evict_relation(r)
FROM unnest(ARRAY['waves_col_24','pa_one','pa_two','pa_three','pa_four']::regclass[]) r;
EXPLAIN (FORMAT JSON)
SELECT lid, k, avg(v::float8), count(DISTINCT seq), count(DISTINCT port)
FROM waves JOIN pins USING (port) CROSS JOIN LATERAL jsonb_each(signal) t(k, v)
GROUP BY 1, 2;
CREATE TEMP TABLE t_plan AS
SELECT count(*) AS plan_pages FROM pg_buffercache b JOIN pg_class c ON b.relfilenode = c.relfilenode
WHERE b.reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
  AND b.relforknumber = 0 AND c.relname IN ('pa_one','pa_two','pa_three','pa_four');
EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON)
SELECT lid, k, avg(v::float8), count(DISTINCT seq), count(DISTINCT port)
FROM waves JOIN pins USING (port) CROSS JOIN LATERAL jsonb_each(signal) t(k, v)
GROUP BY 1, 2;
SELECT p.plan_pages,
       (SELECT count(*) FROM pg_buffercache b JOIN pg_class c ON b.relfilenode = c.relfilenode
        WHERE b.reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
          AND b.relforknumber = 0 AND c.relname IN ('pa_one','pa_two','pa_three','pa_four')) - p.plan_pages AS extra_pages
FROM t_plan p;
SQL
)
cold_row=$(echo "$cold" | tail -n 1)
plan_p=${cold_row%%|*}
extra_p=${cold_row##*|}
check "cold 4-index rejected summary reads <= 4 plan and <= 6 extra pages (got $plan_p/$extra_p)" test "$plan_p" -le 4 -a "$extra_p" -le 6

# 4. A covered query is answered 100% from stored aggregates when forced. Unforced, every full granule's summary holds
#    about one cell per raw element, so the cube costs more than the raw read and those granules are scanned
cov=$(sql "$n" "
SET jit = off;
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION pg_temp.sift_plan(force boolean) RETURNS jsonb LANGUAGE plpgsql AS \$\$
DECLARE j jsonb;
BEGIN
  PERFORM set_config('sift.agg_force', force::text, true);
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) SELECT k, avg(v::float8), count(DISTINCT seq), count(DISTINCT port) FROM waves CROSS JOIN LATERAL jsonb_each(signal) t(k, v) GROUP BY 1' INTO j;
  RETURN j#>'{0,Plan,Sift}';
END \$\$;
SELECT coalesce((f#>>'{Granules,Scanned}')::int, 0) = 0 AND (f#>>'{Granules,Answered From Stored Aggregates}')::int > 0,
       (c#>>'{Granules,Scanned}')::int > 0 AND c#>>'{Derived Coverage,Fallback Reason}' = 'cube_cost_exceeds_raw'
FROM pg_temp.sift_plan(true) f, pg_temp.sift_plan(false) c;")
check "covered query is 100% stored when forced and scans dense granules otherwise (got $(echo "$cov" | tail -n 1))" \
  test "$(echo "$cov" | tail -n 1)" = "t|t"

# 5. Rolling-upgrade test: existing 2.4 index with format_write_ceiling = '2.3' pinned
sql "$n" "DROP INDEX pa_two, pa_three, pa_four" >/dev/null || bail "drop extras"
sql "$n" "CREATE TABLE roll_f(seq int PRIMARY KEY, port int, bank int, signal jsonb)" \
	"INSERT INTO roll_f SELECT i, i / 4, i % 8, jsonb_build_object('a', i % 23, 'b', i % 17) FROM generate_series(0, 4095) i" \
	"VACUUM (FREEZE, ANALYZE) roll_f" \
	"CREATE INDEX roll_col ON roll_f USING sift_col(seq, port, bank, signal) WITH (key_order='port', paths='signal.* float8', preagg='off', track_changes='seq')" \
	"CREATE INDEX roll_pa ON roll_f USING sift_preagg(port, bank) WITH (base='roll_col', unnest='signal.*', measures='avg(value), count(distinct seq), per_fact', granularity='granule', refresh='manual')" \
	"SELECT public.clear_meta_flags('roll_pa', (1::int8 << 52), 0)" >/dev/null || bail "roll setup"

set_ceiling 2.3
sql "$n" "INSERT INTO roll_f SELECT i, i / 4, i % 8, jsonb_build_object('a', i % 19, 'b', i % 13) FROM generate_series(4096, 6143) i" \
	"VACUUM roll_f" \
	"SELECT sift.merge('roll_col', true)" \
	"SELECT * FROM sift.maintain('roll_pa')" >/dev/null || bail "roll dml under 2.3"

out=$(sql "$n" "SELECT (compat & (1::int8 << 52)) = 0, minor = 4, (SELECT count(*) FROM sift.check('roll_pa', true)) = 0 FROM public.meta_caps('roll_pa')")
check "existing 2.4 index under ceiling 2.3 performs DML + refresh without stamping bit 52" test "$out" = "t|t|t"

want_23=$(sql "$n" "SET sift.enable_agg = off; SET sift.enable_col_scan = off; SET sift.enable_scan = off; SELECT k, count(DISTINCT seq) FROM roll_f CROSS JOIN LATERAL jsonb_each(signal) t(k, v) GROUP BY 1 ORDER BY 1")
got_23=$(sql "$n" "SELECT k, count(DISTINCT seq) FROM roll_f CROSS JOIN LATERAL jsonb_each(signal) t(k, v) GROUP BY 1 ORDER BY 1")
check "existing 2.4 index under ceiling 2.3 preserves exact query parity" test "$got_23" = "$want_23"

# 6. Raise ceiling back to 2.4 -> subsequent DML + refresh stamps bit 52 with mixed old/new parts
set_ceiling 2.4
sql "$n" "INSERT INTO roll_f SELECT i, i / 4, i % 8, jsonb_build_object('a', i % 11, 'b', i % 7) FROM generate_series(6144, 10239) i" \
	"VACUUM roll_f" \
	"SELECT sift.merge('roll_col', true)" \
	"SELECT * FROM sift.maintain('roll_pa')" >/dev/null || bail "roll dml under 2.4"

out=$(sql "$n" "SELECT (compat & (1::int8 << 52)) <> 0, minor = 4, (SELECT count(*) FROM sift.check('roll_pa', true)) = 0 FROM public.meta_caps('roll_pa')")
check "raising ceiling to 2.4 stamps bit 52 with mixed old/new parts passing sift.check" test "$out" = "t|t|t"

want_24=$(sql "$n" "SET sift.enable_agg = off; SET sift.enable_col_scan = off; SET sift.enable_scan = off; SELECT k, count(DISTINCT seq) FROM roll_f CROSS JOIN LATERAL jsonb_each(signal) t(k, v) GROUP BY 1 ORDER BY 1")
got_24=$(sql "$n" "SELECT k, count(DISTINCT seq) FROM roll_f CROSS JOIN LATERAL jsonb_each(signal) t(k, v) GROUP BY 1 ORDER BY 1")
check "mixed old/new parts preserve exact query parity" test "$got_24" = "$want_24"

# 7. Capability upgrade accepts bit 52 explicitly
check "sift._test_f2_upgrade_format accepts bit 52" test "$(sql "$n" "SELECT sift._test_f2_upgrade_format('pa_one', 4, (1::int8 << 52))")" = "2.4"

# 8. Zero quarantine rows throughout
check "zero quarantine rows" test "$(sql "$n" "SELECT count(*) FROM sift.quarantine")" = "0"

finish
