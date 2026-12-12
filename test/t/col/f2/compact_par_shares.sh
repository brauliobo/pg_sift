#!/usr/bin/env bash
# tap: pooled
# The shares of a VACUUM (PARALLEL 2) of a sift_col index. A partition whose rows lie on both sides of the hot cut, compacted under a tight maintenance_work_mem, writes a part of each side
# for every granule of a share: the slot of the share holds them all, and the VACUUM succeeds. When the leader and a worker both fail (both cancelled while they wait at the gate after a share,
# sift.test_phase_gate), the leader waits out the second error too and gives back the parts of the shares that were done: no block is left that nothing names. A leader cancelled alone
# stops its workers where they wait instead of waiting for them to pass the gate.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

done_testing
node_init cs 3 "autovacuum = off
sift.async_maintenance = off
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_maintenance_workers = 2"
node_start cs || bail "start failed"
sql cs "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"

problems() { sql cs "SELECT count(*) FROM sift.check('$1')"; }

sql cs "SET sift.test_create_format1 = off" "CREATE TABLE ev (id int8, ts timestamptz NOT NULL, pad text)" \
	"INSERT INTO ev SELECT i, CASE WHEN i % 2 = 0 THEN now() - interval '400 days' ELSE now() END, repeat(md5(i::text) || md5(i || 'b') || md5(i || 'c') || md5(i || 'd'), 16)
		FROM generate_series(1, 102400) i" \
	"CREATE INDEX ev_col ON ev USING sift_col (id, ts, pad)" "DELETE FROM ev WHERE id % 5 = 0" >/dev/null 2>&1 || bail "the hot and cold load failed"
out=$(sql cs "LOAD 'pg_sift'" "SET maintenance_work_mem = '32MB'" "VACUUM (PARALLEL 2) ev" 2>&1)
check "the VACUUM (PARALLEL 2) of a partition cut at the hot cut succeeds" test -z "$out"
check "the index is clean and holds the rows of the heap" test "$(sql cs "SELECT count(*) FROM sift.check('ev_col', true)")" = 0

# Four input granules of one part, each wider than a participant's writer budget.
sql cs "SET max_parallel_maintenance_workers = 0" "SET maintenance_work_mem = '512MB'" \
	"CREATE TABLE tw (a bigint, b text)" \
	"INSERT INTO tw SELECT g, (SELECT string_agg(md5((g * 40 + j)::text), '') FROM generate_series(1, 40) j)
		FROM generate_series(1, 25000) g" \
	"CREATE INDEX tw_col ON tw USING sift_col (a, b)" "DELETE FROM tw WHERE a % 5 = 0" >/dev/null || bail "the wide load failed"
out=$(sql cs "LOAD 'pg_sift'" "SET maintenance_work_mem = '4MB'" "VACUUM (PARALLEL 2) tw" 2>&1) || bail "the wide VACUUM failed: $out"
check "wide rows survive parallel compaction" test "$(sql cs "SELECT count(*) || '/' || sum(a) FROM tw")" = 20000/250000000
check "the wide index agrees with the heap" test "$(sql cs "SELECT count(*) FROM sift.check('tw_col', true)")" = 0

D=$(dir cs)
G=4300
waiting() {
	sql cs "SELECT count(*) FROM pg_stat_activity WHERE query = 'VACUUM (PARALLEL 2) $1' AND wait_event_type = 'Lock' AND wait_event = 'advisory' AND $2"
}

# Cancel the selected participants after their first share, then inspect the allocator before another VACUUM can reclaim anything.
cancelled() {
	local tbl=$1 targets=$2 count=$3
	sql cs "SET sift.test_create_format1 = off" "CREATE TABLE $tbl (id int8, a int8, pad text)" "INSERT INTO $tbl SELECT g, g, repeat('z', 40) FROM generate_series(1, 100000) g" \
		"CREATE INDEX ${tbl}_col ON $tbl USING sift_col (id, a, pad)" "DELETE FROM $tbl WHERE id % 5 <> 0" >/dev/null || bail "the load of $tbl failed"
	sess_open cs gate
	sess_say gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_COMPACT_PAR_SHARE)))); \\echo @@held"
	wait_for "grep -q '@@held' '$D/gate.out'" 30 || bail "the gate was not taken"
	(sql cs "LOAD 'pg_sift'" "SET sift.test_phase_gate = $G" "VACUUM (PARALLEL 2) $tbl" >"$D/$tbl.vac.out" 2>&1) &
	local vac=$!
	wait_for '[[ $(waiting "$tbl" true) == 2 ]]' 60 || bail "the participants of $tbl did not reach the gate"
	# A cancelled leader stops its workers at once: the workers are cancelled first.
	[[ $(sql cs "SELECT count(*) FILTER (WHERE pg_cancel_backend(pid)) FROM (SELECT pid FROM pg_stat_activity
		WHERE query = 'VACUUM (PARALLEL 2) $tbl' AND wait_event_type = 'Lock' AND wait_event = 'advisory' AND $targets ORDER BY backend_type = 'client backend') p") == "$count" ]] ||
		bail "could not cancel $count participants of $tbl"
	wait_for '[[ $(waiting "$tbl" "$targets") == 0 ]]' 60 || bail "the cancelled participants of $tbl did not leave the gate"
	wait_for "! kill -0 $vac 2>/dev/null" 30
	check "$tbl: the cancelled leader stops its workers and returns while the gate is still held" test "$(kill -0 "$vac" 2>/dev/null || echo ended)" = ended
	sess_say gate "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_COMPACT_PAR_SHARE))));"
	sess_close gate
	if wait "$vac"; then bail "the VACUUM of $tbl succeeded after cancellation"; fi
	grep -q 'canceling statement due to user request' "$D/$tbl.vac.out" || bail "the VACUUM of $tbl was not cancelled: $(cat "$D/$tbl.vac.out")"
	out=$(sql cs "SELECT sift._test_f2_sweep('${tbl}_col')") || bail "the orphan sweep of $tbl failed"
	check "$tbl: the cancelled VACUUM left no orphan blocks" test "$out" = 0
}
two_failures() {
	sql cs "CREATE EXTENSION pg_sift_test" >/dev/null || bail "the test extension failed"
	check "wide compaction left no orphan blocks" test "$(sql cs "SELECT sift._test_f2_sweep('tw_col')")" = 0
	cancelled t1 "backend_type = 'client backend'" 1
	cancelled t2 true 2
	check "the index is clean" test "$(problems t2_col)" = 0
	out=$(sql cs "LOAD 'pg_sift'" "VACUUM (PARALLEL 2) t2" 2>&1)
	check "the next VACUUM (PARALLEL 2) succeeds" test -z "$out"
	check "its rows are those of the DELETE" test "$(sql cs "SELECT count(*) FROM t2 WHERE a >= 0")" = 20000
}
if [[ $(sql cs "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_phase_gate'") == 1 ]]; then
	two_failures
else
	skip 6 "the release library has no gate"
fi
finish
