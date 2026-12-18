#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

done_testing
# a projection builds in parallel over the parts of its base: a small base that still splits into several key ranges
node_init proj 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
max_wal_size = '256MB'
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.test_limits = 'f2_granule_rows=1024,par_range_granules=1'
statement_timeout = '60s'"
node_start proj || bail "start failed"
D=$(dir proj)
sql proj <<'SQL' >/dev/null || bail "fixture setup"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_walinspect;
SET sift.async_maintenance = off;
CREATE TABLE events (id int, amount int, flag int, units int, payload jsonb) WITH (parallel_workers = 2);
INSERT INTO events
SELECT i, i % 73, i % 3, i % 97, jsonb_build_object('body', (
	SELECT string_agg(md5(i::text || ':' || j::text), '' ORDER BY j) FROM generate_series(1, 128) j
))
FROM generate_series(1, 16000) i;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_col ON events USING sift_col (id, amount, flag, units, payload)
	WITH (key_order = 'id', paths = 'payload.body text', preagg = 'off');

CREATE TABLE items (id int, amount int, flag int, units int) USING sift_table WITH (parallel_workers = 2);
SELECT format('INSERT INTO items SELECT i, i %% 73, i %% 3, i %% 97 FROM generate_series(%s, %s) i',
	b * 4000 + 1, (b + 1) * 4000),
	'SELECT sift.promote(''items'')'
FROM generate_series(0, 3) b ORDER BY b \gexec
ANALYZE items;

CREATE TABLE orders (id int, amount int, flag int, units int) PARTITION BY RANGE (id);
CREATE TABLE orders_first PARTITION OF orders FOR VALUES FROM (1) TO (16001);
CREATE TABLE orders_second PARTITION OF orders FOR VALUES FROM (16001) TO (32001) PARTITION BY RANGE (id);
CREATE TABLE orders_second_leaf PARTITION OF orders_second FOR VALUES FROM (16001) TO (32001);
INSERT INTO orders SELECT i, i % 73, i % 3, i % 97 FROM generate_series(1, 32000) i;
VACUUM (FREEZE, ANALYZE) orders_first, orders_second_leaf;
ANALYZE orders;
CREATE INDEX orders_col ON orders USING sift_col (id, amount, flag, units) WITH (key_order = 'id', preagg = 'off');
SQL

out=$(sql proj <<'SQL'
CREATE FUNCTION create_nested_projection() RETURNS event_trigger LANGUAGE plpgsql AS $$
BEGIN
	IF current_setting('sift.async_maintenance') = 'on' THEN
		PERFORM set_config('sift.async_maintenance', 'off', true);
		CREATE INDEX orders_nested ON orders USING sift_proj (id) INCLUDE (amount)
			WITH (populate = 'async', refresh = 'manual');
		PERFORM set_config('sift.async_maintenance', 'on', true);
	END IF;
END
$$;
CREATE EVENT TRIGGER create_nested_projection ON ddl_command_start WHEN TAG IN ('CREATE INDEX')
	EXECUTE FUNCTION create_nested_projection();
SELECT enqueued AS before FROM sift._test_maint_stats() \gset
CREATE INDEX IF NOT EXISTS orders_nested ON ONLY orders USING sift_proj (id) INCLUDE (amount);
SELECT enqueued = :before AND (
	SELECT count(*) = 2 AND bool_and(s.state = 'building' AND s.live_rows = 0)
	FROM pg_partition_tree('orders_nested') p CROSS JOIN LATERAL sift.status(p.relid) s WHERE p.isleaf
) FROM sift._test_maint_stats();
DROP EVENT TRIGGER create_nested_projection;
DROP INDEX orders_nested;
SQL
) || bail "nested CREATE INDEX failed"
check "skipped ON ONLY does not wake the projection created by a nested trigger" test "$out" = t

parity() {
	local table=$1 index=$2 query plan actual oracle
	query="SELECT id, amount, units FROM $table WHERE flag = 1 ORDER BY amount DESC NULLS LAST, id LIMIT 64"
	plan=$(sql proj "SET enable_sort = off" "EXPLAIN (COSTS OFF) $query") || return
	actual=$(sql proj "SET enable_sort = off" "$query") || return
	oracle=$(sql proj "SET sift.enable_scan = off" "$query") || return
	[[ -n $actual && $actual == "$oracle" ]] && grep -qw "$index" <<< "$plan" && return 0
	diag "$table expected projection $index; plan:"$'\n'"$plan"
	return 1
}

