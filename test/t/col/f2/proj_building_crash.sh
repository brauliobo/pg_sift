#!/usr/bin/env bash
# A derived sift_proj created with populate = 'async' starts building; a crash during its first refresh before the ledger write leaves it building, and the refresh after restart completes it to ready with exact heap parity.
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
	"VACUUM events" \
	"CREATE INDEX by_k ON events USING sift_proj (k, id) WITH (populate = 'async', base = 'events_col')" >/dev/null || bail "setup failed"

state() { sql "$p" "SELECT state FROM sift.status('by_k')"; }

check "the projection starts in building state" test "$(state)" == building
pm=$(head -1 "$D/data/postmaster.pid")
sql "$p" "SET sift.test_crash_point = 'f2_proj_refresh_post_p1_pre_p2'" "VACUUM events" >/dev/null 2>&1
wait_for "! kill -0 $pm 2>/dev/null" 60 || bail "the refresh was not killed"
node_start "$p" || bail "restart failed"
check "the crash left the projection building" test "$(state)" == building
sql "$p" "VACUUM events" >/dev/null
check "the next refresh makes it ready" test "$(state)" == ready
check "the projection gives the rows of the heap" test "$(sql "$p" "SET enable_seqscan = off" "SELECT string_agg(id::text, ',') FROM (SELECT id FROM events ORDER BY k, id LIMIT 20) s")" == \
	"$(sql "$p" "SELECT string_agg(id::text, ',') FROM (SELECT id FROM events ORDER BY k + 0, id LIMIT 20) s")"
finish
