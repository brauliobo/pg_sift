#!/usr/bin/env bash
# A FATAL during a table scan must leave the server up. The scan stops at an injection point in the segment read (Format 1) or the granule read (Format 2), then pg_terminate_backend ends it. An ordinary cancel at the same point must still drop the scan.
# PostgreSQL built with injection points only: scripts/build/pg-assert.sh --inject.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

pg_config --configure | grep -q -- --enable-injection-points || { echo "1..0 # SKIP PostgreSQL without injection points (scripts/build/pg-assert.sh --inject)"; exit 0; }
((PG_MAJOR >= 18)) || { echo "1..0 # SKIP the wait of an injection point is named from PostgreSQL 18"; exit 0; }

plan 7
node_init sb 41 "autovacuum = off
sift.async_maintenance = off"
node_start sb || bail "start failed"
D=$(dir sb)

sql sb "CREATE EXTENSION pg_sift" "CREATE EXTENSION injection_points" >/dev/null || bail "setup failed"

waiting() { sql sb "SELECT count(*) FROM pg_stat_activity WHERE wait_event = '$1'"; }
alive() { sql sb "SELECT 1" >/dev/null; }

hold() {
	sess_open sb scan
	sess_say scan "SELECT injection_points_set_local(); SELECT injection_points_attach('$1', 'wait'); SELECT n FROM $2;"
	wait_for "[[ \$(waiting $1) == 1 ]]" 30
}

release() {
	sql sb "SELECT injection_points_wakeup('$1')" >/dev/null 2>&1 || true
}

sql sb "SET sift.test_create_format1 = on" \
	"CREATE TABLE f1 (id int, n int) USING sift_table" \
	"INSERT INTO f1 SELECT g, g FROM generate_series(1, 4000) g" \
	"SELECT sift.maintain('f1')" >/dev/null || bail "format 1 setup failed"

hold sift-f1-seg-read f1 || bail "the Format 1 scan did not stop in the segment read"
sql sb "SELECT pg_terminate_backend(pid, 10000) FROM pg_stat_activity WHERE wait_event = 'sift-f1-seg-read'" >/dev/null
check "the server stays up after a Format 1 scan is terminated in its segment read" alive
check "the terminated Format 1 scan did not abort" test "$(grep -ac 'terminated by signal' "$D/postgres.log")" -eq 0
release sift-f1-seg-read
sess_close scan || true

sql sb "SET sift.test_create_format1 = off" \
	"CREATE TABLE f2 (id int, n int) USING sift_table" \
	"INSERT INTO f2 SELECT g, g FROM generate_series(1, 4000) g" >/dev/null || bail "format 2 setup failed"

hold sift-f2-scan-read f2 || bail "the Format 2 scan did not stop in the granule read"
sql sb "SELECT pg_terminate_backend(pid, 10000) FROM pg_stat_activity WHERE wait_event = 'sift-f2-scan-read'" >/dev/null
check "the server stays up after a Format 2 scan is terminated in its granule read" alive
release sift-f2-scan-read
sess_close scan || true

hold sift-f1-seg-read f1 || bail "the Format 1 scan did not stop for the cancel"
sql sb "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE wait_event = 'sift-f1-seg-read'" >/dev/null
release sift-f1-seg-read
sess_say scan "SELECT name FROM pg_backend_memory_contexts WHERE name LIKE 'sift cache segment%' OR name LIKE 'sift cache unit%'; \echo contexts_checked"
sess_wait scan '^contexts_checked$' 10 || bail "memory context query failed"
check "a cancelled Format 1 scan drops its segment memory" test -z "$(grep 'sift cache' "$D/scan.out" || true)"
sess_close scan || true
check "a cancelled Format 1 scan leaves the table readable" test "$(sql sb "SELECT count(*) FROM f1")" == 4000
check "the cancelled Format 1 scan did not abort" test "$(grep -ac 'terminated by signal' "$D/postgres.log")" -eq 0

hold sift-f2-scan-read f2 || bail "the Format 2 scan did not stop for the cancel"
sql sb "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE wait_event = 'sift-f2-scan-read'" >/dev/null
release sift-f2-scan-read
sess_close scan || true
check "a cancelled Format 2 scan leaves the table readable" test "$(sql sb "SELECT count(*) FROM f2")" == 4000
finish
