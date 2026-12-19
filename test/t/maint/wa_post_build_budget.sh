#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 27
node_init wa 1 "shared_preload_libraries = 'pg_sift'
autovacuum = on
autovacuum_naptime = '1s'
max_wal_size = 256MB
sift.async_maintenance = on
sift.test_create_format1 = off
sift.maintenance_wal_rate = 128"
node_start wa || bail "start failed"
sql wa "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE t (id int, v text) WITH (autovacuum_enabled = false)" \
	"INSERT INTO t SELECT g, md5(g::text) FROM generate_series(1, 50000) g" \
	"CREATE INDEX t_col ON t USING sift_col (id, v)" \
	"CREATE TABLE control WITH (autovacuum_enabled = false) AS SELECT * FROM t" \
	"CREATE INDEX control_btree ON control (id) INCLUDE (v)" \
	"DELETE FROM control WHERE id % 200 = 0" \
	"INSERT INTO t SELECT g, (SELECT string_agg(md5((100 * g + i)::text), '' ORDER BY i)
		FROM generate_series(1, 56) i) FROM generate_series(50001, 50250) g" >/dev/null || bail "setup failed"
sql wa "CREATE FUNCTION can_write(int, int, int, int, boolean, boolean DEFAULT false) RETURNS boolean
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_can_write'" >/dev/null || bail "budget probe setup failed"
check "write admission counts prior WAL and writes against both step caps" test "$(sql wa \
	"SELECT bool_and(can_write(cap, wal, writes, next, false) = allowed)
	 FROM (VALUES (32,31*1024,0,2,false), (32,20*1024,11,2,false), (32,20*1024,11,1,true),
	              (64,20*1024,40,4,true), (64,20*1024,40,5,false),
	              (32,0,0,32,true), (64,0,0,64,true), (64,8,0,64,false)) v(cap,wal,writes,next,allowed)")" = t
check "a fresh step refuses a 96 MiB estimate at either cap" test "$(sql wa \
	"SELECT NOT (can_write(32, 0, 0, 96, false) OR can_write(64, 0, 0, 96, false))")" = t
check "a fresh step admits one indivisible rewrite above either cap" test "$(sql wa \
	"SELECT bool_and(can_write(cap, wal, writes, cap + 8, true, repeated) = allowed)
	 FROM (VALUES (32), (64)) caps(cap)
	 CROSS JOIN (VALUES (0,0,false,true), (1,0,false,false), (64,0,false,false),
	                  (0,1,false,false), (0,0,true,false)) v(wal,writes,repeated,allowed)")" = t
