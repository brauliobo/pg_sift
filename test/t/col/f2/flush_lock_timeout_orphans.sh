#!/usr/bin/env bash
# A flush writes the part of a partition with no lock and takes the lock of the partition only to commit it. A writer that fails while it waits for that lock (a lock_timeout, a cancel)
# leaves the extents of its part allocated and named by nothing: the index is noted for a sweep, so sift.check does not report them as a leak (an index corrupted) and the next VACUUM gives
# them back. The other writer holds the lock of the partition at the commit of its manifest (sift.test_phase_gate, gate SIFT_F2_GATE_MANIFEST = 10).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

G=7900
plan 4
node_init fo 64 "autovacuum = off
sift.maintenance_naptime = 60000
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start fo || bail "start failed"
D=$(dir fo)
sql fo "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE t (k int, v int) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX t_col ON t USING sift_col (k, v)" \
	"INSERT INTO t SELECT g, g FROM generate_series(1, 6000) g" "VACUUM t" >/dev/null || bail "setup failed"
waiting() { sql fo "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'gated' AND wait_event_type = 'Lock' AND wait_event = 'advisory'"; }
checked() { out=$(sql fo "SELECT count(*) FROM sift.check('t_col'::regclass)" 2>&1); test "$out" == 0; }

rm -f "$D/H.in"; mkfifo "$D/H.in"
psql -X -At -q -h "$D/sock" -p "$(port fo)" -U postgres -d postgres <"$D/H.in" >"$D/H.out" 2>&1 &
exec {H}>"$D/H.in"
echo "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_MANIFEST))));" >&"$H"
echo '\echo @@held' >&"$H"
wait_for "grep -q '@@held' '$D/H.out'" 30 || bail "the gate was not taken"
sql fo "SET application_name = 'gated'" "SET sift.test_phase_gate = $G" "INSERT INTO t SELECT g, g FROM generate_series(6001, 12000) g" >"$D/gated.out" 2>&1 &
GATED=$!
wait_for "[[ \$(waiting) == 1 ]]" 60 || bail "the gated flush did not wait at the commit of its manifest"
out=$(sql fo "SET lock_timeout = '300ms'" "INSERT INTO t SELECT g, g FROM generate_series(12001, 18000) g" 2>&1) # timeout-ok: the gated flush holds the lock of the partition until the gate opens, so the wait can only end by the timeout
check "the other flush fails waiting for the lock of the partition" grep -q 'lock timeout' <<<"$out"
echo "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_MANIFEST))));" >&"$H"
wait "$GATED"
check "the gated flush commits" test $? == 0
exec {H}>&-
wait
check "sift.check reports no leak" checked
sql fo "VACUUM t" >/dev/null
check "sift.check reports no leak once VACUUM swept the extents" checked
finish
