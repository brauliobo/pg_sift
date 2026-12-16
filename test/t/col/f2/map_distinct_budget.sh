#!/usr/bin/env bash
# tap: pooled
# Regression: unified work_mem execution budget & incremental fused DISTINCT spill
# over 32,768 facts x 8 map entries with 5 filtered/unfiltered ID counts + entity DISTINCT.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

plan 22
node_init mdb 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.format_version = '2.1'
max_parallel_workers_per_gather = 0"
node_start mdb || bail "start server"

sql mdb <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE TABLE facts (
	id int4 NOT NULL,
	entity_id int4 NOT NULL,
	bucket int4 NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	i,
	1 + ((i * 7) % 4096),
	i % 4,
	jsonb_build_object(
		'k0', ((i * 3) % 100) - 30,
		'k1', ((i * 5) % 100) - 25,
		'k2', ((i * 7) % 100) - 20,
		'k3', ((i * 11) % 100) - 15,
		'k4', ((i * 13) % 100) - 10,
		'k5', ((i * 17) % 100) - 40,
		'k6', ((i * 19) % 100) - 35,
		'k7', ((i * 23) % 100) - 5
	)
FROM generate_series(1, 32768) i;

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, bucket, metrics)
	WITH (paths = 'metrics.* float8', preagg = 'off');
SQL

Q="SELECT
	e.key,
	count(DISTINCT f.id) AS d_all,
	count(DISTINCT f.id) FILTER (WHERE e.value::float8 > 0) AS d_pos,
	count(DISTINCT f.id) FILTER (WHERE e.value::float8 > 25) AS d_hi,
	count(DISTINCT f.id) FILTER (WHERE e.value::float8 < 0) AS d_neg,
	count(DISTINCT f.id) FILTER (WHERE f.bucket = 1) AS d_b1,
	count(DISTINCT f.entity_id) AS d_ent
FROM facts f, LATERAL jsonb_each_text(f.metrics) AS e(key, value)
GROUP BY e.key"

# Build heap reference once (exact PostgreSQL execution with sift agg disabled).
sql mdb <<SQL >/dev/null || bail "heap reference failed"
SET jit = off;
SET sift.gpu = off;
SET sift.enable_agg = off;
CREATE TABLE heap_ref AS $Q;
SQL

run_case() {
	local wm=$1
	local mult=$2
	local expect_spill=$3
	local label="wm=${wm}, mult=${mult}"
	local out peak budget spills sbytes comp_ok diff

	out=$(sql mdb <<SQL
SET jit = off;
SET sift.gpu = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET work_mem = '${wm}';
SET hash_mem_multiplier = ${mult};
CREATE TEMP TABLE _s(v text);
DO \$\$
DECLARE
	j jsonb;
	n jsonb;
	peak_b bigint;
	budget_b bigint;
	spills_n bigint;
	spill_b bigint;
	has_comp boolean;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ${Q}' INTO j;
	n := jsonb_path_query_first(j, 'lax \$.** ? (@."Custom Plan Provider" like_regex "^Sift")');
	IF n IS NULL THEN
		RAISE EXCEPTION 'expected Sift custom scan plan';
	END IF;
	peak_b := COALESCE((n->'Sift'->'I/O and Memory'->>'Peak Memory')::bigint, 0);
	budget_b := COALESCE((n->'Sift'->'I/O and Memory'->>'Memory Budget')::bigint, 0);
	spills_n := COALESCE((n->'Sift'->'I/O and Memory'->>'Spill Count')::bigint, 0);
	spill_b := COALESCE((n->'Sift'->'I/O and Memory'->>'Spill Bytes')::bigint, 0);
	has_comp := (n->'Sift'->'Memory Components') IS NOT NULL;
	INSERT INTO _s VALUES (format('STATS|%s|%s|%s|%s|%s|%s', peak_b, budget_b, spills_n, spill_b, has_comp, COALESCE(n->'Sift'->'Memory Components', '{}'::jsonb)));
END
\$\$;
SELECT v FROM _s;
CREATE TEMP TABLE sift_out AS ${Q};
SELECT 'DIFF|' || count(*) FROM (
	(TABLE sift_out EXCEPT ALL TABLE heap_ref)
	UNION ALL
	(TABLE heap_ref EXCEPT ALL TABLE sift_out)
) d;
SQL
	) || bail "$label failed: $out"

	IFS='|' read -r _ peak budget spills sbytes comp_ok comps <<< "$(grep -m1 '^STATS|' <<< "$out")"
	diff=$(awk -F'|' '$1 == "DIFF" {print $2; exit}' <<< "$out")
	diag "$label: peak=${peak}B budget=${budget}B spills=${spills} spill_bytes=${sbytes}B comp=${comp_ok} comps=${comps} diff=${diff}"

	check "$label: budget > 0 and peak bounded within budget (peak=$peak budget=$budget)" \
		test "$budget" -gt 0 -a "$peak" -gt 0 -a "$peak" -le "$budget"
	if [[ $expect_spill == 1 ]]; then
		check "$label: positive spill under memory pressure (spills=$spills bytes=$sbytes)" \
			test "$spills" -gt 0 -a "$sbytes" -gt 0
	else
		check "$label: memory components reported in EXPLAIN JSON" test "$comp_ok" = "t"
	fi
	check "$label: exact bidirectional EXCEPT ALL heap parity (diff=$diff)" test "$diff" = "0"
	check "$label: 0 leftover temp files" test "$(sql mdb "SELECT count(*) FROM pg_ls_tmpdir()")" = "0"
}