measure_build() {
	local table=$1 index=$2 concurrent=${3:-} out workers wal size blocks base ratio pg_temp_bytes
	local gate_wait="wait_event = 'advisory'"
	local writer_timeout="SET lock_timeout = '2s'" # timeout-ok: PostgreSQL bounds the writer's wait while the build is held at publication.
	local expr="USING sift_proj (amount DESC NULLS LAST, id) INCLUDE (units) WITH (refresh = 'manual') WHERE flag = 1"
	sql proj "CHECKPOINT" || bail "checkpoint before $index"
	sess_open proj build
	sess_say build '\set ON_ERROR_STOP on'
	sess_say build "SET sift.async_maintenance = off; SET application_name = 'proj_build';"
	sess_say build 'SELECT pg_current_wal_insert_lsn() AS start_lsn, temp_bytes AS start_temp
		FROM pg_stat_database WHERE datname = current_database() \gset'
	sess_say build "SELECT coalesce(sum(idx_blks_read + idx_blks_hit), 0) AS start_blks
		FROM pg_statio_user_indexes WHERE indexrelid = to_regclass('events_col') AND relid = '$table'::regclass \gset"
	if [[ -n $concurrent ]]; then
		sess_open proj gate
		sess_say gate "SELECT pg_advisory_lock(20983, 8); \echo locked"
		wait_for 'grep -qx locked "$D/gate.out"' 30 || bail "lock build gate"
		sess_say build "SET sift.test_build_gate = on;"
	fi
	sess_say build "CREATE INDEX $concurrent $index ON $table $expr;"
	if [[ -n $concurrent ]]; then
		wait_for '[[ $(sess_count proj proj_build "$gate_wait") == 1 ]]' 30 || bail "$index did not reach publication"
		check "$index allows writes during the publication wait" sql proj "$writer_timeout" \
			"INSERT INTO $table VALUES (16001, 1000, 1, 9), (16002, 1001, 1, 9)" \
			"UPDATE $table SET units = 10 WHERE id = 16001" \
			"DELETE FROM $table WHERE id = 16002"
		sess_close gate || bail "release build gate"
	fi
	sess_say build 'SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null'
	sess_say build "SELECT 'metrics', workers_launched, (SELECT sum(record_length) FROM (
			SELECT DISTINCT start_lsn, record_length FROM pg_get_wal_block_info(:'start_lsn', pg_current_wal_lsn(), false)
			WHERE relfilenode = pg_relation_filenode('$index')) records),
		pg_relation_size('$index'), coalesce((SELECT idx_blks_read + idx_blks_hit - :start_blks
			FROM pg_statio_user_indexes WHERE indexrelid = 'events_col'::regclass AND relid = '$table'::regclass), 0),
		pg_relation_size('events_col') / current_setting('block_size')::int, temp_bytes - :start_temp
	FROM sift._test_build_stats() CROSS JOIN pg_stat_database WHERE datname = current_database();"
	sess_close build || { diag "$(cat "$D/build.out")"; bail "$index build failed"; }
	out=$(sed -n 's/^metrics|//p' "$D/build.out")
	[[ -n $out ]] || { diag "$(cat "$D/build.out")"; bail "$index build metrics missing"; }
	IFS='|' read -r workers wal size blocks base pg_temp_bytes <<< "$out"
	ratio=$(awk -v w="$wal" -v s="$size" 'BEGIN { if (s > 0) printf "%.3f", w / s }')
	diag "$index workers=$workers pg_temp=$pg_temp_bytes wal=$wal size=$size wal/size=$ratio idx_blks=$blocks wide_base_blks=$base"
	check "$index launches a parallel worker" test "$workers" -ge 1
	# Parallel workers use small temporary files to return derived ledger records.
	check "$index uses at most 8 KiB of PostgreSQL temp files" test "$pg_temp_bytes" -le 8192
	check "$index WAL/size <= 1.45" awk -v w="$wal" -v s="$size" 'BEGIN { exit !(s > 0 && w > 0 && w * 100 <= s * 145) }'
	if [[ $table == events ]]; then
		check "$index touches at most 5% of wide base blocks" awk -v r="$blocks" -v b="$base" 'BEGIN { exit !(r > 0 && r * 20 <= b) }'
	fi
	check "$index serves the query with exact scan parity" parity "$table" "$index"
}

measure_build events events_sync
sql proj "DROP INDEX events_sync" || bail "drop sync projection"
measure_build events events_cic CONCURRENTLY
measure_build items items_cic CONCURRENTLY

