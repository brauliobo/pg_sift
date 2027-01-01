#!/usr/bin/env bash
# A backend told to stop while it holds a unit buffer ends like any terminated backend: its transaction abort runs on top of the frames that hold the buffer, and the server does not restart.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 2

node_init ub 0
node_start ub || bail "ub did not start"
sql ub "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "needs the testing library"

out=$(sql ub "SELECT sift._test_unit_room_at_exit()" 2>&1)
check "the backend ends on the stop request" grep -qF "terminating connection due to administrator command" <<<"$out"
node_stop ub
check "and the server did not restart" test "$(grep -c "terminated by signal" <(node_log ub))" -eq 0

finish
