#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 15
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
sql wa "ALTER SYSTEM SET sift.async_maintenance = off" "ALTER SYSTEM SET autovacuum = off" "SELECT pg_reload_conf()" >/dev/null || bail "disable maintenance failed"
disabled() { [[ $(sql wa "SELECT current_setting('sift.async_maintenance') = 'off' AND current_setting('autovacuum') = 'off' AND NOT EXISTS (SELECT 1 FROM pg_stat_activity WHERE backend_type = 'autovacuum worker')") == t ]]; }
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
finish
