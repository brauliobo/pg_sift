#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# A statement cancelled while an update asks whether another writer of a partition is still open leaves the cache of moved rows usable. The
# cache asks only while a transaction that moved a row of the partition is open (here a prepared one), when it builds an answer and when it
# checks a kept one, so the update is cancelled at each of the places where it asks, one after the other.
# PostgreSQL built with injection points only: scripts/build/pg-assert.sh --inject.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

pg_config --configure | grep -q -- --enable-injection-points || { echo "1..0 # SKIP PostgreSQL without injection points (scripts/build/pg-assert.sh --inject)"; exit 0; }

plan 3
node_init cl 1 "autovacuum = off
sift.async_maintenance = off
max_prepared_transactions = 2"
node_start cl || bail "start failed"
D=$(dir cl)
said() { wait_for "grep -q '^$2\$' $D/$1.out" 30 || bail "the session $1 did not reach $2"; }
sql cl "CREATE EXTENSION pg_sift" "CREATE EXTENSION injection_points" \
	"CREATE TABLE e (id int8, grp int, v int8)" \
	"INSERT INTO e SELECT g, g % 64, g FROM generate_series(1, 8192) g" \
	"CREATE INDEX e_ix ON e USING sift_col (id, grp, v)" \
	"UPDATE e SET v = v + 1 WHERE id = 100" >/dev/null || bail "setup failed"

sql cl "BEGIN" "UPDATE e SET v = v + 1 WHERE id = 200" "PREPARE TRANSACTION 'writer'" >/dev/null || bail "the prepare failed"

point=sift-cd-xid-status
held="SELECT count(*) FROM pg_stat_activity WHERE application_name = 'reader' AND wait_event = '$point'"
update="UPDATE e SET v = v + 1 WHERE id IN (100, 101, 102);"
sess_open cl reader
sess_say reader "SET application_name = 'reader'; SELECT injection_points_set_local();"
cancels=0
for ((ask = 1; ask <= 30; ask++)); do
	sess_say reader "SELECT injection_points_attach('$point', 'wait'); $update" "\\echo ran$ask"
	for ((passed = 1; ; passed++)); do
		wait_for "[[ \$(sql cl \"$held\") == 1 ]] || grep -qx ran$ask $D/reader.out" 30 || bail "the update $ask stopped nowhere"
		((passed < ask)) && ! grep -qx "ran$ask" "$D/reader.out" || break
		sql cl "SELECT injection_points_wakeup('$point')" >/dev/null 2>&1
	done
	ran=$(grep -cx "ran$ask" "$D/reader.out")
	((ran)) || { sql cl "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name = 'reader'" >/dev/null; cancels=$((cancels + 1)); }
	said reader "ran$ask"
	sess_say reader "SELECT injection_points_detach('$point');"
	((ran)) && break
done
sess_say reader "$update" "\\echo last"
said reader last
sess_close reader
sql cl "ROLLBACK PREPARED 'writer'" >/dev/null || bail "the rollback failed"
check "the update asked, was cancelled there, and then ran to its end" test "$cancels" -ge 3 -a "$ran" -eq 1
check "every other statement of the session answered" test "$(grep -c '^ERROR' "$D/reader.out")" == "$cancels"
check "nothing panicked" test "$(grep -ac 'already mutably borrowed\|already borrowed\|panicked\|terminated by signal' "$D/postgres.log")" -eq 0
finish
