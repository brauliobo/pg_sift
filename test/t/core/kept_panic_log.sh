#!/usr/bin/env bash
# A callback without a way to fail panics, and PostgreSQL raises an error in the same call: the client gets that error, and the server log keeps the panic.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 4

node_init kp 0
node_start kp || bail "kp did not start"
TESTING=$(sql kp "CREATE EXTENSION pg_sift" "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_dsm_fail'" | tail -1)
[[ $TESTING == 1 ]] || bail "needs the testing library"
sql kp "CREATE EXTENSION pg_sift_test" >/dev/null || bail "setup failed"
panics() { grep -c "sift: error in a callback that cannot fail: in a callback" <(node_log kp) || true; }

out=$(sql kp "SELECT sift._test_guard(26)" 2>&1)
check "the client gets the error of PostgreSQL" grep -qF "message 1" <<<"$out"
check "and not the kept callback error" test "$(grep -c "in a callback" <<<"$out")" -eq 0
check "the server log names the kept error once" test "$(panics)" -eq 1
sql kp "SELECT sift._test_guard(2)" >/dev/null
check "the next statement logs no kept error" test "$(panics)" -eq 1

finish