enqueued=$(sql wa "SELECT enqueued FROM sift._test_maint_stats()")
lsn=$(sql wa "SELECT pg_current_wal_insert_lsn()")
running() { [[ $(sql wa "SELECT count(*) FROM sift.activity(true)
	WHERE kind = 'worker' AND relation = 't_col'::regclass AND job = 'slab_flush'
	AND phase = 'waiting_pace' AND wal_bytes > 0 AND total > 0 AND aux_workers = 0") == 1 ]]; }
idle() { [[ $(sql wa "SELECT pending FROM sift._test_maint_stats()") == 0 ]]; }
sql wa "SELECT sift._test_maint_enqueue('t_col'::regclass::oid, 1)" >/dev/null || bail "enqueue failed"
check "the L0 flush reports live pacing and progress" wait_for running 20
check "the flush and subsequent work drain" wait_for idle 20
check "post-build churn does not enqueue relation-wide rewrites" test "$(sql wa \
	"SELECT enqueued - $enqueued FROM sift._test_maint_stats()")" = 1
wal=$(sql wa "SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '$lsn')")
check "maintenance WAL stays below four times the churn bytes" test "$(sql wa \
	"SELECT $wal < 4 * sum(pg_column_size(t)) FROM t WHERE id > 50000")" = t

sql wa "CHECKPOINT" >/dev/null || bail "checkpoint failed"
lsn=$(sql wa "SELECT pg_current_wal_insert_lsn()")
sql wa "ALTER TABLE control SET (autovacuum_enabled = true, autovacuum_vacuum_threshold = 0,
	autovacuum_vacuum_scale_factor = 0, autovacuum_vacuum_insert_threshold = -1)" >/dev/null || bail "enable autovacuum failed"
vacuumed() { [[ $(sql wa "SELECT last_autovacuum IS NOT NULL FROM pg_stat_user_tables WHERE relname = 'control'") == t ]]; }
wait_for vacuumed 20 || bail "control autovacuum did not run"
check "the L0 flush writes less WAL than the B-tree cleanup of 250 scattered deletes" test "$(sql wa \
	"SELECT $wal <= pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '$lsn')")" = t
sql wa "ALTER SYSTEM SET sift.async_maintenance = off" "SELECT pg_reload_conf()" >/dev/null || bail "disable maintenance failed"
disabled() { [[ $(sql wa "SHOW sift.async_maintenance") == off ]]; }
wait_for disabled 10 || bail "maintenance was not disabled"
sql wa "CREATE TABLE large_group (id int, v text) WITH (autovacuum_enabled = false)" 	"CREATE INDEX large_col ON large_group USING sift_col (id, v)" 	"CREATE FUNCTION budgeted_step(regclass, int, int, OUT more boolean, OUT step_bytes bigint, OUT wal_bytes bigint)
	 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step'" >/dev/null || bail "compaction setup failed"
for i in 0 1; do
	sql wa "INSERT INTO large_group SELECT g, (SELECT string_agg(md5((100 * g + j)::text), '' ORDER BY j)
		FROM generate_series(1, 128) j) FROM generate_series(800 * $i + 1, 800 * ($i + 1)) g" 		"SELECT sift._test_f2_slab_flush('large_col', part_id, key_lo)
		 FROM sift._test_f2_partitions('large_col') WHERE has_slab" >/dev/null || bail "large group setup failed"
done
step() {
	sql wa "SET sift.test_limits = 'compact_l0_fanout=2,compact_l0_max=2'" \
		"SELECT more, step_bytes FROM budgeted_step('large_col', 3, $1 << 20)"
}
l0_parts() { sql wa "SELECT sum(l0_parts) FROM sift._test_f2_partitions('large_col')"; }
l0_before=$(l0_parts)
out=$(step 63) || bail "partially spent step failed"
IFS='|' read -r more step_bytes <<<"$out"
check "with 1 MiB left the step defers the multi-MiB compaction group" test "$more" = t -a "$(l0_parts)" = "$l0_before"
out=$(step 0) || bail "fresh step failed"
IFS='|' read -r more step_bytes <<<"$out"
check "with fresh headroom the same group compacts" test "$(l0_parts)" -lt "$l0_before"
within_budget() { (( step_bytes > 1024 * 1024 && step_bytes <= 64 * 1024 * 1024 )); }
check "the compaction charges multiple MiB of writes and WAL within the step cap" within_budget
sql wa "SET sift.test_limits = 'f2_granule_rows=256,l0_slab_flush_rows=128'" \
	"CREATE TABLE vm_budget (id int, at timestamptz NOT NULL) USING sift_table WITH (autovacuum_enabled = false)" \
	"CREATE INDEX vm_id ON vm_budget (id)" "CREATE INDEX vm_id_desc ON vm_budget (id DESC)" \
	"SELECT sift.set_ttl('vm_budget', 'at', interval '1 day')" \
	"INSERT INTO vm_budget SELECT g, now() - CASE WHEN g <= 400 THEN interval '2 days' ELSE interval '1 hour' END
	 FROM generate_series(1, 1000) g" \
	"INSERT INTO vm_budget SELECT g, now() FROM generate_series(1001, 2000) g" \
	"VACUUM (INDEX_CLEANUP OFF, TRUNCATE OFF) vm_budget" "SELECT sift.set_ttl('vm_budget', 'at', NULL)" \
	"CREATE FUNCTION budgeted_vm(regclass, int, OUT more boolean, OUT removed bigint)
	 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_vm'" >/dev/null || bail "VM budget setup failed"
vm_step() { sql wa "SELECT more, removed FROM budgeted_vm('vm_budget', $1)"; }
out=$(vm_step 0) || bail "exhausted VM step failed"
check "an exhausted step leaves orphan index entries in place" test "$out" = "t|0"
out=$(vm_step "8 * current_setting('block_size')::int") || bail "bounded VM sweep failed"
IFS='|' read -r more removed <<<"$out"
check "the VM sweep removes at most two orphan TIDs across both indexes and defers the rest" test "$more" = t -a "$removed" -gt 0 -a "$removed" -le 4
out=$(vm_step "64 * 1024 * 1024") || bail "fresh VM step failed"
check "a fresh step removes the remaining orphan index entries" test "$out" = "f|$((800 - removed))"

sql wa "CREATE UNLOGGED TABLE small_slab (id int) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX small_slab_idx ON small_slab USING sift_col (id)" "INSERT INTO small_slab VALUES (1)" >/dev/null || bail "small slab setup failed"
check "an unlogged header-only flush spends one block without WAL" test "$(sql wa \
	"SELECT NOT more AND step_bytes = current_setting('block_size')::int AND wal_bytes = 0
	 FROM budgeted_step('small_slab_idx', 1, 0)")" = t

sql wa "DROP TABLE control, large_group, t, vm_budget, small_slab" >/dev/null || bail "remove completed fixtures failed"

sql wa "CREATE TABLE wide_slab (id int, payload text) WITH (autovacuum_enabled = false)" \
	"CREATE EXTENSION pg_walinspect" \
	"CREATE INDEX wide_slab_idx ON wide_slab USING sift_col (id, payload) WITH (key_order = 'id')" \
	"INSERT INTO wide_slab SELECT g, (SELECT string_agg(md5(g::text || ':' || j::text), '' ORDER BY j)
	 FROM generate_series(1, 625) j) FROM generate_series(1, 2300) g" >/dev/null || bail "wide slab setup failed"
