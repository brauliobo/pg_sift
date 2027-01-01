#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# A backend that is terminated while it builds the row fetch of its transaction ends with FATAL: the abort callbacks that run on top of the
# building frames meet no borrow of that cache (a borrow there is a panic, and the server restarts). The row trigger of an update fetches the
# row; the first update registers the callbacks of the cache, the second stops at an injection point inside the build and is terminated.
# PostgreSQL built with injection points only: scripts/build/pg-assert.sh --inject.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

pg_config --configure | grep -q -- --enable-injection-points || { echo "1..0 # SKIP PostgreSQL without injection points (scripts/build/pg-assert.sh --inject)"; exit 0; }

plan 3
node_init cl 1 "autovacuum = off
sift.async_maintenance = off"
node_start cl || bail "start failed"
D=$(dir cl)
sql cl "CREATE EXTENSION pg_sift" "CREATE EXTENSION injection_points" \
	"CREATE TABLE t (k int, v int) USING sift_table" \
	"INSERT INTO t SELECT g, 0 FROM generate_series(1, 100) g" \
	"CREATE FUNCTION seen() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END'" \
	"CREATE TRIGGER seen AFTER UPDATE ON t FOR EACH ROW EXECUTE FUNCTION seen()" >/dev/null || bail "setup failed"

sess_open cl a
sess_say a "UPDATE t SET v = v + 1 WHERE k = 1;" \
	"SELECT injection_points_set_local(); SELECT injection_points_attach('sift-fetch-shell-new', 'wait');" \
	"UPDATE t SET v = v + 1 WHERE k = 2;"
held="SELECT count(*) FROM pg_stat_activity WHERE wait_event = 'sift-fetch-shell-new'"
wait_for "[[ \$(sql cl \"$held\") == 1 ]]" 30 || bail "the update did not reach the build of the row fetch"
sql cl "SELECT pg_terminate_backend(pid, 30000) FROM pg_stat_activity WHERE wait_event = 'sift-fetch-shell-new'" >/dev/null
sess_close a
check "the terminated backend reports the termination" grep -q "terminating connection due to administrator command" "$D/a.out"
check "no backend died" test "$(grep -ac 'terminated by signal' "$D/postgres.log")" -eq 0
out=$(sql cl "SELECT sum(v) FROM t")
check "the server keeps serving, without the change of the terminated update" test "$out" == 1
finish
