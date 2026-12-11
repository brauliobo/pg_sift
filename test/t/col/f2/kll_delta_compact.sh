#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 7
G=7800
node_init kll 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off"
node_start kll || bail "start failed"
sql kll 'CREATE EXTENSION pg_sift_test CASCADE' 'CREATE TABLE sample (id int, v int) WITH (fillfactor = 50)' \
	'INSERT INTO sample SELECT i, i FROM generate_series(1, 1024) i' \
	"CREATE INDEX sample_col ON sample USING sift_col (id, v) WITH (key_order = 'id', track_changes = 'id', sketches = 'kll(v)')" \
	'VACUUM (FREEZE, ANALYZE) sample' 'UPDATE sample SET v = 10000 WHERE id = 42' >/dev/null || bail "setup failed"

delta_pages() { sql kll "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('sample_col') WHERE what = 'col_delta'"; }
check "the source part has a column delta" test "$(delta_pages)" -gt 0

tap_tx_hold kll gate "SELECT pg_advisory_lock($((G + 42)))"
reader_log="$(dir kll)/reader.out"
query="SELECT sift.approx_percentile('sample', 'v', 1)"
sql kll "SET sift.test_phase_gate = $G" '\set VERBOSITY verbose' "$query" >"$reader_log" 2>&1 &
reader=$!
tap_tx_wait_blocked kll || bail "the quantile reader did not capture the manifest: $(cat "$reader_log")"

out=$(sql kll "SELECT done AND rows_in = rows_out
	FROM sift._test_f2_compact('sample_col', 1, NULL, ARRAY(SELECT part_gen FROM sift.parts('sample_col')))") || bail "compaction failed"
check "compaction replaced the chain while the reader held the old manifest" test "$out|$(delta_pages)" = 't|0'
tap_tx_release gate

rc=0
wait "$reader" || rc=$?
out=$(cat "$reader_log")
check "the quantile sees the patched maximum across compaction" test "$rc|$out" = '0|10000'

peaks=()
sql kll 'CREATE EXTENSION pageinspect' >/dev/null || bail "pageinspect setup failed"
for parts in 48 64 96; do
	rows=$((parts * 64))
	sql kll <<SQL >/dev/null || bail "memory fixture failed at $parts partitions"
CREATE TABLE peak (id int, v int, payload text) WITH (fillfactor = 50);
CREATE INDEX peak_col ON peak USING sift_col (id, v, payload)
	WITH (key_order = 'id', track_changes = 'id', sketches = 'kll(v)');
SELECT sift._test_f2_split_many('peak_col', 1, NULL, $((parts - 1)), 64);
INSERT INTO peak SELECT i, i, 'base' FROM generate_series(1, $rows) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP OFF) peak;
SELECT count(sift._test_f2_slab_flush('peak_col', part_id, key_lo))
FROM sift._test_f2_partitions('peak_col') WHERE has_slab;
UPDATE peak SET payload = 'warm' WHERE id % 64 = 2;
SELECT count(*) FROM sift._test_f2_partitions('peak_col') p
CROSS JOIN LATERAL sift._test_f2_compact('peak_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('peak_col', p.part_id, p.key_lo))) c WHERE c.done;
UPDATE peak SET payload = repeat(md5(id::text), 80) WHERE id % 64 < 20;
SQL
	out=$(sql kll <<'SQL'
SELECT count(*) FROM sift._test_f2_partitions('peak_col');
SELECT count(*) FROM sift.col_extents('peak_col') e
CROSS JOIN LATERAL (SELECT get_raw_page('peak_col', e.first_block) AS page) p
WHERE what = 'col_delta' AND get_byte(page, 8176) + 256 * get_byte(page, 8177) = 47;
SELECT sift.approx_quantiles('peak', 'v', ARRAY[0, 1]);
SELECT peak, checks FROM sift._test_mem_highwater(false) WHERE scope = 'kll sketch';
SQL
	) || bail "memory measurement failed at $parts partitions"
	mapfile -t stats <<<"$out"
	IFS='|' read -r peak checks <<<"${stats[3]:-}"
	check "quantiles merge $parts partitions with indexed deltas ($peak bytes over $checks samples)" \
		test "${stats[0]}|${stats[1]}|${stats[2]}" = "$parts|$parts|{1,$rows}" -a "${checks:-0}" -ge "$((3 * parts))"
	peaks+=("${peak:-0}")
	sql kll 'DROP TABLE peak' >/dev/null || bail "cleanup failed"
done
check "quantile memory stays flat as partitions double (${peaks[*]} bytes)" \
	test "${peaks[0]}" -gt 0 -a "${peaks[1]}" -le "$((peaks[0] + 8192))" -a "${peaks[2]}" -le "$((peaks[0] + 8192))"
finish
