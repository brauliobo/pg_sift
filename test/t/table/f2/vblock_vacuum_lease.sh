#!/usr/bin/env bash
# 50 alternating VACUUM + 1-row INSERT cycles with shared_preload_libraries = 'pg_sift'
# must re-register the existing [next_vblock, end_vblock) floor instead of resetting the pool
# and burning up to 1024 vblocks per VACUUM.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 3
node_init vv 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start vv || bail "start failed"

sql vv "CREATE EXTENSION pg_sift" \
	"CREATE TABLE events (id int, tag text) USING sift_table WITH (autovacuum_enabled = false)" \
	"CREATE INDEX events_id_idx ON events (id)" >/dev/null || bail "setup failed"

# Run 50 alternating 1-row INSERT + VACUUM cycles in a single session (autocommit)
{
	for i in $(seq 1 50); do
		echo "INSERT INTO events VALUES ($i, 'e$i');"
		echo "VACUUM events;"
	done
} | sql vv >/dev/null || bail "50 cycles failed"

used=$(sql vv "SELECT 4294967294 - vblocks_left FROM sift.space('events')")
check "50 VACUUM + 1-row INSERT cycles use < 100 vblocks (got $used)" test "$used" -lt 100
check "all 50 rows are present" test "$(sql vv "SELECT count(*) FROM events")" = "50"
check "index-only scan sees all 50 rows" test "$(sql vv "SET enable_seqscan = off; SELECT count(*) FROM events WHERE id BETWEEN 1 AND 50")" = "50"

finish
