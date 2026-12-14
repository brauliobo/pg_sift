#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/lifecycle.bash"

refresh_start
sql life "DROP INDEX spare" >"$(dir life)/ddl" 2>&1 &
ddl=$!
blocked() { [[ $(sql life "SELECT count(*) FROM pg_locks WHERE NOT granted AND relation='facts'::regclass
	AND $worker=ANY(pg_blocking_pids(pid))") == 1 ]]; }
wait_for blocked 10 || bail "drop did not meet the refresh"
gate_release
check "drop finishes" wait "$ddl"
check "only the requested index disappeared" test "$(sql life "SELECT to_regclass('spare') IS NULL")" = t
check_yield
refresh_check
finish
