#!/usr/bin/env bash
# A server that cannot make the dynamic shared memory area of the row lock chunks (sift.test_dsm_fail = sift_rowlock_area, as when /dev/shm is full) does not fail the statement that fills a stripe:
# the row locks it cannot keep in shared memory go to the lock manager of PostgreSQL, both writers commit, and their rows are exact. The setup is that of tbl_lock_overflow.sh: two writers change 4,200
# rows of two tables each, more than the stripes take, and a gate (an advisory lock a test holds) makes the second one reach a full stripe while the first still holds its rows.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

out=
plan 4
node_init ls 84 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
deadlock_timeout = 200ms"
node_start ls || bail "start failed"
D=$(dir ls)
sql ls "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE a (k int PRIMARY KEY, v int) USING sift_table" \
	"CREATE TABLE b (k int PRIMARY KEY, v int) USING sift_table" \
	"INSERT INTO a SELECT g, 0 FROM generate_series(1, 12000) g" \
	"INSERT INTO b SELECT g, 0 FROM generate_series(1, 12000) g" >/dev/null || bail "setup failed"

bump() { echo "UPDATE $1 SET v = v + 1 WHERE k BETWEEN $2 AND $3"; }
at_gate() { [[ $(sql ls "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted") -ge 1 ]]; }
s1= s2=
cleanup_writers() {
	local fd=${SESS_FD[ho]:-} p
	if [[ -n $fd ]]; then
		exec {fd}>&- 2>/dev/null || true
		unset 'SESS_FD[ho]'
	fi
	for p in "${SESS_PID[ho]:-}" "${s1:-}" "${s2:-}"; do
		[[ -z $p ]] || kill "$p" 2>/dev/null || true
	done
	cleanup
	for p in "${SESS_PID[ho]:-}" "${s1:-}" "${s2:-}"; do
		[[ -z $p ]] || wait "$p" 2>/dev/null || true
	done
}
trap cleanup_writers EXIT
sess_open ls ho
sess_say ho "SELECT pg_advisory_lock(7001); \\echo locked"
wait_for "grep -q '^locked\$' $D/ho.out" 60 || bail "the holder did not take the gate"
SHORT="SET sift.test_dsm_fail = 'sift_rowlock_area'"
(fd=${SESS_FD[ho]}; exec {fd}>&-; sql ls "$SHORT" "BEGIN" "$(bump a 1 4200)" "$(bump b 1 4200)" "SELECT pg_advisory_lock(7001)" "COMMIT") >"$D/s1.out" 2>&1 &
s1=$!
wait_for at_gate 60 || bail "the first writer did not reach its gate"
(fd=${SESS_FD[ho]}; exec {fd}>&-; sql ls "$SHORT" "BEGIN" "$(bump a 6001 10200)" "$(bump b 6001 10200)" "COMMIT") >"$D/s2.out" 2>&1 &
s2=$!
second_done() { ! kill -0 "$s2" 2>/dev/null || [[ $(sql ls "SELECT count(*) FROM pg_locks WHERE locktype IN ('page', 'transactionid') AND NOT granted") -ge 1 ]]; }
wait_for second_done 60 || bail "the second writer neither finished nor waited"
sess_say ho "SELECT pg_advisory_unlock(7001); \\q"
sess_close ho
unset 'SESS_FD[ho]' 'SESS_PID[ho]'
wait "$s1"; r1=$?; s1=
wait "$s2"; r2=$?; s2=
check "the first writer commits" test "$r1" -eq 0 -a -z "$(grep ERROR "$D/s1.out")"
check "the second writer commits" test "$r2" -eq 0 -a -z "$(grep ERROR "$D/s2.out")"
check "no deadlock" test "$(grep -c 'deadlock detected' "$D/postgres.log")" -eq 0
check "both writers' rows are changed, nothing else" test "$(sql ls "SELECT (SELECT sum(v) FROM a) || ' ' || (SELECT sum(v) FROM b)")" == "8400 8400"
finish
