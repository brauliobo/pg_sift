#!/usr/bin/env bash
# tap: pooled
# Online SIFT_MK_TRACK_SEAL respects active writer/snapshot horizon before sealing DELETES_HEARD,
# seals automatically without manual VACUUM once older snapshots clear, and reports dirty_granules.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 8
[[ -n ${SIFT_TESTING:-} ]] || { skip 8 "needs pg_sift_test"; finish; }

node_init ts 1 "autovacuum = off
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.test_create_format1 = off"
node_start ts || bail "start failed"

sql ts "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int, event_date date, val int) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, (i % 64) + 1, date '2025-01-01' + (i % 30), i FROM generate_series(1, 20000) i" \
	"VACUUM (FREEZE) facts" >/dev/null || bail "setup failed"

# Build sealed index, then disable tracking and delete >10% of rows before opening the held snapshot.
sql ts "CREATE INDEX facts_idx ON facts USING sift_col (entity_id, event_date, val) WITH (track_changes = 'ctid')" >/dev/null || bail "create index failed"
check "initial tracked index starts heap_free" \
	test "$(sql ts "SELECT heap_free FROM sift.col_tracking('facts_idx')")" = "t"

sql ts "ALTER INDEX facts_idx SET (track_changes = 'off')" \
	"DELETE FROM facts WHERE id % 8 = 0" >/dev/null || bail "off/delete failed"

# Open a repeatable-read snapshot BEFORE ALTER INDEX re-arms triggers (ShareRowExclusiveLock does not conflict with AccessShareLock).
sess_open ts holder
sess_say holder "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM facts WHERE entity_id = 1; SELECT 'holder_ready';"
wait_for "grep -qx holder_ready $(dir ts)/holder.out" 30 || bail "holder snapshot not ready"

sql ts "ALTER INDEX facts_idx SET (track_changes = 'ctid')" >/dev/null || bail "alter re-arm failed"

# Trigger SIFT_MK_TRACK_SEAL explicitly while holder snapshot is still active; MVCC check must prevent premature sealing.
sql ts "SELECT sift._test_maint_enqueue('facts_idx', 9)" >/dev/null || bail "enqueue track_seal failed"
sleep 0.25
check "SIFT_MK_TRACK_SEAL does not seal while older snapshot is open" \
	test "$(sql ts "SELECT heap_free FROM sift.col_tracking('facts_idx')")" = "f"

# Release older snapshot: SIFT_MK_TRACK_SEAL must automatically probe pre-trigger deletes and seal online without VACUUM.
sess_say holder "COMMIT;"
sess_close holder

wait_for "[[ \$(sql ts \"SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_idx')\") == t ]]" 30
check "SIFT_MK_TRACK_SEAL sealed online once older snapshot cleared" \
	test "$(sql ts "SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_idx')")" = "t"

CUR_HEAP=$(sql ts "SET enable_seqscan = on; SET enable_indexscan = off; SET enable_bitmapscan = off; SELECT count(*) || '|' || sum(val) FROM facts WHERE entity_id >= 1")
CUR_IDX=$(sql ts "SET enable_seqscan = off; SET enable_indexscan = off; SET enable_bitmapscan = on; SELECT count(*) || '|' || sum(val) FROM facts WHERE entity_id >= 1")
check "heap-free scan after online seal matches heap ($CUR_IDX == $CUR_HEAP)" \
	test "$CUR_IDX" = "$CUR_HEAP"

# Concurrent CIC also seals online without manual VACUUM.
sql ts "CREATE INDEX CONCURRENTLY facts_cic_idx ON facts USING sift_col (entity_id, event_date, val) WITH (track_changes = 'ctid')" >/dev/null || bail "cic failed"
wait_for "[[ \$(sql ts \"SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_cic_idx')\") == t ]]" 30
check "CIC index seals DELETES_HEARD online via SIFT_MK_TRACK_SEAL" \
	test "$(sql ts "SELECT triggers AND complete AND heap_free FROM sift.col_tracking('facts_cic_idx')")" = "t"

# Check dirty_granules reflects dirty rows and clears after full maintenance.
# Disable async maintenance so a background worker cannot drain/compact the DML before check 7.
sql ts "ALTER SYSTEM SET sift.async_maintenance = off" "SELECT pg_reload_conf()" \
	"VACUUM facts" "SELECT sift.merge('facts_idx', true)" >/dev/null || bail "clean failed"
check "dirty_granules is 0 on clean F2 index" \
	test "$(sql ts "SELECT dirty_granules FROM sift.status('facts_idx')")" = "0"

sql ts "INSERT INTO facts SELECT 30000 + i, (i % 16) + 1, date '2025-01-15', i FROM generate_series(1, 25) i" \
	"DELETE FROM facts WHERE id % 7 = 0" >/dev/null || bail "dirty dml failed"
check "dirty_granules > 0 with active L0/delete mutations" \
	test "$(sql ts "SELECT dirty_granules > 0 FROM sift.status('facts_idx')")" = "t"

sql ts "VACUUM facts" "SELECT sift.merge('facts_idx', true)" >/dev/null || bail "reclean failed"
check "dirty_granules returns to 0 after maintenance" \
	test "$(sql ts "SELECT dirty_granules FROM sift.status('facts_idx')")" = "0"

finish
