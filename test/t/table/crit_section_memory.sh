#!/usr/bin/env bash
# Memory can run out at any allocation, and inside a critical section that takes the server down. Here each allocation of pg_sift inside one fails: every kind of write to a table and to its
# indexes goes through, the server stays up, and the rows are right after a crash.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ $(uname) == Linux && -z ${SIFT_SANITIZER:-} ]] || { echo "1..0 # SKIP needs glibc and no sanitizer"; exit 0; }
plan 9
node_init primary 2 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off"
LIB=$(dir primary)/crit_alloc.so
$(pg_config --cc) -O1 -shared -fPIC -o "$LIB" "$SIFT_REPO/test/t/lib/crit_alloc.c" -ldl || bail "the library does not build"
SIFT_PRELOAD=$LIB node_start primary || bail "start failed"
grep -q "crit_alloc: watching" "$(dir primary)/postgres.log" || bail "the library does not see the critical sections"
sql primary "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"

writes() { # LABEL TABLE SETUP...
	local label=$1 table=$2
	shift 2
	check "$label" sql primary "$@" "INSERT INTO $table SELECT g, 0, 'word' || g % 50 FROM generate_series(1, 20000) g" \
		"UPDATE $table SET v = 1, note = CASE WHEN k % 2 = 0 THEN 'other' || k END WHERE k <= 8000" "DELETE FROM $table WHERE k BETWEEN 8001 AND 10000" \
		"DO \$\$ BEGIN FOR i IN 1..600 LOOP UPDATE $table SET v = v + 1 WHERE k = 1 + (i * 7919) % 8000; INSERT INTO $table VALUES (20000 + i, 0, 'late'); DELETE FROM $table WHERE k = 10000 + i; COMMIT; END LOOP; END \$\$" \
		"VACUUM $table"
}
rows() { sql primary "SELECT count(*) || ' ' || sum(v) FROM $1"; }

writes "a table of format 2 takes every write" two "CREATE TABLE two (k int PRIMARY KEY, v int, note text) USING sift_table"
writes "a table of format 1 takes every write" one "SET sift.test_create_format1 = on" "CREATE TABLE one (k int PRIMARY KEY, v int, note text) USING sift_table" "RESET sift.test_create_format1"
writes "a column index takes every write" facts "CREATE TABLE facts (k int PRIMARY KEY, v int, note text)" "CREATE INDEX ON facts USING sift_col (k, v, note)"
writes "a text index takes every write" docs "CREATE TABLE docs (k int PRIMARY KEY, v int, note text)" "CREATE INDEX ON docs USING sift (note)"
check "no allocation was refused" bash -c '! grep "crit_alloc: refused" "$1"' _ "$(dir primary)/postgres.log"

crash primary
node_start primary || bail "the server does not recover"
for table in two one facts docs; do check "the rows of $table are right after a crash" test "$(rows $table)" == "18000 8600"; done
finish
