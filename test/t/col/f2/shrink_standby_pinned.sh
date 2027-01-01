#!/usr/bin/env bash
# A cut of the end of a sift_col file whose free blocks wait in the quarantine for a standby (hot_standby_feedback holds the horizon, sift.standby_conflicts = off) is not tried: the
# AccessExclusiveLock it would take frees nothing, as the cut under the lock reclaims only what the standby is past. A reader's lock on the index would make every such try count as
# blocked; none is counted while the standby pins the blocks, and the cut runs once the standby lets them go.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# The quick fixture frees a tail past SIFT_TAIL_SHRINK_MIN_BLOCKS once the meta pool takes its share of the reclaimed blocks
ROWS=$(knob SIFT_SHRINK_PINNED_ROWS 300000 200000)
GRANULE_ROWS=$(knob SIFT_SHRINK_PINNED_GRANULE_ROWS 8192 2048)
plan 7
node_init primary 2 "wal_level = replica
max_wal_senders = 4
wal_keep_size = 256MB
autovacuum = off
sift.test_create_format1 = off
sift.standby_conflicts = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=$GRANULE_ROWS'"
node_start primary || bail "primary start failed"
sql primary "CREATE EXTENSION pg_sift_test CASCADE" "CREATE TABLE sh (id int, v int)" "INSERT INTO sh SELECT g, g FROM generate_series(1, $ROWS) g" \
	"CREATE INDEX sh_ix ON sh USING sift_col (id, v)" >/dev/null || bail "setup failed"
node_clone primary standby 3 "hot_standby_feedback = on
wal_receiver_status_interval = 1s"
node_start standby || bail "standby start failed"
catchup primary standby || bail "the standby did not catch up"

S=$(dir standby)
sess_open standby snap
sess_say snap "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM sh; \\echo held"
wait_for "grep -q '^held$' '$S/snap.out'" 30 || bail "the standby snapshot was not taken"
feedback_xmin() { sql primary "SELECT coalesce(xmin::text, 'none') FROM pg_replication_slots WHERE slot_name = 'standby'"; }
pinned() { [[ $(feedback_xmin) != none ]]; }
wait_for pinned 30 || bail "the standby does not hold the horizon"

sql primary "DELETE FROM sh WHERE id > 1000" >/dev/null || bail "delete"
for _ in 1 2 3; do sql primary "VACUUM sh" >/dev/null || bail "vacuum"; done
sql primary "SELECT sift._test_f2_tail_relocate('sh_ix')" >/dev/null || bail "tail relocation failed"
out=$(sql primary "SELECT quarantine_blocks >= 4 FROM sift_internal.shrink_detail('sh_ix')" \
    "SELECT last_shrink IS NULL FROM sift.space('sh_ix')")
check "compaction leaves blocks quarantined and the file uncut while feedback pins the snapshot" test "$out" == $'t\nt'

P=$(dir primary)
sess_open primary rd
sess_say rd "BEGIN; SET enable_seqscan = off; SELECT count(*) FROM sh WHERE id < 0; \\echo held"
wait_for "grep -q '^held$' '$P/rd.out'" 30 || bail "the reader did not take its lock"
out=$(sql primary "SELECT lock_skipped, blocks_truncated FROM sift._test_f2_tail_shrink('sh_ix')")
check "the cut whose free blocks the standby pins does not try the lock a reader holds" test "$out" == "f|0"
sess_say rd "COMMIT;"
sess_close rd

catchup primary standby || bail "the standby did not replay compaction"
sess_say snap "SELECT 'visible=' || count(*) FROM sh; COMMIT;"
sess_close snap
check "the held snapshot still reads every original row after replay" grep -qx "visible=$ROWS" "$S/snap.out"
sql standby "ALTER SYSTEM SET hot_standby_feedback = off" "SELECT pg_reload_conf()" >/dev/null
released() { [[ $(feedback_xmin) == none ]]; }
wait_for released 30 || bail "the standby still holds the horizon"
shrunk() { [[ $(sql primary "SELECT last_shrink IS NOT NULL FROM sift.space('sh_ix')") == t ]]; }
for _ in $(seq 6); do shrunk && break; sql primary "VACUUM sh" >/dev/null || bail "vacuum"; done
out=$(shrunk && echo t)
check "once the standby lets the blocks go, the cut runs" test "$out" == t
catchup primary standby || bail "the standby did not catch up after the cut"
check "the standby reads the cut index as the primary does" test "$(sql standby "SET enable_seqscan = off" "SELECT count(*), sum(v) FROM sh WHERE id > 0")" == "$(sql primary "SET enable_seqscan = off" "SELECT count(*), sum(v) FROM sh WHERE id > 0")"
check "under standby_conflicts=on with zero replay lag, tail_shrink truncates the free tail safely" \
	test "$(sql primary "SELECT sift._test_f2_extend_file('sh_ix', (SELECT relation_blocks + 32 FROM sift.space('sh_ix')))" >/dev/null && \
		sql primary "SET sift.standby_conflicts = on" "SELECT lock_skipped = false AND blocks_truncated >= 32 AND file_blocks = high_water FROM sift._test_f2_tail_shrink('sh_ix')")" == t
catchup primary standby || bail "the standby did not catch up after standby_conflicts=on cut"
check "primary matches heap via EXCEPT ALL and passes sift.check" \
	test "$(sql primary \
		"CREATE TEMP TABLE hp AS SELECT id, v FROM sh" \
		"SET enable_seqscan = off" \
		"WITH idx AS MATERIALIZED (SELECT id, v FROM sh WHERE id > 0)
		 SELECT NOT EXISTS ((TABLE idx EXCEPT ALL TABLE hp) UNION ALL (TABLE hp EXCEPT ALL TABLE idx))
		    AND NOT EXISTS (SELECT FROM sift.check('sh_ix', true))")" = t
finish
