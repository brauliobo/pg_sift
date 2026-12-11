#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 5
node_init shards 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_limits = 'f2_granule_rows=64'
sift.test_agg_par_min_rows = 0
maintenance_work_mem = '4MB'
max_parallel_workers = 2
max_parallel_workers_per_gather = 2
parallel_leader_participation = off
min_parallel_table_scan_size = 0
parallel_setup_cost = 0
parallel_tuple_cost = 0
jit = off"
node_start shards || bail "start failed"
D=$(dir shards)

hot=$(sql shards "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE FUNCTION l0_hot_dirs(regclass) RETURNS int LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_l0_hot_dirs'" \
	"CREATE TABLE facts (id int, v text) WITH (parallel_workers = 2)" \
	"INSERT INTO facts SELECT i, 'base' FROM generate_series(1, 256) i" \
	"CREATE INDEX facts_idx ON facts USING sift_col (id, v) WITH (key_order = 'id', track_changes = 'ctid')" \
	"UPDATE facts SET v = 'patched' WHERE id = 2" \
	"INSERT INTO facts SELECT i, 'first' FROM generate_series(1000, 1127) i" \
	"SELECT sift._test_f2_l0_hot_promote('facts_idx', true)") || bail "setup failed"
check "promotion places the existing L0 rows in shard zero" test "$hot" = t

# Keep a writer in slot zero's stripe connected if it is offered first, then take the next slot.
writers=()
for writer in writer_a writer_b; do
	sess_open shards "$writer"
	writers+=("$writer")
	sess_say "$writer" "\\set ON_ERROR_STOP on"
	sess_say "$writer" "SELECT 'shard=' || (id & 7) FROM pg_stat_get_backend_idset() id WHERE pg_stat_get_backend_pid(id) = pg_backend_pid();"
	wait_for "grep -q '^shard=' '$D/$writer.out'" 10 || bail "could not identify the writer's shard"
	shard=$(sed -n 's/^shard=//p' "$D/$writer.out")
	(( shard == 0 )) || break
done
(( shard != 0 )) || bail "the second writer needs a different shard"
sess_say "$writer" "INSERT INTO facts SELECT i, 'second' FROM generate_series(2000, 2127) i; ANALYZE facts;"
for writer in "${writers[@]}"; do sess_close "$writer" || bail "inserting the second shard failed"; done

fixture=$(sql shards "SELECT l0_hot_dirs('facts_idx'), count(*) FILTER (WHERE what = 'col_delta') FROM sift.col_extents('facts_idx')") || bail "could not inspect the fixture"
check "one hot partition and one column-delta extent" test "$fixture" = '1|1'

gate=35261
tap_tx_hold shards shard_gate "SELECT pg_advisory_lock($gate)"
sql shards "SET sift.test_item_gate = $gate" \
	"EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT id, v, count(*) FROM facts WHERE id >= 1000 GROUP BY id, v" \
	>"$D/shard_plan.out" 2>"$D/shard_plan.err" &
scan_pid=$!

# Only the two populated shards qualify. The worker stops after its first claim until both workers have claimed one.
waiting() {
	sql shards "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a USING (pid)
		WHERE locktype = 'advisory' AND classid = 0 AND objid = $gate AND objsubid = 1 AND NOT granted AND backend_type = 'parallel worker'"
}
wait_for '[[ $(waiting) == 2 ]]' 30 || bail "both workers must claim a shard"
claimed=$(waiting)
tap_tx_release shard_gate
wait "$scan_pid" || bail "shard scan failed: $(cat "$D/shard_plan.err")"
out=$(cat "$D/shard_plan.out")
workers=$(sed -n 's/.*Workers Launched: //p' <<<"$out")
batches=$(sed -n 's/.* \([0-9][0-9]*\) work batches stolen.*/\1/p' <<<"$out")
check "parallel Sift Aggregate launched $workers workers" bash -c '[[ $1 = 2 && $2 == *"Parallel Custom Scan (Sift Aggregate)"* ]]' _ "$workers" "$out"
check "$claimed participants claimed $batches batches from two shards (max one shard per participant)" \
	test "$claimed|$batches" = '2|2'

out=$(sql shards <<'SQL'
CREATE FUNCTION pg_temp.check_rows()
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	q constant text := 'SELECT id, v, count(*) FROM facts GROUP BY id, v';
	p jsonb;
	parallel_ok bool;
	serial_ok bool;
	serial_diff bigint;
	heap_diff bigint;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) CREATE TEMP TABLE parallel_rows AS ' || q INTO p;
	parallel_ok := jsonb_path_exists(p, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Parallel Aware" == true)')
		AND jsonb_path_exists(p, '$.**."Workers Launched" ? (@ == 2)');
	SET LOCAL max_parallel_workers_per_gather = 0;
	SET LOCAL sift.agg_force = on;
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) CREATE TEMP TABLE serial_rows AS ' || q INTO p;
	serial_ok := jsonb_path_exists(p, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Parallel Aware" == false)');
	SET LOCAL sift.agg_force = off;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	EXECUTE 'CREATE TEMP TABLE heap_rows AS ' || q;
	SELECT count(*) INTO serial_diff FROM ((TABLE parallel_rows EXCEPT ALL TABLE serial_rows)
		UNION ALL (TABLE serial_rows EXCEPT ALL TABLE parallel_rows)) d;
	SELECT count(*) INTO heap_diff FROM ((TABLE parallel_rows EXCEPT ALL TABLE heap_rows)
		UNION ALL (TABLE heap_rows EXCEPT ALL TABLE parallel_rows)) d;
	RETURN concat_ws('|', parallel_ok, serial_ok, serial_diff, heap_diff);
END $$;
SELECT pg_temp.check_rows();
SQL
) || bail "parity query failed"
check "mixed base, L0 and column-delta rows agree across confirmed parallel and serial Sift plans and the heap ($out)" \
	test "$out" = 't|t|0|0'
finish
