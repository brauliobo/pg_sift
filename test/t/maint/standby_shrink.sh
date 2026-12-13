#!/usr/bin/env bash
# A primary with a streaming standby gives the free tail of a sift_col index back to the file system, as a VACUUM of a heap does: the extents that a compaction released are cut once they
# are past the standby-safe horizon (sift.standby_conflicts = off: the horizon of the primary), the standby replays the lock and the truncation, and its queries read the index as the primary does.
# The VACUUMs that follow a delete of most rows compact the index at its end and quarantine what they replace; a later one finds the quarantine matured and cuts the free run behind the part.
# Under the default sift.standby_conflicts = on nothing is cut while the standby streams, so a VACUUM of an idle primary whose quarantine waits on the next xid writes no WAL for the index.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Keep the 90% delete and enough reusable blocks for tail relocation after compaction.
ROWS=$(knob SIFT_STANDBY_SHRINK_ROWS 400000 200000)
GRANULE_ROWS=$(knob SIFT_STANDBY_SHRINK_GRANULE_ROWS 8192 2048)
plan 5
node_init primary 2 "wal_level = replica
max_wal_senders = 4
wal_keep_size = 256MB
sift.test_create_format1 = off
sift.standby_conflicts = off
sift.test_limits = 'f2_granule_rows=$GRANULE_ROWS'
autovacuum = off"
node_start primary || bail "primary start failed"
sql primary "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_walinspect" "CREATE TABLE h (id int, a bigint, b int)" "INSERT INTO h SELECT g, g, g % 100 FROM generate_series(1, $ROWS) g" \
	"CREATE INDEX h_col ON h USING sift_col (id, a, b)" >/dev/null || bail "setup failed"
node_clone primary standby 3 "hot_standby_feedback = off
wal_receiver_status_interval = 1s"
node_start standby || bail "standby start failed"
catchup primary standby || bail "the standby did not catch up"
size() { sql primary "SELECT relation_blocks FROM sift.space('h_col')"; }
streams() { [[ $(sql primary "SELECT count(*) FROM pg_stat_replication WHERE state = 'streaming'") == 1 ]]; }
wait_for streams 30 || bail "the standby does not stream"

replay_wait() {
	local lsn
	lsn=$(sql primary "SELECT pg_current_wal_insert_lsn()") || bail "lsn"
	wait_for "[[ \$(sql primary \"SELECT bool_and(replay_lsn >= '$lsn') FROM pg_stat_replication\") == t ]]" 30 || bail "$1"
}

sql primary "DELETE FROM h WHERE id > $((ROWS / 10))" >/dev/null
peak=0
for _ in $(seq 6); do
	sql primary "VACUUM h" >/dev/null
	((peak = $(size) > peak ? $(size) : peak))
	[[ $(sql primary "SELECT last_shrink IS NOT NULL FROM sift.space('h_col')") == t ]] || replay_wait "standby replay feedback"
done
after=$(size)
cut=$(sql primary "SELECT last_shrink IS NOT NULL FROM sift.space('h_col')")
check "the VACUUM of a primary with a streaming standby cuts the free tail of the index (at most $peak blocks, $after after the cut)" test "$cut|$((after < peak))" == "t|1"
catchup primary standby || bail "the standby did not catch up after the cut"
check "the standby reads the cut index as the primary does" test "$(sql standby "SET enable_seqscan = off" "SELECT count(*), sum(a) FROM h WHERE id > 0")" == "$(sql primary "SET enable_seqscan = off" "SELECT count(*), sum(a) FROM h WHERE id > 0")"
check "sift.check finds nothing in the index" test "$(sql primary "SELECT count(*) FROM sift.check('h_col', true)")" == 0

# The horizon under sift.standby_conflicts is the sample of the primary's horizon at least SIFT_STANDBY_SAFE_LAG_SECS (60 s) old, one taken every 15 s: on an idle primary it reaches the
# next xid, which the quarantine of the compaction also waits on, a minute after the sample that follows the compaction.
conflicts() { sql primary "SET sift.standby_conflicts = on" "$@"; }
conflicts "CREATE TABLE g (id int, a bigint)" "INSERT INTO g SELECT g, g FROM generate_series(1, $ROWS) g" "CREATE INDEX g_col ON g USING sift_col (id, a)" \
	"DELETE FROM g WHERE id > $((ROWS / 10))" >/dev/null || bail "setup under standby conflicts"
for _ in 1 2 3; do conflicts "VACUUM g" >/dev/null || bail "vacuum under standby conflicts"; done
t0=$SECONDS
wait_for "((SECONDS - t0 >= 16))" 20
conflicts "VACUUM g" >/dev/null || bail "vacuum that samples the horizon"
t1=$SECONDS
wait_for "((SECONDS - t1 >= 62))" 75
conflicts "VACUUM g" >/dev/null || bail "vacuum at the lagged horizon"
replay_wait "compaction replay feedback"
conflicts "VACUUM g" >/dev/null || bail "vacuum that reclaims structural pages"
check "only the transaction quarantine holds blocks before the idle VACUUMs" test "$(sql primary \
	"SELECT pending_blocks > 0 FROM sift.space('g_col')" "SELECT struct_pending_blocks = 0 FROM sift.status('g_col')")" == $'t\nt'
l0=$(sql primary "SELECT pg_current_wal_insert_lsn()") || bail "lsn"
for _ in 1 2 3; do conflicts "VACUUM g" >/dev/null || bail "idle vacuum under standby conflicts"; done
l1=$(sql primary "SELECT pg_current_wal_insert_lsn()") || bail "lsn"
out=0
[[ $l1 == "$l0" ]] || out=$(sql primary "CHECKPOINT" "SELECT count(*) FROM pg_get_wal_block_info('$l0', '$l1') WHERE relfilenode = pg_relation_filenode('g_col')") || bail "wal blocks"
check "an idle VACUUM under sift.standby_conflicts = on with a streaming standby writes no WAL for the index (blocks: $out)" test "$out" == 0
