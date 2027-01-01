#!/usr/bin/env bash
# A backend told to stop while it writes a row of a load into a Format 1 table ends like any terminated backend: the abort of its transaction forgets the load and raises no error of its own.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 4

node_init ld 0
node_start ld || bail "ld did not start"
TESTING=$(sql ld "CREATE EXTENSION pg_sift" "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_callback_fault'" | tail -1)
[[ $TESTING == 1 ]] || bail "needs the testing library"
sql ld "SET sift.test_create_format1 = on" "CREATE TABLE t (id int) USING sift_table" >/dev/null || bail "setup failed"

out=$(sql ld "SET sift.test_callback_fault = 'stop:with_load_state'" "COPY t FROM PROGRAM 'seq 1000'" 2>&1)
check "a stop while a row of a load is written ends the backend" grep -qF "terminating connection due to administrator command" <<<"$out"
check "and the next session finds no row of the load" test "$(sql ld "SELECT count(*) FROM t")" = 0
node_stop ld
check "and the abort raised no error" test "$(grep -c "cannot finish a load" <(node_log ld))" -eq 0
check "and the server did not restart" test "$(grep -c "terminated by signal\|PANIC" <(node_log ld))" -eq 0

finish
