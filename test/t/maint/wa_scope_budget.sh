#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init wa 1 "shared_preload_libraries = 'pg_sift'
autovacuum = on
autovacuum_naptime = '1s'
max_wal_size = 256MB
sift.async_maintenance = off
sift.test_create_format1 = off
sift.maintenance_wal_rate = 128"
node_start wa || bail "start failed"
sql wa "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE FUNCTION budgeted_step(regclass, int, int, OUT more boolean, OUT step_bytes bigint, OUT wal_bytes bigint)
	 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step'" >/dev/null || bail "setup failed"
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
