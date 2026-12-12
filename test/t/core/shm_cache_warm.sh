#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init warm 2 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start warm || bail "start failed"
sql warm "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension setup failed"

query="SELECT count(*) FROM warm_rows WHERE label = 'item-' || md5('42')"
block_stats="SELECT hits, misses, used_bytes FROM sift.shared_memory() WHERE name = 'sift_shm_block_cache'"
coproc CACHE {
	exec psql -XqAt -v ON_ERROR_STOP=1 -h "$(node_sock warm)" -p "$(port warm)" -U postgres -d "$(node_db warm)"
}
client=$CACHE_PID
exec {input}>&"${CACHE[1]}"
exec {output}<&"${CACHE[0]}"
cat >&"$input" <<SQL
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
CREATE TABLE warm_rows (id int, label text);
INSERT INTO warm_rows SELECT g, 'item-' || md5(g::text) FROM generate_series(1, 4096) g;
CREATE INDEX warm_rows_idx ON warm_rows USING sift_col (id, label);
ANALYZE warm_rows;
EXPLAIN (COSTS OFF) $query;
$query;
SELECT sift._test_shm_manifest_publish(960090, 1, 64, true);
SELECT 'stats', pg_backend_pid(), sift._test_shm_pool_used(0), (SELECT used_bytes FROM ($block_stats) s);
SQL
plan_text=
while IFS='|' read -r first backend manifest_bytes block_bytes <&"$output"; do
	[[ $first != stats ]] || break
	plan_text+="$first"$'\n'
done
[[ -n ${backend:-} ]] || bail "warm connection did not publish its cache stats"
check "warm query uses its sift_col index" test "${plan_text#*Index Scan using warm_rows_idx}" != "$plan_text"
check "the first backend prefills both pools" test "$manifest_bytes" -gt 0 -a "$block_bytes" -gt 0

check "the warming backend terminates" test "$(sql warm "SELECT pg_terminate_backend($backend, 5000)")" = t
printf '%s\n' '\q' >&"$input"
exec {input}>&-
exec {output}<&-
wait "$client" || bail "warm client failed"

result=$(sql warm <<SQL
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;
SELECT count(*) = 0 FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid();
SELECT sift._test_shm_manifest_read(960090, -1, 0) IS NOT NULL;
$block_stats \gset
SELECT sift._test_shm_pool_used(0) = $manifest_bytes AND :used_bytes = $block_bytes;
$query;
SELECT hits - :hits, misses - :misses FROM ($block_stats) s;
SELECT sift._test_shm_manifest_invalidate(960090, false);
DROP TABLE warm_rows;
SQL
) || bail "fresh client failed"
mapfile -t values <<<"$result"
IFS='|' read -r hits misses <<<"${values[4]}"
diag "other clients absent=${values[0]} manifest hit=${values[1]} charges retained=${values[2]} rows=${values[3]} block hits=$hits misses=$misses"
check "no other client remains" test "${values[0]}" = t
check "the new client hits the cached manifest" test "${values[1]}" = t
check "the new client sees the previous cache charges" test "${values[2]}" = t
check "the new client returns the row and hits a cached block" test "${values[3]}" = 1 -a "$hits" -gt 0
left=$(sql warm "SELECT sift._test_dsm_layout(1, 'cache_layout_probe', 8192) > 0" \
	"SELECT count(*) FROM sift._test_dsm_entries() WHERE name IN ('sift_shm_manifest', 'sift_shm_block_cache_1', 'sift_shm_ledger_2')") ||
	bail "layout change failed"
check "an idle layout releases both warm controls and their ledger" test "$left" = $'t\n0'
finish
