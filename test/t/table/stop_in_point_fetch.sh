#!/usr/bin/env bash
# A backend told to stop inside a single-row read of a Format 1 table ends like any terminated backend: its exit callbacks find nothing of the table's caches borrowed, and the server does not restart.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 4

node_init pf 0
node_start pf || bail "pf did not start"
TESTING=$(sql pf "CREATE EXTENSION pg_sift" "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_callback_fault'" | tail -1)
[[ $TESTING == 1 ]] || bail "needs the testing library"
sql pf "SET sift.test_create_format1 = on" "CREATE TABLE t (id int PRIMARY KEY, v int) USING sift_table" \
	"INSERT INTO t SELECT g, g FROM generate_series(1, 5000) g" "VACUUM t" >/dev/null || bail "setup failed"
read_one="SELECT v FROM t WHERE id = 7"
stopped="terminating connection due to administrator command"

out=$(sql pf "SET enable_seqscan = off" "SET sift.test_callback_fault = 'stop:group_fetch_rs'" "$read_one" 2>&1)
check "a stop while the read has its kept scan ends the backend" grep -qF "$stopped" <<<"$out"
# a transaction id taken between two reads moves the snapshot, so that the second one reads the live directory version
out=$(sql pf "SET enable_seqscan = off" "$read_one" "SELECT pg_current_xact_id()" "SET sift.test_callback_fault = 'stop:fetch_scan_rs'" "$read_one" 2>&1)
check "a stop while the read checks its kept scans ends the backend" grep -qF "$stopped" <<<"$out"
check "and the next session reads the row" test "$(sql pf "$read_one")" = 7
node_stop pf
check "and the server did not restart" test "$(grep -c "terminated by signal" <(node_log pf))" -eq 0

finish
