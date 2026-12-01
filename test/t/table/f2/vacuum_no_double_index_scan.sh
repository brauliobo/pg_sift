#!/usr/bin/env bash
# tap: pooled
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# VACUUM skips sweep_orphans on clean zero-dead-row/zero-abort appends, combines dead-TID bulk delete with orphan sweep into a single index pass, and marks all clean partial vblocks visible (Heap Fetches: 0).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7
node_init vnd 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
${SIFT_TESTING:+sift.test_create_format1 = off}"
node_start vnd || bail "start failed"
sql vnd "CREATE EXTENSION pg_sift" \
	"CREATE TABLE events (id int, k int, v int, payload text) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO events SELECT g, g, g, md5(g::text) FROM generate_series(1, 20000) g" \
	"CREATE INDEX events_k ON events (k)" "VACUUM events" "ANALYZE events" >/dev/null || bail "setup failed"

idx_blks() {
	sql vnd "SELECT pg_stat_force_next_flush()" \
		"SELECT coalesce(idx_blks_read + idx_blks_hit, 0) FROM pg_statio_user_indexes WHERE indexrelname = 'events_k'" | tail -n 1
}
idx_pages() { sql vnd "SELECT greatest(pg_relation_size('events_k') / current_setting('block_size')::bigint, 1)"; }
fetches() {
	sql vnd "SET max_parallel_workers_per_gather = 0" "SET enable_seqscan = off" "SET enable_bitmapscan = off" \
		"EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) $1" | sed -n 's/.*Heap Fetches: \([0-9][0-9]*\).*/\1/p'
}

# 1. Clean append of 50 rows + VACUUM FREEZE: no index_bulk_delete (at most 1 metapage check) and Heap Fetches: 0
sql vnd "INSERT INTO events SELECT g, g, g, md5(g::text) FROM generate_series(20001, 20050) g" >/dev/null || bail "append failed"
b0=$(idx_blks)
sql vnd "VACUUM FREEZE events" >/dev/null || bail "vacuum append failed"
b1=$(idx_blks)
out="delta=$((b1 - b0)) of $(idx_pages) pages"
check "clean append 50 rows + VACUUM runs no index bulk delete" test "$((b1 - b0))" -le 1
check "index-only scan on appended partial vblock has 0 heap fetches" test "$(fetches "SELECT k FROM events WHERE k BETWEEN 20001 AND 20050")" -eq 0

# 2. Delete 100 rows + VACUUM FREEZE: single index pass (<= 1.25x index pages) and Heap Fetches: 0
sql vnd "DELETE FROM events WHERE id BETWEEN 1001 AND 1100" >/dev/null || bail "delete failed"
b2=$(idx_blks)
pages=$(idx_pages)
sql vnd "VACUUM FREEZE events" >/dev/null || bail "vacuum delete failed"
b3=$(idx_blks)
limit=$(( (pages * 5 + 3) / 4 ))
out="delta=$((b3 - b2)), limit=$limit (pages=$pages)"
check "delete 100 rows + VACUUM runs 1 index pass (<= 1.25x pages)" test "$((b3 - b2))" -le "$limit"
check "index-only scan after delete + VACUUM has 0 heap fetches" test "$(fetches "SELECT k FROM events WHERE k BETWEEN 900 AND 1200")" -eq 0

# 3. Rolled-back savepoint (potential orphan) + delete 100 rows + VACUUM FREEZE: combined 1 index pass, orphan reaped, Heap Fetches: 0
sql vnd "BEGIN" "INSERT INTO events SELECT g, g, g, 'a' FROM generate_series(20051, 20070) g" "SAVEPOINT s" \
	"INSERT INTO events SELECT g, g, g, 'b' FROM generate_series(30001, 30100) g" "ROLLBACK TO s" "COMMIT" \
	"DELETE FROM events WHERE id BETWEEN 2001 AND 2100" >/dev/null || bail "abort+delete failed"
b4=$(idx_blks)
pages=$(idx_pages)
sql vnd "VACUUM FREEZE events" >/dev/null || bail "vacuum abort+delete failed"
b5=$(idx_blks)
limit=$(( (pages * 5 + 3) / 4 ))
out="delta=$((b5 - b4)), limit=$limit (pages=$pages)"
check "savepoint rollback + delete + VACUUM combines into 1 index pass" test "$((b5 - b4))" -le "$limit"
check "index-only scan after combined sweep has 0 heap fetches" test "$(fetches "SELECT k FROM events WHERE k BETWEEN 20001 AND 30100")" -eq 0
out=$(sql vnd "SET enable_seqscan = off" "SET enable_bitmapscan = off" "SELECT count(*), sum(k) FROM events WHERE k >= 0")
check "index returns exact live rows after combined sweep" test "$out" = "19870|201102385"

finish
