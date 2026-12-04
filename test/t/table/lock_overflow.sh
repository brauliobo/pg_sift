#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# The row locks of a sift_table past the 256 stripes of 64 entries of shared memory: writers on disjoint rows hold more entries than the stripes take, the entries of a full stripe go to chunks of
# dynamic shared memory (sift._test_rowlock_stats), and no writer holds the relation to wait for another. Two writers in one transaction each hold 8,400 rows of two tables (16,800 entries, more than
# the stripes hold) and a gate (an advisory lock a test holds) makes the second one reach a full stripe while the first still has rows to lock: a writer that holds the relation for it waits for the
# intention lock of the other, and the two are a deadlock. Then the rows are exact (a row held is skipped by SKIP LOCKED, NOWAIT refuses it), and the chunks are given back when the transaction
# commits, rolls back to a savepoint, rolls back, prepares, and when its backend exits.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 21
node_init lo 50 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_prepared_transactions = 8
deadlock_timeout = 200ms"
node_start lo || bail "start failed"
D=$(dir lo)
sql lo "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE a (k int PRIMARY KEY, v int) USING sift_table" \
	"CREATE TABLE b (k int PRIMARY KEY, v int) USING sift_table" \
	"CREATE TABLE c (k int PRIMARY KEY, v int) USING sift_table" \
	"INSERT INTO a SELECT g, 0 FROM generate_series(1, 12000) g" \
	"INSERT INTO b SELECT g, 0 FROM generate_series(1, 12000) g" \
	"INSERT INTO c SELECT g, 0 FROM generate_series(1, 12000) g" \
	"CREATE FUNCTION lwlock_waits(samples int) RETURNS numeric LANGUAGE plpgsql AS \$\$
DECLARE waiting int := 0; seen int := 0; w int; n int;
BEGIN
	FOR i IN 1 .. samples LOOP
		PERFORM pg_stat_clear_snapshot();
		SELECT count(*) FILTER (WHERE wait_event_type = 'LWLock'), count(*) INTO w, n FROM pg_stat_activity WHERE application_name = 'pgbench';
		waiting := waiting + w;
		seen := seen + n;
		PERFORM pg_sleep(0.05);
	END LOOP;
	RETURN round(100.0 * waiting / greatest(seen, 1), 1);
END \$\$" >/dev/null || bail "setup failed"

stats() { sql lo "SELECT $1 FROM sift._test_rowlock_stats()"; }
sums() { sql lo "SELECT (SELECT sum(v) FROM a) || ' ' || (SELECT sum(v) FROM b) || ' ' || (SELECT sum(v) FROM c)"; }
skipped() { sql lo "SELECT count(*) FROM (SELECT 1 FROM $1 FOR UPDATE SKIP LOCKED) s"; }
bump() { echo "UPDATE $1 SET v = v + 1 WHERE k BETWEEN $2 AND $3"; }
at_gate() { [[ $(sql lo "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted") -ge 1 ]]; }
start_holder() {
	rm -f "$D/locked" "$D/release"
	{ echo "SELECT pg_advisory_lock(7001);"; echo "\\! touch '$D/locked'"; echo "\\! while [ ! -e '$D/release' ]; do sleep 0.05; done"; } | sql lo >/dev/null &
	holder=$!
	wait_for "[[ -e $D/locked ]]" 60 || bail "the holder did not take the gate"
}
release_gate() { touch "$D/release"; wait "$holder"; }

