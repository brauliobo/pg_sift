#!/usr/bin/env bash
# A parallel scan of a hot standby lists the micro-slab of a partition as a part, and each worker reads the slab again to make that part. Replay appends to the slab meanwhile: the
# workers are held before they read it (sift.test_phase_gate, gate 21 of col/f2/slab_view.c) while the primary appends rows of later transactions and the standby replays them. The slab
# is a directory of shards, read shard by shard and newest page first, so the appended pages come before the rows the leader listed. Every process keeps the rows the snapshot of the
# statement sees, so the scan answers what it saw when it started: no row of the slab is lost or read twice.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 8

p=psl_primary
s=psl_standby
G=7700
F2="SET sift.test_create_format1 = off"
node_init "$p" 4 "wal_level = replica
max_wal_senders = 4
autovacuum = off
sift.async_maintenance = off"
node_start "$p" || bail "primary start failed"
if [[ $(sql "$p" "LOAD 'pg_sift'" "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_phase_gate'") != 1 ]]; then
	skip 8 "the release library has no test phase gate"
	finish
	exit 0
fi
# batches FIRST LAST N: the batches FIRST to LAST of 10 rows each, one transaction each, n = N, all from one session: a writer appends to the shard of its process slot
batches() {
	local b
	for b in $(seq "$1" "$2"); do sess_say w "INSERT INTO t SELECT i, $3, i FROM generate_series($((b * 10 + 1)), $((b * 10 + 10))) i;"; done
	sess_say w "\\echo done $2"
	wait_for "grep -q '^done $2\$' '$(dir "$p")/w.out'" 60
}
sql "$p" "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "$F2" \
	"CREATE FUNCTION l0_hot_dirs(regclass) RETURNS int4 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_l0_hot_dirs'" "CREATE TABLE t (id int, n int, v int) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO t SELECT -i, 0, 0 FROM generate_series(1, 5000) i" >/dev/null || bail "setup failed"
[[ $(sql "$p" "SELECT sift._test_f2_l0_hot_promote('t', false)") == t ]] || bail "the slab is not a directory of shards"
node_clone "$p" "$s" 5 "hot_standby_feedback = on
max_worker_processes = 8
max_parallel_workers = 4"
node_start "$s" || bail "standby start failed"
sess_open "$p" w
batches 1 20 'i % 7' || bail "slab batches failed"
check "the standby catches up" catchup "$p" "$s"
[[ $(sql "$p" "SELECT l0_hot_dirs('t')") == 1 ]] || bail "the slab is no longer a directory of shards"

Q="SELECT count(*) || '|' || sum(n) || '|' || sum(v) FROM t"
PAR="SET sift.enable_agg = off|SET parallel_setup_cost = 0|SET parallel_tuple_cost = 0|SET min_parallel_table_scan_size = 0|SET max_parallel_workers_per_gather = 2|SET parallel_leader_participation = off"
before=$(sql "$s" "$Q")
IFS='|' read -ra par <<<"$PAR"
out=$(sql "$s" "${par[@]}" "EXPLAIN (COSTS OFF) $Q")
check "the scan of the standby is parallel" grep -q 'Workers Planned' <<<"$out"

D=$(dir "$s")
sess_open "$s" gate
sess_say gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_SLAB_REREAD)))); \\echo held"
wait_for "grep -q '^held\$' '$D/gate.out'" 30 || bail "gate lock failed"
(sql "$s" "${par[@]}" "SET sift.test_phase_gate = $G" "$Q" >"$D/scan.out" 2>&1; echo $? >"$D/scan.rc") &
SPID=$!
wait_for "[[ \$(sql $s \"SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'parallel worker' AND wait_event = 'advisory'\") -ge 1 ]]" 30 || bail "no worker reached the gate"
batches 100 399 1000 || bail "append failed"
check "the standby replays the appends while the workers wait" catchup "$p" "$s"
sess_say gate "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_SLAB_REREAD)))); \\echo released"
wait_for "grep -q '^released\$' '$D/gate.out'" 30 || bail "gate unlock failed"
wait "$SPID" || true
sess_close gate
sess_close w

out=$(cat "$D/scan.out")
check "the parallel scan answers what its snapshot saw ($before)" test "$(cat "$D/scan.rc")|$out" == "0|$before"
out=$(sql "$s" "${par[@]}" "$Q")
check "a new parallel scan sees the appended rows" test "$out" == "$(sql "$p" "$Q")"

sql "$s" "ALTER SYSTEM SET hot_standby_feedback = off" "ALTER SYSTEM SET max_standby_streaming_delay = 0" "SELECT pg_reload_conf()" >/dev/null
standby_setting "$s" hot_standby_feedback off || bail "disable feedback"
wait_for "[[ \$(sql $p 'SELECT count(*) FROM pg_stat_replication WHERE backend_xmin IS NOT NULL') == 0 ]]" 30 || bail "feedback still pins the heap"
sql "$p" "$F2" "CREATE TABLE h (id int, v int)" "CREATE INDEX h_col ON h USING sift_col (id, v)" \
	"INSERT INTO h VALUES (1, 10), (2, 20)" || bail "create heap references"
catchup "$p" "$s" || bail "replay heap references"
sess_open "$s" reader
sess_say reader "BEGIN ISOLATION LEVEL REPEATABLE READ; SET sift.agg_force = on; SELECT sum(v) FROM h;"
wait_for "grep -q '^30$' '$D/reader.out'" 30 || bail "read heap references"
out=$(sql "$p" "DELETE FROM h WHERE id = 1" "SELECT sift._test_f2_slab_flush('h_col', 1, NULL)")
check "the primary flushes the slab after the delete" test "$out" == t
catchup "$p" "$s" || bail "replay the slab flush"
sess_say reader "SELECT sum(v) FROM h;"
sess_close reader
out=$(tail -n +2 "$D/reader.out")
check "the old snapshot keeps the deleted row or conflicts with recovery ($out)" grep -Eq '^30$|conflict with recovery' <<<"$out"
check "a new snapshot sees only the surviving row" test "$(sql "$s" "SET sift.agg_force = on" "SELECT sum(v) FROM h")" == 20
finish
