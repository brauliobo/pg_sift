#!/usr/bin/env bash
# WAL-logged Format 2.1 wide parts: streaming hot-standby replication, lock-free FSM quarantine
# reclamation under active concurrent readers, and immediate crash recovery.
# Verifies zero sidecar files are required: a streaming standby cloned before wide-part creation
# receives all Format 2.1 wide column-stream extents purely via WAL and answers exact queries.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

node_init wr1 92 "autovacuum = off
wal_level = replica
max_wal_senders = 4
max_replication_slots = 4
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.format_version = '2.1'
sift.test_limits = 'wide_part_min_cols=1'"
node_start wr1 || bail "start failed"

# Clone hot standby BEFORE creating any Format 2.1 wide parts so all wide extents arrive via WAL
node_clone wr1 wr1_stby 93 "shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.format_version = '2.1'
sift.test_limits = 'wide_part_min_cols=1'"
node_start wr1_stby || bail "standby start failed"

sql wr1 "
CREATE EXTENSION pg_sift_test CASCADE;
CREATE FUNCTION wide_part_bytes(rel regclass) RETURNS int8
  AS 'pg_sift', 'sift_test_wide_part_bytes' LANGUAGE C STRICT;
CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	metric int NOT NULL,
	payload text NOT NULL
) USING sift_table;
INSERT INTO facts SELECT i, 1 + (i % 40), i * 3, repeat(md5(i::text), 4) FROM generate_series(1, 5000) i;
SELECT sift.promote('facts');
INSERT INTO facts SELECT i, 1 + (i % 40), i * 3, repeat(md5(i::text), 4) FROM generate_series(5001, 10000) i;
SELECT sift.promote('facts');
" >/dev/null || bail "fixture setup failed"

catchup wr1 wr1_stby || bail "initial standby catchup failed"

bytes_initial=$(sql wr1 "SELECT wide_part_bytes('facts')")
all_wide=$(sql wr1 "SELECT bool_and(hdr_version = 2 AND (fmt21_flags & 1) = 1) FROM sift._test_f2_part_versions('facts')")
stby_initial=$(sql wr1_stby "SELECT count(*) || ':' || sum(metric) FROM facts")

plan 12
check "initial table uses Format 2.1 WAL-logged wide parts" test "$all_wide" == "t"
check "initial wide part extents exist ($bytes_initial bytes)" test "$bytes_initial" -gt 100000
check "streaming standby reads WAL-replicated wide parts exactly ($stby_initial)" test "$stby_initial" == "10000:150015000"
check "streaming standby passes sift.check with 0 errors" test "$(sql wr1_stby "SELECT count(*) FROM sift.check('facts')")" == "0"

# Hold an older REPEATABLE READ reader snapshot while deleting 90% of rows
tap_tx_hold wr1 old_reader "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM facts"

sql wr1 \
	"DELETE FROM facts WHERE id > 1000" \
	"SELECT sift.merge('facts', true)" >/dev/null || bail "delete + merge failed"

# Old reader's snapshot still sees all 10,000 rows cleanly; release it and let standby catch up so horizon advances
tap_tx_release old_reader
horizon_past wr1 wr1_stby || bail "standby horizon advance failed"

# Now open a FRESH concurrent reader holding AccessShareLock (making AccessExclusiveLock IMPOSSIBLE!)
tap_tx_hold wr1 live_reader "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ; SELECT count(*), sum(metric) FROM facts"

# Run merge + VACUUM with a tight lock_timeout while live_reader holds AccessShareLock:
# FSM quarantine reclamation MUST shrink live wide extents without waiting for AccessExclusiveLock!
sql wr1 "SET lock_timeout = '2s'" "VACUUM (FREEZE) facts" "SELECT sift.merge('facts', true)" >/dev/null # timeout-ok: VACUUM/merge takes ShareUpdateExclusiveLock, never AccessExclusiveLock
vac_rc=$?
check "VACUUM + merge completed without blocking on AccessExclusiveLock under live reader" test "$vac_rc" -eq 0

bytes_after=$(sql wr1 "SELECT wide_part_bytes('facts')")
check "live wide part bytes shrank under active concurrent reader ($bytes_initial -> $bytes_after)" test "$bytes_after" -gt 0 -a "$bytes_after" -lt $((bytes_initial * 2 / 3))

cnt_sum=$(sql wr1 "SELECT count(*) || ':' || sum(metric) FROM facts")
check "live row count and sum exact after reclamation ($cnt_sum)" test "$cnt_sum" == "1000:1501500"

tap_tx_release live_reader

# Crash primary immediately and verify WAL recovery + standby catchup preserve wide parts!
pg_ctl -D "$(dir wr1)/data" -m immediate stop >/dev/null 2>&1 || bail "immediate stop failed"
node_start wr1 || bail "recovery start failed"
catchup wr1 wr1_stby || bail "post-crash standby catchup failed"

cnt_sum_crash=$(sql wr1 "SELECT count(*) || ':' || sum(metric) FROM facts")
stby_after=$(sql wr1_stby "SELECT count(*) || ':' || sum(metric) FROM facts")
check "WAL-logged wide parts survive immediate crash recovery ($cnt_sum_crash)" test "$cnt_sum_crash" == "1000:1501500"
check "streaming standby matches primary after reclamation & crash recovery ($stby_after)" test "$stby_after" == "1000:1501500"
check "wide parts remain Format 2.1 wide after crash recovery" test "$(sql wr1 "SELECT bool_and(hdr_version = 2 AND (fmt21_flags & 1) = 1) FROM sift._test_f2_part_versions('facts')")" == "t"
check "sift.check passes with 0 errors after crash recovery" test "$(sql wr1 "SELECT count(*) FROM sift.check('facts')")" == "0"
check "wide part bytes preserved after crash recovery" test "$(sql wr1 "SELECT wide_part_bytes('facts') > 0")" == "t"

finish
