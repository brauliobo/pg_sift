#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

setup_workload() {
	sql "$1" <<'SQL'
CREATE EXTENSION pg_sift;
\ir test/common/sql/col/f2/cow_workload.sql
CALL pg_temp.cow_churn(2000, 1000, 0);
SELECT b.total_blocks, b.pending_blocks, b.meta_blocks, b.util_pct,
       a.total_blocks, a.pending_blocks, a.meta_blocks, a.util_pct, a.struct_pending_blocks,
       a.total_blocks <= b.total_blocks * 2 + 256,
       a.meta_blocks <= b.meta_blocks + 256
FROM pg_temp.cow_space a CROSS JOIN cow_before b;
SQL
}

workers() { sql "$1" "SELECT workers_max FROM sift.activity() WHERE kind = 'summary'"; }
blockers() { sql "$1" "SELECT blocked_by FROM sift.col_maintenance_status('cow_idx')"; }
dirty() { sql "$1" "SELECT dirty_rows FROM sift.status('cow_idx')"; }
pending() { sql "$1" "SELECT pending_blocks FROM sift.space('cow_idx')"; }
struct_pending() { sql "$1" "SELECT struct_pending_blocks FROM sift.status('cow_idx')"; }
index_format() { sql "$1" "SELECT major || '.' || minor FROM sift.index_format('cow_idx')"; }
lock_waits() { sql "$1" "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE '%cow_idx%'"; }
held() { sql "$1" "SELECT count(*) FROM pg_locks WHERE relation = 'cow_idx'::regclass AND mode = 'AccessExclusiveLock' AND granted"; }

plan 22
node_init zero 1 "shared_preload_libraries = ''
autovacuum = off
sift.format_version = '${SIFT_COW_FORMAT_VERSION:-2.1}'
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 0"
node_start zero || bail "start node with zero workers"
out=$(setup_workload zero) || bail "zero-worker workload failed"
diag "zero-worker baseline and final total_blocks|pending_blocks|meta_blocks|util_pct, then structural blocks and growth and metadata bounds: $out"
IFS='|' read -r _ _ _ _ _ _ _ _ struct_blocks growth_ok meta_ok <<<"$out"
check "zero-worker index uses Format ${SIFT_COW_FORMAT_VERSION:-2.1}" test "$(index_format zero)" = "${SIFT_COW_FORMAT_VERSION:-2.1}"
check "maintenance worker limit is zero" test "$(workers zero)" = 0
out=$(blockers zero) || bail "zero-worker maintenance status"
diag "zero-worker blocked_by=$out"
check "maintenance status names the zero worker cap" grep -qE 'max_maint_workers (is|=) 0([^0-9]|$)' <<<"$out"
check "index size stays bounded without workers" test "$growth_ok" = t
check "metadata stays bounded without workers" test "$meta_ok" = t
check "zero-worker structural queue stays bounded" test "$struct_blocks" -le 32
sql zero "VACUUM cow_rows" || bail "vacuum the zero-worker table"
check "zero-worker vacuum drains the structural queue" test "$(struct_pending zero)" = 0
check "zero-worker index passes sift.check" test "$(sql zero "SELECT count(*) FROM sift.check('cow_idx', true)")" = 0

node_init two 2 "shared_preload_libraries = '${SIFT_COW_PRELOAD-pg_sift}'
autovacuum = off
sift.format_version = '${SIFT_COW_FORMAT_VERSION:-2.1}'
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 500"
node_start two || bail "start node with two workers"
out=$(setup_workload two) || bail "two-worker workload failed"
diag "two-worker baseline and final total_blocks|pending_blocks|meta_blocks|util_pct, then structural blocks and growth and metadata bounds: $out"
IFS='|' read -r _ _ _ _ _ _ _ _ struct_blocks _ _ <<<"$out"
check "two-worker structural queue stays bounded" test "$struct_blocks" -le 32
check "two-worker index uses Format ${SIFT_COW_FORMAT_VERSION:-2.1}" test "$(index_format two)" = "${SIFT_COW_FORMAT_VERSION:-2.1}"
sess_open two hold
sess_say hold "BEGIN; ALTER INDEX cow_idx SET TABLESPACE pg_default;"
wait_for '[[ $(held two) == 1 ]]' 10 || bail "hold the index exclusively, as a tail shrink of a worker does"
index_format two >"$(dir two)/held_format" &
reader=$!
wait_for '! kill -0 $reader 2>/dev/null || [[ $(lock_waits two) == 1 ]]' 10 || bail "the format read neither ended nor waited"
sess_say hold "ROLLBACK;"
sess_close hold
wait "$reader"
check "the format of an index a worker holds exclusively is read once it lets go" test "$(cat "$(dir two)/held_format")" = "${SIFT_COW_FORMAT_VERSION:-2.1}"
check "maintenance workers are available" test "$(workers two)" -gt 0
out=$(blockers two) || bail "two-worker maintenance status"
diag "two-worker blocked_by=$out"
check "maintenance status has no blockers" test "$out" = '{}'
check "maintenance drains dirty rows and reclaims pending blocks" wait_for '[[ $(dirty two) == 0 && $(pending two) -le 64 && $(struct_pending two) == 0 ]]' 30
check "maintenance drains dirty rows" test "$(dirty two)" = 0
check "maintenance leaves at most 64 pending blocks" test "$(pending two)" -le 64
check "maintenance drains the structural queue" test "$(struct_pending two)" = 0
diag "two-worker settled dirty_rows=$(dirty two) pending_blocks=$(pending two) struct_pending_blocks=$(struct_pending two)"
check "two-worker index passes sift.check" test "$(sql two "SELECT count(*) FROM sift.check('cow_idx', true)")" = 0
sql two <<'SQL' >/dev/null || bail "prepare a quiet index"
SET sift.async_maintenance = off;
CREATE TABLE quiet_rows (id int PRIMARY KEY);
INSERT INTO quiet_rows SELECT g FROM generate_series(1, 4096) g;
CREATE INDEX quiet_idx ON quiet_rows USING sift_col (id) WITH (track_changes = 'id');
VACUUM (FREEZE, ANALYZE) quiet_rows;
SQL
quiet_last() { sql two "SELECT last_ok FROM sift.worker_history('quiet_idx')"; }
quiet_dirty() { sql two "SELECT dirty_rows FROM sift.status('quiet_idx')"; }
baseline=$(quiet_last) || bail "read the quiet index baseline"
sql two "DELETE FROM quiet_rows WHERE id = 1" || bail "delete a single row"
check "one delete wakes a worker and the short chain drains" wait_for '[[ $(quiet_last) != "$baseline" && $(quiet_dirty) == 0 ]]' 30

node_init capped 3 "shared_preload_libraries = ''
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
max_worker_processes = 1"
node_start capped || bail "start node with no spare worker processes"
out=$(sql capped "CREATE EXTENSION pg_sift; CREATE TABLE capped_rows (id int); SET client_min_messages = notice; CREATE INDEX cow_idx ON capped_rows USING sift_col (id)" 2>&1) || bail "create index with no spare slots"
check "the index build names the PostgreSQL worker limit" grep -qF "max_worker_processes = 1 leaves 0 maintenance worker slots" <<<"$out"
check "activity reports no slots with a nonzero sift worker cap" test "$(workers capped)" = 0
check "maintenance status names the same PostgreSQL worker limit" grep -qF "max_worker_processes = 1 leaves 0 maintenance worker slots" <<<"$(blockers capped)"
finish
