#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# A VACUUM that fails in the middle of a partition gives back what it took: the session keeps parts in memory again, the next
# VACUUM of the table runs, and nothing of the failed one stays open.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/conc.bash"

round=0 GATES="SIFT_F2_GATE_SLAB_FLUSH SIFT_F2_GATE_COMPACT_ROWS"
plan 7
node_init ve 0 "$WAL_CONF
autovacuum = off
sift.async_maintenance = off"
node_start ve || bail "start failed"
sql ve "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE t (k int, id bigint, pad text, PRIMARY KEY (k, id)) USING sift_table WITH (autovacuum_enabled = false)" \
	"SELECT sift._test_f2_split_many('t', 1, NULL, 89, 1)" \
	"INSERT INTO t SELECT k, g, md5(g::text) FROM generate_series(1, 80) k, generate_series(1, 200) g" \
	"VACUUM (FREEZE) t" >/dev/null || bail "setup failed"

READ="SELECT count(*) FROM t WHERE pad <> '';"
PINS="SELECT 'pins', count(*) FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 part pin';"
session() { psql -XAtq -h "$(node_sock ve)" -p "$(port ve)" -U postgres -d "$(node_db ve)" 2>&1; }
pins() { awk -F'|' '$1 == "pins" { print $2 }'; }

out=$(session <<<"$READ $PINS" | pins)
check "a session keeps the parts it reads in memory ($out)" test "$out" -gt 0
for gate in $GATES; do
	phase=$((88200 + $(phase "$gate")))
	sql ve "DELETE FROM t WHERE id % 3 = $((round++))" "INSERT INTO t VALUES (1, 1000 + $round, 'new')" >/dev/null || bail "changes failed"
	tap_tx_hold ve hold "SELECT pg_advisory_lock($phase)"
	out=$(session <<-SQL
		SET sift.test_phase_gate = 88200;
		SET lock_timeout = 200; -- timeout-ok: the timeout is the error that VACUUM must clean up after
		VACUUM (FREEZE) t;
		RESET sift.test_phase_gate;
		$READ
		$PINS
	SQL
	)
	tap_tx_release hold
	check "$gate: VACUUM fails there" grep -q "lock timeout" <<<"$out"
	check "$gate: the session keeps parts in memory after it ($(pins <<<"$out"))" test "$(pins <<<"$out")" -gt 0
	out=$(sql ve "VACUUM (FREEZE) t" 2>&1) && out=$(sql ve "SELECT count(*) FROM sift.check('t', true)")
	check "$gate: the next VACUUM runs and sift.check accepts the table" test "$out" == 0
done
finish