start_holder
sql lo "BEGIN" "$(bump a 1 4200)" "$(bump b 1 4200)" "SELECT pg_advisory_lock(7001)" "$(bump a 4201 4800)" "$(bump b 4201 4800)" "COMMIT" >"$D/s1.out" 2>&1 &
s1=$!
wait_for at_gate 60 || bail "the first writer did not reach its gate"
sql lo "BEGIN" "$(bump a 6001 10200)" "$(bump b 6001 10200)" "COMMIT" >"$D/s2.out" 2>&1 &
s2=$!
second_done() { ! kill -0 "$s2" 2>/dev/null || [[ $(sql lo "SELECT count(*) FROM pg_locks WHERE locktype = 'page' AND NOT granted") -ge 1 ]]; }
wait_for second_done 60 || bail "the second writer neither finished nor waited"
chunk_entries=$(stats in_chunks)
skip_a=$(skipped a)
skip_b=$(skipped b)
sql lo "SELECT k FROM a WHERE k = 1 FOR UPDATE NOWAIT" >"$D/nowait.out" 2>&1
nowait=$?
release_gate
wait "$s1"; r1=$?
wait "$s2"; r2=$?
check "the first writer commits" test "$r1" -eq 0 -a -z "$(grep ERROR "$D/s1.out")"
check "the second writer commits" test "$r2" -eq 0 -a -z "$(grep ERROR "$D/s2.out")"
check "no deadlock" test "$(node_log lo | grep -c 'deadlock detected')" -eq 0
check "the entries of 16,800 rows overflow the stripes into chunks" test "$chunk_entries" -gt 0
check "the rows of the first writer are skipped, in the table and in the chunks (a)" test "$skip_a" -eq 7800
check "the rows of the first writer are skipped, in the table and in the chunks (b)" test "$skip_b" -eq 7800
refused() { [[ $nowait -ne 0 ]] && grep -q 'could not obtain lock' "$D/nowait.out"; }
check "NOWAIT refuses a row that is held" refused
out=$(sums)
check "both writers' rows are changed, nothing else" test "$out" == "9000 9000 0"
out=$(stats "in_chunks || ' ' || chunks")
check "the chunks are given back when the writers commit" test "$out" == "0 0"

out=$(sql lo "BEGIN" "$(bump a 1 5600)" "SAVEPOINT s" "$(bump b 1 5600)" "$(bump c 1 5600)" "SELECT chunks > 0 FROM sift._test_rowlock_stats()" \
	"ROLLBACK TO s" "SELECT chunks FROM sift._test_rowlock_stats()" "ROLLBACK" | paste -sd' ' -)
check "a transaction of 16,800 rows uses chunks, and rolling back to a savepoint gives them back" test "$out" == "t 0"
out=$(stats chunks)
check "the rollback gives back what is left" test "$out" -eq 0
out=$(sums)
check "the rollback changes no row" test "$out" == "9000 9000 0"

start_holder
sql lo "BEGIN" "$(bump a 1 5600)" "$(bump b 1 5600)" "$(bump c 1 5600)" "SELECT pg_advisory_lock(7001)" >"$D/exit.out" 2>&1 &
victim=$!
wait_for at_gate 60 || bail "the third writer did not reach its gate"
out=$(stats in_chunks)
check "a writer at its gate holds chunks" test "$out" -gt 0
sql lo "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted" >/dev/null
wait "$victim" 2>/dev/null
release_gate
out=$(stats chunks)
check "its backend exits and the chunks are given back" test "$out" -eq 0
out=$(sums)
check "the exit changes no row" test "$out" == "9000 9000 0"

sql lo "BEGIN" "$(bump a 1 5600)" "$(bump b 1 5600)" "$(bump c 1 5600)" "PREPARE TRANSACTION 'lo1'" >"$D/prepare.out" 2>&1
out=$(stats "in_chunks || ' ' || chunks")
check "a prepared transaction holds no chunks" test "$out" == "0 0"
sql lo "COMMIT PREPARED 'lo1'" >>"$D/prepare.out" 2>&1
out=$(sums)
check "the prepared transaction changes its rows" test "$out" == "14600 14600 5600"