run_case 256kB 1 1
run_case 256kB 2 1
run_case 1MB 1 0
run_case 1MB 2 0

# Statement timeout cancel hygiene under tight work_mem spill
to_rc=0
sql mdb >/dev/null 2>&1 <<SQL || to_rc=$?
SET jit = off;
SET sift.gpu = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET work_mem = '256kB';
SET hash_mem_multiplier = 1;
SET statement_timeout = '5ms'; -- # timeout-ok: intentional short statement_timeout to trigger mid-spill cancel
SELECT count(*) FROM ($Q) q1 CROSS JOIN generate_series(1, 20) g;
SQL
check "statement_timeout cancel leaves 0 temp files (rc=$to_rc)" \
	test "$(sql mdb "SELECT count(*) FROM pg_ls_tmpdir()")" = "0"

# Async pg_cancel_backend mid-spill hygiene
D=$(dir mdb)
psql -X -qAt -U postgres -h "$(node_sock mdb)" -p "$(port mdb)" -d "$(node_db mdb)" >"$D/cancel.out" 2>"$D/cancel.err" <<SQL &
SET jit = off;
SET sift.gpu = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET work_mem = '256kB';
SET hash_mem_multiplier = 1;
SELECT pg_backend_pid();
SELECT count(*) FROM (
	SELECT
		e.key,
		f.entity_id % 16 AS grp,
		count(DISTINCT f.id) AS d_all,
		count(DISTINCT f.id) FILTER (WHERE e.value::float8 > 0) AS d_pos,
		count(DISTINCT f.id) FILTER (WHERE e.value::float8 > 25) AS d_hi,
		count(DISTINCT f.id) FILTER (WHERE e.value::float8 < 0) AS d_neg,
		count(DISTINCT f.id) FILTER (WHERE f.bucket = 1) AS d_b1,
		count(DISTINCT f.entity_id) AS d_ent
	FROM facts f, LATERAL jsonb_each_text(f.metrics) AS e(key, value), generate_series(1, 8) g
	GROUP BY e.key, f.entity_id % 16
) q;
SQL
cpid=$!
wait_for "[[ -s $D/cancel.out ]]" 10 || bail "cancel backend did not start"
bpid=$(sed -n '1p' "$D/cancel.out")
sql mdb "SELECT pg_cancel_backend(${bpid})" >/dev/null || true
wait "$cpid" 2>/dev/null || true
check "async pg_cancel_backend mid-spill leaves 0 temp files" \
	test "$(sql mdb "SELECT count(*) FROM pg_ls_tmpdir()")" = "0"

# Post-cancel query still returns exact parity
post_diff=$(sql mdb <<SQL
SET jit = off;
SET sift.gpu = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET work_mem = '256kB';
SET hash_mem_multiplier = 1;
CREATE TEMP TABLE post_out AS ${Q};
SELECT count(*) FROM (
	(TABLE post_out EXCEPT ALL TABLE heap_ref)
	UNION ALL
	(TABLE heap_ref EXCEPT ALL TABLE post_out)
) d;
SQL
)
check "post-cancel query returns exact parity (diff=$post_diff)" test "$post_diff" = "0"

# Check index integrity and zero crashes
check "sift.check('facts_col', true) = 0" test "$(sql mdb "SELECT count(*) FROM sift.check('facts_col', true)")" = "0"
traps=$(grep -cE 'TRAP:|PANIC:|SIGSEGV|SIGABRT|Segmentation fault|ResourceOwner|terminated by signal' <(node_log mdb) || true)
check "0 crashes/PANICs in server log (traps=$traps)" test "$traps" -eq 0
verbose_out=$(sql mdb "SET jit = off; SET sift.gpu = off; SET sift.enable_agg = on; SET sift.agg_force = on; SET work_mem = '256kB'; SET hash_mem_multiplier = 1; EXPLAIN (ANALYZE, VERBOSE) ${Q}")
check "EXPLAIN ANALYZE VERBOSE shows Memory Components" grep -q 'Memory Components:' <<< "$verbose_out"