out=$(sql proj <<'SQL'
BEGIN;
CREATE INDEX orders_proj ON orders USING sift_proj (amount DESC NULLS LAST, id) INCLUDE (units, flag)
	WITH (populate = 'async', refresh = 'manual') WHERE flag = 1;
SELECT count(*) = 2 AND bool_and(s.state = 'building' AND s.live_rows = 0)
FROM pg_partition_tree('orders_proj') p CROSS JOIN LATERAL sift.status(p.relid) s WHERE p.isleaf;
COMMIT;
SQL
) || bail "partitioned async CREATE INDEX failed"
check "async CREATE publishes two unpopulated leaves" test "$out" = t
leaves_ready() {
	[[ $(sql proj "SELECT count(*) = 2 AND bool_and(s.state = 'ready' AND s.live_rows > 0) AND sum(s.live_rows) = 10667
		FROM pg_partition_tree('orders_proj') p CROSS JOIN LATERAL sift.status(p.relid) s WHERE p.isleaf") == t ]]
}
check "async CREATE wakes both leaves" wait_for leaves_ready 30
first_index="SELECT p.relid FROM pg_partition_tree('orders_proj') p JOIN pg_index i ON i.indexrelid = p.relid
	WHERE i.indrelid = 'orders_first'::regclass"
old_first=$(sql proj "SELECT ($first_index)::oid") || bail "find first projection leaf"
sess_open proj hold_leaf
sess_say hold_leaf "SET application_name = 'proj_hold_leaf'; BEGIN; LOCK TABLE orders_second_leaf IN SHARE UPDATE EXCLUSIVE MODE; \echo locked"
wait_for 'grep -qx locked "$D/hold_leaf.out"' 30 || bail "lock later leaf"
sess_open proj reindex
sess_say reindex '\set ON_ERROR_STOP on'
sess_say reindex "SET application_name = 'proj_reindex'; REINDEX INDEX CONCURRENTLY orders_proj;"
blocked="WHERE application_name = 'proj_reindex' AND EXISTS (SELECT FROM pg_stat_activity h
	WHERE h.application_name = 'proj_hold_leaf' AND h.pid = ANY(pg_blocking_pids(pg_stat_activity.pid)))"
wait_for '[[ $(sql proj "SELECT count(*) FROM pg_stat_activity $blocked") == 1 ]]' 30 || bail "REINDEX did not reach the locked leaf"
committed_leaf_ready() {
	[[ $(sql proj "SELECT p.relid::oid <> $old_first::oid AND s.state = 'ready' AND s.live_rows = 5334
		FROM (SELECT ($first_index) AS relid) p CROSS JOIN LATERAL sift.status(p.relid) s") == t ]]
}
check "async REINDEX wakes its committed leaf while the later leaf is blocked" wait_for committed_leaf_ready 30
[[ $(sql proj "SELECT pg_cancel_backend(pid) FROM pg_stat_activity $blocked") == t ]] || bail "cancel blocked REINDEX"
sess_close reindex
check "the later leaf's REINDEX is canceled" grep -q 'canceling statement due to user request' "$D/reindex.out"
sess_close hold_leaf || bail "release later leaf"
check "the committed leaf stays ready after cancellation" committed_leaf_ready
sql proj "REINDEX INDEX CONCURRENTLY orders_proj" || bail "partitioned async REINDEX failed"
check "async REINDEX wakes both leaves" wait_for leaves_ready 30
sess_open proj skip_leaf
sess_say skip_leaf "BEGIN; LOCK TABLE orders_second_leaf IN ACCESS EXCLUSIVE MODE; \echo locked"
wait_for 'grep -qx locked "$D/skip_leaf.out"' 30 || bail "lock leaf for skipped CREATE INDEX"
skip_timeout="SET lock_timeout = '2s'" # timeout-ok: an attempted wake would block on the locked leaf.
check "CREATE INDEX IF NOT EXISTS ON ONLY skips the locked leaf" sql proj "$skip_timeout" \
	"CREATE INDEX IF NOT EXISTS orders_proj ON ONLY orders USING sift_proj (amount DESC NULLS LAST, id) INCLUDE (units, flag)
		WITH (populate = 'async', refresh = 'manual') WHERE flag = 1"
sess_close skip_leaf || bail "release locked leaf"
sql proj <<'SQL' || bail "create a partially attached projection"
CREATE INDEX orders_partial ON ONLY orders USING sift_proj (id) INCLUDE (amount);
CREATE INDEX orders_first_partial ON orders_first USING sift_proj (id) INCLUDE (amount);
ALTER INDEX orders_partial ATTACH PARTITION orders_first_partial;
SQL
recursive_skip() {
	local parent=$1 child=$2 valid=$3 holder=lock_$1
	[[ $(sql proj "SELECT indisvalid = $valid FROM pg_index WHERE indexrelid = '$parent'::regclass") == t ]] ||
		bail "unexpected validity of $parent"
	sess_open proj "$holder"
	sess_say "$holder" "BEGIN; ALTER INDEX $child RENAME TO orders_first_locked; \echo locked"
	wait_for 'grep -qx locked "$D/$holder.out"' 30 || bail "lock index $child"
	check "recursive CREATE INDEX IF NOT EXISTS skips the locked child of $parent" sql proj "$skip_timeout" \
		"CREATE INDEX IF NOT EXISTS $parent ON orders USING sift_proj (id) INCLUDE (amount)"
	sess_close "$holder" || bail "release index $child"
}
order_first=$(sql proj "SELECT ($first_index)::regclass") || bail "find rebuilt first projection leaf"
recursive_skip orders_proj "$order_first" true
recursive_skip orders_partial orders_first_partial false
sql proj "DROP INDEX orders_partial" || bail "drop partially attached projection"

order_leaf=$(sql proj "SELECT relid::text FROM pg_partition_tree('orders_proj') WHERE isleaf ORDER BY level DESC LIMIT 1") ||
	bail "find nested projection"
check "partitioned projection serves the query with exact scan parity" parity orders "$order_leaf"

sql proj <<'SQL' || bail "create async leaf projection"
CREATE FUNCTION verify_leaf_building() RETURNS event_trigger LANGUAGE plpgsql AS $$
BEGIN
	IF NOT EXISTS (SELECT FROM sift.status('orders_first_async') WHERE state = 'building' AND live_rows = 0) THEN
		RAISE EXCEPTION 'the concurrent projection must start unpopulated';
	END IF;
END
$$;
CREATE EVENT TRIGGER verify_leaf_building ON ddl_command_end WHEN TAG IN ('CREATE INDEX') EXECUTE FUNCTION verify_leaf_building();
CREATE INDEX CONCURRENTLY orders_first_async ON orders_first USING sift_proj (id) INCLUDE (amount) WITH (populate = 'async', refresh = 'manual') WHERE flag = 1;
DROP EVENT TRIGGER verify_leaf_building;
DROP FUNCTION verify_leaf_building();
SQL
async_leaf_ready() {
	[[ $(sql proj "SELECT state = 'ready' AND live_rows = 5334 FROM sift.status('orders_first_async')") == t ]]
}
check "concurrent leaf creation wakes its async projection" wait_for async_leaf_ready 30
old_leaf=$(sql proj "SELECT 'orders_first_async'::regclass::oid") || bail "find async leaf projection"
sql proj "REINDEX (CONCURRENTLY false, CONCURRENTLY true) INDEX orders_first_async" || bail "rebuild async leaf projection"
replacement_leaf=$(sql proj "SELECT 'orders_first_async'::regclass::oid") || bail "find rebuilt leaf projection"
check "the last CONCURRENTLY option swaps the leaf projection OID" test "$replacement_leaf" != "$old_leaf"
check "REINDEX wakes the replacement leaf projection" wait_for async_leaf_ready 30
sql proj "DROP INDEX orders_first_async" || bail "drop async leaf projection"
sql proj <<'SQL' || bail "create dormant dependent projections"
SET sift.async_maintenance = off;
CREATE INDEX orders_pending ON orders USING sift_proj (amount DESC NULLS LAST, id) INCLUDE (units, flag)
	WITH (populate = 'async', refresh = 'manual') WHERE flag = 1;
SQL
pending_leaves() {
	[[ $(sql proj "SELECT count(*) = 2 AND bool_and(s.state = '$1') AND sum(s.live_rows) = $2
		FROM pg_partition_tree('orders_pending') p CROSS JOIN LATERAL sift.status(p.relid) s WHERE p.isleaf") == t ]]
}
check "the two dependent projections start unpopulated" pending_leaves building 0
sql proj "REINDEX INDEX CONCURRENTLY orders_col" || bail "rebuild partitioned sift_col base"
check "partitioned sift_col rebuild wakes both dependent projections" wait_for 'pending_leaves ready 10667' 30
sql proj "DROP INDEX orders_proj" || bail "drop the projection on the original base"
order_leaf=$(sql proj "SELECT relid::text FROM pg_partition_tree('orders_pending') WHERE isleaf ORDER BY level DESC LIMIT 1") ||
	bail "find rebuilt nested projection"

sess_open proj detach_gate
sess_say detach_gate "SELECT pg_advisory_lock(20983, 8); \echo locked"
wait_for 'grep -qx locked "$D/detach_gate.out"' 30 || bail "lock detached build gate"
sess_open proj leaf_build
sess_say leaf_build "SET application_name = 'proj_leaf_build'; SET sift.test_build_gate = on;
	CREATE INDEX CONCURRENTLY orders_canceled ON orders_second_leaf USING sift_proj (amount DESC NULLS LAST, id)
		INCLUDE (units) WITH (refresh = 'manual') WHERE flag = 1;"
gate_wait="wait_event = 'advisory'"
wait_for '[[ $(sess_count proj proj_leaf_build "$gate_wait") == 1 ]]' 30 || bail "leaf build did not reach publication"
sess_open proj detach
sess_say detach '\set ON_ERROR_STOP on'
sess_say detach "SET application_name = 'proj_detach'; ALTER TABLE orders_second DETACH PARTITION orders_second_leaf;"
detach_blocked="EXISTS (SELECT FROM pg_stat_activity b
	WHERE b.application_name = 'proj_leaf_build' AND b.pid = ANY(pg_blocking_pids(pg_stat_activity.pid)))"
check "DETACH waits for the leaf build at publication" wait_for '[[ $(sess_count proj proj_detach "$detach_blocked") == 1 ]]' 30
[[ $(sql proj "SELECT pg_cancel_backend(pid) FROM pg_stat_activity
	WHERE application_name = 'proj_leaf_build' AND $gate_wait") == t ]] || bail "cancel leaf build at publication"
sess_close leaf_build || bail "close canceled leaf build"
check "the leaf build is canceled at publication" grep -q 'canceling statement due to user request' "$D/leaf_build.out"
sess_close detach_gate || bail "release detached build gate"
sess_close detach || { diag "$(cat "$D/detach.out")"; bail "detach failed after cancellation"; }
out=$(sql proj "SELECT NOT EXISTS (SELECT FROM pg_inherits WHERE inhrelid IN ('orders_second_leaf'::regclass, '$order_leaf'::regclass))
	AND (SELECT NOT indisvalid FROM pg_index WHERE indexrelid = 'orders_canceled'::regclass)
	AND (SELECT state = 'ready' AND live_rows = 5333 FROM sift.status('$order_leaf'))") || bail "inspect detached leaf"
check "DETACH preserves the ready projection and leaves the canceled build invalid" test "$out" = t
check "the detached projection serves the query with exact scan parity" parity orders_second_leaf "$order_leaf"
sql proj "DROP INDEX orders_canceled" || bail "drop canceled build"
sql proj <<'SQL' || bail "set up the unrelated REINDEX target"
CREATE TABLE rebuild_target (id int);
CREATE INDEX rebuild_target_id ON rebuild_target (id);
CREATE EVENT TRIGGER create_nested_projection ON ddl_command_start WHEN TAG IN ('REINDEX')
	EXECUTE FUNCTION create_nested_projection();
SQL
for target in 'INDEX CONCURRENTLY rebuild_target_id' 'TABLE CONCURRENTLY rebuild_target'; do
	out=$(sql proj <<SQL
SELECT enqueued AS before FROM sift._test_maint_stats() \gset
REINDEX $target;
SELECT enqueued = :before AND (
	SELECT count(*) = 1 AND bool_and(s.state = 'building' AND s.live_rows = 0)
	FROM pg_partition_tree('orders_nested') p CROSS JOIN LATERAL sift.status(p.relid) s WHERE p.isleaf
) FROM sift._test_maint_stats();
DROP INDEX orders_nested;
SQL
	) || bail "nested REINDEX trigger failed"
	check "REINDEX ${target%% *} leaves the unrelated trigger projection unpopulated" test "$out" = t
done
sql proj "DROP EVENT TRIGGER create_nested_projection" "DROP FUNCTION create_nested_projection()" || bail "remove the REINDEX trigger"
check "all relations pass sift.check" test "$(sql proj "SELECT count(*) FROM sift.check()")" = 0
finish
