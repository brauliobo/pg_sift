#!/usr/bin/env bash
# A projection the directory lost (a REINDEX starts it empty) is entered again, building, by the next refresh of the projections; a crash before that refresh marks it ready leaves it
# building. The refresh after the restart finishes it: every projection still building once all partitions are refreshed is ready, not only the ones that refresh entered itself.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 4

p=pbc
node_init "$p" 76 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start "$p" || bail "start failed"
D=$(dir "$p")
SIFT_TMP=$D leak_expect 1 'terminated by signal 9'
sql "$p" "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE events (id int, k int, v int) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX events_col ON events USING sift_col (id, k, v) WITH (key_order = 'id')" \
	"INSERT INTO events SELECT i, i % 97, i % 7 FROM generate_series(1, 4000) i" \
	"SELECT sift.create_projection('events_col', 'by_k', 'ORDER BY k, id')" "VACUUM events" >/dev/null || bail "setup failed"

state() { sql "$p" "SELECT state FROM sift.secondary_projections WHERE name = 'by_k'"; }
await_exit() { for _ in $(seq 600); do kill -0 "$1" 2>/dev/null || return 0; sleep 0.1; done; return 1; }

check "the projection is ready after its first refresh" test "$(state)" == ready
sql "$p" "REINDEX INDEX events_col" >/dev/null || bail "reindex failed"
pm=$(head -1 "$D/data/postmaster.pid")
sql "$p" "SET sift.test_crash_point = 'f2_proj_build_pre_commit'" "VACUUM events" >/dev/null 2>&1
await_exit "$pm" || bail "the refresh was not killed"
node_start "$p" || bail "restart failed"
check "the crash left the projection building" test "$(state)" == building
sql "$p" "VACUUM events" >/dev/null
check "the next refresh makes it ready" test "$(state)" == ready
check "the projection gives the rows of the heap" test "$(sql "$p" "SET enable_seqscan = off" "SELECT string_agg(id::text, ',') FROM (SELECT id FROM events ORDER BY k, id LIMIT 20) s")" == \
	"$(sql "$p" "SELECT string_agg(id::text, ',') FROM (SELECT id FROM events ORDER BY k + 0, id LIMIT 20) s")"
finish