has_slab() { sql wa "SELECT bool_or(has_slab) FROM sift._test_f2_partitions('wide_slab_idx')"; }
check "wide rows are pending in a hot slab" test "$(sql wa "SELECT sift._test_f2_l0_hot_promote('wide_slab_idx', true)")" = t
sql wa "SET enable_indexscan = off; SET enable_bitmapscan = off" 	"SELECT count(*) FROM wide_slab" >/dev/null || bail "set heap visibility hints failed"
node_clone wa standby 2
node_start standby || bail "standby start failed"
streaming() { [[ $(sql wa "SELECT EXISTS (SELECT FROM pg_stat_replication WHERE state = 'streaming')") == t ]]; }
check "a physical standby is streaming" wait_for streaming 10
sql wa "ALTER SYSTEM SET synchronous_standby_names = '*'" "SELECT pg_reload_conf()" >/dev/null || bail "sync standby enable failed"
sync_streaming() { [[ $(sql wa "SELECT EXISTS (SELECT FROM pg_stat_replication WHERE state = 'streaming' AND sync_state = 'sync')") == t ]]; }
wait_for sync_streaming 10 || bail "sync standby did not become sync"
deferred_write() {
	local index=$1 kind=$2 seed=$3

	sql wa "SELECT more AND wal_bytes <= 32 * current_setting('block_size')::int
	 AND step_bytes = ($seed::bigint << 20) + wal_bytes FROM budgeted_step('$index', $kind, $seed << 20)"
}
atomic_write() {
	local index=$1 kind=$2
	shift 2

	sql wa "SELECT more AND data_bytes BETWEEN (32::bigint << 20) AND (48::bigint << 20)
	 AND wal_bytes BETWEEN (32::bigint << 20) AND (48::bigint << 20)
	 AND step_bytes > (64::bigint << 20)
	 FROM (SELECT *, step_bytes - wal_bytes AS data_bytes FROM budgeted_step('$index', $kind, 0)) s" "$@"
}
manifest() { sql wa "SELECT manifest_version FROM sift._test_f2_meta('$1')"; }
slab_deferred() {
	local before lsn

	before=$(manifest wide_slab_idx)
	lsn=$(sql wa "SELECT pg_current_wal_insert_lsn()")
	local outcome
	outcome=$(sql wa "SELECT more, step_bytes, wal_bytes FROM budgeted_step('wide_slab_idx', 1, 1 << 20)") || return 1
	diag "deferred step (more, step bytes, WAL bytes): $outcome"
	[[ $outcome == 't|1048576|0' && $(manifest wide_slab_idx) == "$before" && $(has_slab) == t ]] &&
		[[ $(sql wa "SELECT CASE WHEN '$lsn'::pg_lsn >= pg_current_wal_flush_lsn() THEN true ELSE
			NOT EXISTS (SELECT FROM pg_get_wal_block_info('$lsn', pg_current_wal_flush_lsn(), false)
			WHERE relfilenode = pg_relation_filenode('wide_slab_idx')) END") == t ]]
}
check "the partly spent 32 MiB step defers the hot slab without publishing or writing data pages" slab_deferred
standby_clean() {
	catchup wa standby && [[ $(sql standby "SELECT manifest_version = $(manifest wide_slab_idx)
		AND NOT EXISTS (SELECT FROM sift.check('wide_slab_idx', true)) FROM sift._test_f2_meta('wide_slab_idx')") == t ]]
}
check "standby replay and integrity after the deferred slab flush" standby_clean
sql wa "ALTER SYSTEM RESET synchronous_standby_names" "SELECT pg_reload_conf()" >/dev/null || bail "sync standby reset failed"
node_stop standby
disconnected() { ! streaming; }
check "the standby disconnects" wait_for disconnected 10
slab_rebuilt() {
	[[ $(sql wa "SELECT NOT more AND step_bytes - (1::bigint << 20) BETWEEN (40::bigint << 20) AND (56::bigint << 20)
		AND step_bytes - wal_bytes > (20::bigint << 20) AND wal_bytes > (20::bigint << 20)
		FROM budgeted_step('wide_slab_idx', 1, 1 << 20)" "SELECT href_flushes FROM sift._test_f2_l0_stats()") == $'t\n1' ]]
}
check "the same partly spent step admits the hot slab under the 64 MiB cap" slab_rebuilt
check "the slab is gone and all rows are in a clean part" test "$(sql wa \
	"SELECT NOT bool_or(has_slab) AND sum(total_rows) = 2300 AND NOT EXISTS (SELECT FROM sift.check('wide_slab_idx', true))
	 FROM sift._test_f2_partitions('wide_slab_idx')")" = t
node_start standby || bail "standby restart failed"
check "standby replay and integrity after the admitted slab flush" standby_clean
node_stop standby
sql wa "SELECT pg_drop_replication_slot('standby')" >/dev/null || bail "remove standby slot failed"
rm -rf "$(dir standby)/data"

sql wa "SET max_parallel_maintenance_workers = 0; SET maintenance_work_mem = '128MB';
	SET sift.test_limits = 'f2_granule_rows=128'; SELECT setseed(0.5)" \
	"CREATE TABLE groups (id int, g int, PRIMARY KEY (id, g)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO groups SELECT i, i % 8000 FROM generate_series(1, 40000) i" \
	"CREATE INDEX groups_journal ON groups USING sift_col (id, g) WITH (track_changes = 'ctid')" \
	"CREATE TABLE facts WITH (autovacuum_enabled = false) AS
	 SELECT 1 + i % 40000 AS fk, date '2000-01-01' + i % 10000 AS day,
	        random() AS m1, random() AS m2, random() AS m3, random() AS m4,
	        random() AS m5, random() AS m6, random() AS m7, random() AS m8
	 FROM generate_series(1, 210000) i" \
	"CREATE INDEX facts_idx ON facts USING sift_col (fk, day, m1, m2, m3, m4, m5, m6, m7, m8)
	 WITH (key_order = 'fk, day', scope = 'g: fk -> groups(id, g)', track_changes = 'ctid')" >/dev/null || bail "large scope setup failed"
check "the packed scope summary fits the 64 MiB cap before WAL" test "$(sql wa \
	"SELECT (regexp_match(sift._test_f2_scope_info('facts_idx', 0), 'chunks_packed=([0-9]+)'))[1]::bigint BETWEEN 32 * 1024 * 1024 AND 48 * 1024 * 1024")" = t
sql wa "TRUNCATE groups" "INSERT INTO groups SELECT i, (i + 1) % 8000 FROM generate_series(1, 40000) i" >/dev/null || bail "journal reset failed"
scope_current() { sql wa "SELECT sift._test_f2_scope_current('facts_idx', 0)"; }
scope_stale() { [[ $(scope_current) == f && $(deferred_write facts_idx 4 16) == t && $(scope_current) == f ]]; }
check "a partly spent step defers the scope summary without data writes" scope_stale
scope_rebuilt() {
	[[ $(atomic_write facts_idx 4) == t ]] &&
		[[ $(sql wa "SELECT sift._test_f2_scope_current('facts_idx', 0)
			AND NOT EXISTS (SELECT FROM sift.check('facts_idx', true))") == t ]]
}
check "one fresh step charges scope data and WAL above the cap and the index checks clean" scope_rebuilt
over=$(sed -n 's/.*SIFTMEM_SCOPE name=scope_par_build peak=\([0-9]*\) budget=\([0-9]*\) .*/\1 \2/p' "$(dir wa)/postgres.log" | awk '$1 > $2' | wc -l)
check "no participant of a scope build over 8000 keys holds more than its share of the build memory" test "$over" -eq 0
finish
