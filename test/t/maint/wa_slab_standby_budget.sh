#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init wa 1 "shared_preload_libraries = 'pg_sift'
autovacuum = on
autovacuum_naptime = '1s'
max_wal_size = 256MB
sift.async_maintenance = off
sift.test_create_format1 = off
sift.maintenance_wal_rate = 128"
node_start wa || bail "start failed"
sql wa "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE EXTENSION pg_walinspect" \
	"CREATE FUNCTION budgeted_step(regclass, int, int, OUT more boolean, OUT step_bytes bigint, OUT wal_bytes bigint)
	 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step'" \
	"CREATE TABLE wide_slab (id int, payload text) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX wide_slab_idx ON wide_slab USING sift_col (id, payload) WITH (key_order = 'id')" \
	"INSERT INTO wide_slab SELECT g, (SELECT string_agg(md5(g::text || ':' || j::text), '' ORDER BY j)
	 FROM generate_series(1, 625) j) FROM generate_series(1, 2300) g" >/dev/null || bail "wide slab setup failed"
has_slab() { sql wa "SELECT bool_or(has_slab) FROM sift._test_f2_partitions('wide_slab_idx')"; }
check "wide rows are pending in a hot slab" test "$(sql wa "SELECT sift._test_f2_l0_hot_promote('wide_slab_idx', true)")" = t
sql wa "SET enable_indexscan = off; SET enable_bitmapscan = off" \
	"SELECT count(*) FROM wide_slab" >/dev/null || bail "set heap visibility hints failed"
node_clone wa standby 2
node_start standby || bail "standby start failed"
streaming() { [[ $(sql wa "SELECT EXISTS (SELECT FROM pg_stat_replication WHERE state = 'streaming')") == t ]]; }
check "a physical standby is streaming" wait_for streaming 10
sql wa "ALTER SYSTEM SET synchronous_standby_names = '*'" "SELECT pg_reload_conf()" >/dev/null || bail "sync standby enable failed"
sync_streaming() { [[ $(sql wa "SELECT EXISTS (SELECT FROM pg_stat_replication WHERE state = 'streaming' AND sync_state = 'sync')") == t ]]; }
wait_for sync_streaming 10 || bail "sync standby did not become sync"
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
finish
