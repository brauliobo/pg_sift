#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Idle backend memory drops cleanly after tx-end eviction and DISCARD ALL,
# and remains flat across repeated warm/discard cycles.

plan 5
node_init idle 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
sift.test_create_format1 = off"
node_start idle || bail "start failed"
sql idle "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"

sql idle <<'SQL' >/dev/null || bail "fixture failed"
CREATE TABLE metrics (
	id int NOT NULL,
	bucket date NOT NULL,
	grp int NOT NULL,
	label text NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO metrics
SELECT i, date '2025-01-01' + (i % 16), i % 32, 'lbl_' || (i % 512), i % 997
FROM generate_series(1, 16000) i;
CREATE INDEX metrics_col ON metrics USING sift_col (id, bucket, grp, label, val)
WITH (key_order = 'bucket, id', time_slice = '1 day');
ANALYZE metrics;
SQL

out=$(psql -XqAt -v ON_ERROR_STOP=1 -h "$(node_sock idle)" -p "$(port idle)" -U postgres -d "$(node_db idle)" <<'SQL'
SET enable_seqscan = off;
SET sift.backend_cache_kb = 4096;

SELECT count(*), sum(val) FROM metrics WHERE label <> '' \g /dev/null
SELECT grp, count(*), sum(val) FROM metrics GROUP BY grp \g /dev/null

SELECT 'warm',
	coalesce(sum(total_bytes), 0),
	coalesce(sum(used_bytes) FILTER (WHERE name = 'SiftCacheBudgetTrack'), 0)
FROM pg_backend_memory_contexts
WHERE name = 'SiftBackendCacheContext'
   OR name LIKE 'sift cache%'
   OR name LIKE 'sift column dictionaries%'
   OR name = 'SiftCacheBudgetTrack';

SET sift.backend_cache_kb = 128;
SELECT count(*) FROM metrics WHERE grp = 1 \g /dev/null

SELECT 'reduced',
	coalesce(sum(total_bytes), 0)
FROM pg_backend_memory_contexts
WHERE name = 'SiftBackendCacheContext'
   OR name LIKE 'sift cache%'
   OR name LIKE 'sift column dictionaries%'
   OR name = 'SiftCacheBudgetTrack';

DISCARD ALL;

SELECT 'discard1',
	coalesce(sum(total_bytes), 0),
	coalesce(sum(used_bytes) FILTER (WHERE name = 'SiftCacheBudgetTrack'), 0)
FROM pg_backend_memory_contexts
WHERE name = 'SiftBackendCacheContext'
   OR name LIKE 'sift cache%'
   OR name LIKE 'sift column dictionaries%'
   OR name = 'SiftCacheBudgetTrack';

SET enable_seqscan = off;
SET sift.backend_cache_kb = 4096;
SELECT count(*), sum(val) FROM metrics WHERE label <> '' \g /dev/null
SELECT grp, count(*), sum(val) FROM metrics GROUP BY grp \g /dev/null
DISCARD ALL;

SELECT 'discard2',
	coalesce(sum(total_bytes), 0),
	coalesce(sum(used_bytes) FILTER (WHERE name = 'SiftCacheBudgetTrack'), 0)
FROM pg_backend_memory_contexts
WHERE name = 'SiftBackendCacheContext'
   OR name LIKE 'sift cache%'
   OR name LIKE 'sift column dictionaries%'
   OR name = 'SiftCacheBudgetTrack';
SQL
) || bail "session failed"

warm=$(awk -F'|' '$1 == "warm" { print $2 }' <<<"$out")
warm_track=$(awk -F'|' '$1 == "warm" { print $3 }' <<<"$out")
reduced=$(awk -F'|' '$1 == "reduced" { print $2 }' <<<"$out")
discard1=$(awk -F'|' '$1 == "discard1" { print $2 }' <<<"$out")
track1=$(awk -F'|' '$1 == "discard1" { print $3 }' <<<"$out")
discard2=$(awk -F'|' '$1 == "discard2" { print $2 }' <<<"$out")
track2=$(awk -F'|' '$1 == "discard2" { print $3 }' <<<"$out")
diag "idle_memory warm=$warm warm_track=$warm_track reduced=$reduced discard1=$discard1 track1=$track1 discard2=$discard2 track2=$track2"

check "warm cache populated ($warm > 65536)" test "$warm" -gt 65536
check "reducing backend_cache_kb trims cache memory ($reduced < $warm)" test "$reduced" -lt "$warm"
check "DISCARD ALL drops idle cache memory ($discard1 < $warm / 2)" test "$discard1" -lt "$((warm / 2))"
check "DISCARD ALL shrinks SiftCacheBudgetTrack used bytes ($track1 < $warm_track, $track2 <= $track1)" test "$track1" -lt "$warm_track" -a "$track2" -le "$track1"
check "second warm/discard cycle stays flat ($discard2 <= $discard1 + 8192)" test "$discard2" -le "$((discard1 + 8192))"

finish
