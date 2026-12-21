#!/usr/bin/env bash
# A receive-only physical replication sender (pg_receivewal: replay_lsn IS NULL, write/flush advancing)
# must not be treated as a live standby: tail_policy stays allowed, reclaim_blocker does not stick on
# safety_window, shrink_blocked_by is not standby, and quarantine blocks become reusable.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4

node_init primary 2 "wal_level = replica
max_wal_senders = 4
wal_keep_size = 256MB
autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.standby_conflicts = on
sift.async_maintenance = on
sift.maintenance_naptime = 200
sift.test_limits = 'f2_granule_rows=512'"
node_start primary || bail "primary start failed"

sql primary "CREATE EXTENSION pg_sift" \
	"CREATE TABLE facts (id int, grp int, val int)" \
	"INSERT INTO facts SELECT g, g % 16, g % 100 FROM generate_series(1, 20000) g" \
	"CREATE INDEX facts_ix ON facts USING sift_col (id, grp, val)" >/dev/null || bail "setup failed"

P=$(dir primary)
PORT=$(port primary)
mkdir -p "$P/wal_recv"
RECV_PID=""
cleanup_recv() {
	if [[ -n $RECV_PID ]]; then
		kill "$RECV_PID" 2>/dev/null || true
		wait "$RECV_PID" 2>/dev/null || true
	fi
}
trap cleanup_recv EXIT

pg_receivewal -h "$P/sock" -p "$PORT" -U postgres -D "$P/wal_recv" --no-loop --no-password >"$P/pg_receivewal.log" 2>&1 &
RECV_PID=$!

recv_streaming() {
	[[ $(sql primary "SELECT count(*) FROM pg_stat_replication WHERE state = 'streaming' AND replay_lsn IS NULL AND write_lsn IS NOT NULL") == 1 ]]
}
wait_for recv_streaming 30 || bail "pg_receivewal did not start streaming with replay_lsn IS NULL"

out=$(sql primary "SELECT tail_policy FROM sift_internal.shrink_detail('facts_ix')")
check "with receive-only sender and standby_conflicts=on: tail_policy is allowed" test "$out" == "allowed"

sql primary "DELETE FROM facts WHERE id BETWEEN 1 AND 8000" \
	"SELECT pg_current_xact_id()" \
	"VACUUM facts" >/dev/null || bail "churn delete+vacuum failed"

quarantine_drained() {
	sql primary "SELECT pg_current_xact_id()" "VACUUM facts" >/dev/null || return 1
	[[ $(sql primary "SELECT quarantine_blocks = 0 AND reclaim_blocker = 'none' FROM sift_internal.shrink_detail('facts_ix')") == t ]]
}
out=$(sql primary "SELECT reclaim_blocker, coalesce(shrink_blocked_by, '') FROM sift_internal.shrink_detail('facts_ix'), sift.space('facts_ix')")
check "receive-only sender does not hold safety_window or standby shrink blocker" \
	bash -c '[[ "$1" != safety_window\|* && "$1" != *\|standby ]]' _ "$out"

check "quarantine blocks drain and become reusable under receive-only sender" \
	wait_for quarantine_drained 30

cleanup_recv
RECV_PID=""
check "pg_receivewal stopped cleanly" \
	wait_for "[[ \$(sql primary \"SELECT count(*) FROM pg_stat_replication\") == 0 ]]" 30

finish