# A writer holds 18,000 rows, the stripes overflow into chunks: a backend that locks rows of those stripes maps the area once, not once a transaction, and 32 writers of disjoint rows keep the rate
# they have while a writer of 100 rows holds them. The writers lock their rows (FOR UPDATE): an update would leave entries of committed updates in the stripes for the snapshot of the holder, more
# with each window, and overflow them in the windows of 100 rows too. A shared host changes the transactions a second several times over within one window, not what one costs: a window counts the
# CPU time the writers' backends take a transaction (what the postmaster reaped of them, over the transactions pgbench counted), which a longer probe of a stripe or a lock they spin on raises,
# and the share of the writers that wait on a lock (pg_stat_activity, sampled), which a lock they queue on raises. The medians of three windows of each, taken in turns on the same rows (a
# rollback to the savepoint gives the chunks back)
printf '\\set k 6001 + :client_id * 187 + random(0, 186)\nSELECT 1 FROM c WHERE k = :k FOR UPDATE;\n' >"$D/disjoint.pgb"
BENCH_SECS=$(knob SIFT_LOCK_OVERFLOW_BENCH_SECS 3 2)
real_node lo "a count of the CPU time of its backends"
pm=$(head -n 1 "$D/data/postmaster.pid")
reaped() { awk '{ print $16 + $17 }' "/proc/$pm/stat"; }
children() { pgrep -P "$pm" | wc -l; }
writers() { sql lo "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'pgbench'"; }
# a window: the microseconds of CPU a transaction, and the percent of the samples of the writers that wait on an LWLock
window() {
	local kids t0 bench waits tx
	kids=$(children) t0=$(reaped)
	pgbench -n -c 32 -j 4 -T "$BENCH_SECS" -f "$D/disjoint.pgb" -h "$(node_sock lo)" -p "$(port lo)" -U postgres -d "$(node_db lo)" >"$D/bench.out" 2>&1 &
	bench=$!
	wait_for "[[ \$(writers) -ge 32 ]]" 60 || bail "the writers did not connect"
	waits=$(sql lo "SELECT lwlock_waits(30)")
	wait "$bench" || bail "pgbench failed: $(tail -n 3 "$D/bench.out")"
	tx=$(sed -n 's/^number of transactions actually processed: \([0-9]*\).*/\1/p' "$D/bench.out")
	[[ ${tx:-0} -gt 0 ]] || bail "pgbench counted no transaction: $(tail -n 3 "$D/bench.out")"
	wait_for "[[ \$(children) -le $kids ]]" 60 || bail "the backends of the writers did not exit"
	awk -v t="$(($(reaped) - t0))" -v n="$tx" -v hz="$(getconf CLK_TCK)" -v w="$waits" 'BEGIN { printf "%.1f %s\n", t * 1e6 / hz / n, w }'
}
median() { printf '%s\n' "$@" | sort -g | sed -n 2p; }
sess_open lo ho
sess_say ho "BEGIN; $(bump a 1 100); \\echo small"
wait_for "grep -q '^small\$' $D/ho.out" 60 || bail "the holder of 100 rows did not take them"
base=() ovf=()
for i in 1 2 3; do
	base+=("$(window)")
	sess_say ho "SAVEPOINT big; $(bump a 101 12000); $(bump b 1 6000); \\echo held$i"
	wait_for "grep -q '^held$i\$' $D/ho.out" 60 || bail "the holder of 18,000 rows did not take them"
	ovf+=("$(window)")
	sess_say ho "ROLLBACK TO SAVEPOINT big; \\echo small$i"
	wait_for "grep -q '^small$i\$' $D/ho.out" 60 || bail "the holder did not give back the 17,900 rows"
done
sess_say ho "SAVEPOINT big; $(bump a 101 12000); $(bump b 1 6000); \\echo held"
wait_for "grep -q '^held\$' $D/ho.out" 60 || bail "the holder of 18,000 rows did not take them"
sess_open lo wr
sess_say wr "SELECT pg_backend_pid(); BEGIN; $(bump c 1 200); \\echo in"
wait_for "grep -q '^in\$' $D/wr.out" 60 || bail "the second writer did not lock its rows"
pid=$(head -n 1 "$D/wr.out")
maps() { grep -c '/dev/shm/PostgreSQL' "/proc/$pid/maps"; }
mapped_in=$(maps)
sess_say wr "COMMIT; \\echo out"
wait_for "grep -q '^out\$' $D/wr.out" 60 || bail "the second writer did not commit"
out="$mapped_in segments mapped in the transaction, $(maps) after it"
check "a backend keeps the area of the chunks mapped from one transaction to the next" test "$(maps)" -ge "$mapped_in"
cpu() { median $(printf '%s\n' "$@" | cut -d' ' -f1); }
waits() { median $(printf '%s\n' "$@" | cut -d' ' -f2); }
base_us=$(cpu "${base[@]}") ovf_us=$(cpu "${ovf[@]}") base_w=$(waits "${base[@]}") ovf_w=$(waits "${ovf[@]}")
out="32 writers: $base_us us of CPU a transaction and $base_w% of them waiting on a lock while a writer holds 100 rows, $ovf_us us and $ovf_w% while it holds 18,000 in chunks"
out+=" (windows of 100 rows: ${base[*]}; of 18,000: ${ovf[*]})"
diag "$out"
check "32 writers of disjoint rows keep 60% of their rate while the stripes have chunks" awk -v a="$base_us" -v b="$ovf_us" 'BEGIN { exit !(0.6 * b <= a) }'
check "32 writers of disjoint rows do not queue on a lock while the stripes have chunks" awk -v a="$base_w" -v b="$ovf_w" 'BEGIN { exit !(b <= a + 20) }'
sess_say ho "ROLLBACK;"
sess_close ho; sess_close wr
check "no backend died" test "$(node_log lo | grep -ac 'terminated by signal')" -eq 0
finish
