#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# An error while a backend first attaches the queues of the manifest commit combiner leaves its later commits working.
# PostgreSQL built with injection points only: scripts/build/pg-assert.sh --inject.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

pg_config --configure | grep -q -- --enable-injection-points || { echo "1..0 # SKIP PostgreSQL without injection points (scripts/build/pg-assert.sh --inject)"; exit 0; }

plan 3
node_init cl 1 "autovacuum = off
sift.async_maintenance = off"
node_start cl || bail "start failed"
D=$(dir cl)
sql cl "CREATE EXTENSION pg_sift" "CREATE EXTENSION injection_points" \
	"CREATE TABLE e (id int8, grp int, v int8)" \
	"INSERT INTO e SELECT g, g % 64, g FROM generate_series(1, 8192) g" \
	"CREATE INDEX e_ix ON e USING sift_col (id, grp, v)" >/dev/null || bail "setup failed"

point='sift cache mc queues'
update="UPDATE e SET v = v + 1 WHERE id IN (100, 101, 102);"
sess_open cl writer
sess_say writer "SELECT injection_points_set_local(); SELECT injection_points_attach('$point', 'error');"
sess_say writer "$update" "SELECT injection_points_detach('$point');" "$update" "$update" "\\echo last"
wait_for "grep -qx last $D/writer.out" 60 || bail "the session stopped"
sess_close writer
check "the first update failed at the attach" test "$(grep -c "^ERROR.*$point" "$D/writer.out")" == 1
check "the updates after it succeeded" test "$(grep -c '^ERROR' "$D/writer.out")" == 1
check "nothing panicked" test "$(grep -ac 'already mutably borrowed\|already borrowed\|panicked\|terminated by signal' "$D/postgres.log")" -eq 0
finish
