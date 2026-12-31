#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 11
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

tap_tx_hold kll gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_KLL_VIEW))))"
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

sketch_memory() {
	sql kll <<'SQL'
SELECT sift.approx_quantiles('peak', 'v', ARRAY[0, 1]);
SELECT peak || '|' || checks FROM sift._test_mem_highwater(false) WHERE scope = 'kll sketch';
SQL
}

chain_state() {
	sql kll "SELECT count(*) FILTER (WHERE has_pending) || '|' || count(*) FILTER (WHERE has_slab) FROM sift._test_f2_partitions('peak_col')"
}

peaks=()
chain_peaks=()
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
SQL
	)$'\n'$(sketch_memory) || bail "memory measurement failed at $parts partitions"
	mapfile -t stats <<<"$out"
	IFS='|' read -r peak checks <<<"${stats[3]:-}"
	check "quantiles merge $parts partitions with indexed deltas ($peak bytes over $checks samples)" \
		test "${stats[0]}|${stats[1]}|${stats[2]}" = "$parts|$parts|{1,$rows}" -a "${checks:-0}" -ge "$((3 * parts))"
	peaks+=("${peak:-0}")

	sql kll 'DELETE FROM peak WHERE id % 64 = 7' >/dev/null || bail "pending deletes failed at $parts partitions"
	out=$(chain_state)$'\n'$(sketch_memory) || bail "pending delete measurement failed at $parts partitions"
	mapfile -t stats <<<"$out"
	IFS='|' read -r pend_peak pend_checks <<<"${stats[2]:-}"
	sql kll "INSERT INTO peak SELECT i, i, repeat(md5(i::text), 80) FROM generate_series(1, $rows) i WHERE i % 64 BETWEEN 9 AND 12" \
		>/dev/null || bail "slab rows failed at $parts partitions"
	out=$out$'\n'$(chain_state)$'\n'$(sketch_memory) || bail "slab measurement failed at $parts partitions"
	mapfile -t stats <<<"$out"
	IFS='|' read -r chain_peak chain_checks <<<"${stats[5]:-}"
	check "the row count pass counts slab rows without holding them for $parts partitions ($pend_peak then $chain_peak bytes)" \
		test "${stats[0]}|${stats[1]}|${stats[3]}|${stats[4]}" = "$parts|0|{1,$rows}|$parts|$parts|{1,$rows}" -a \
		"${pend_checks:-0}" -ge "$parts" -a "${chain_checks:-0}" -ge "$parts" -a \
		"${chain_peak:-0}" -gt 0 -a "${chain_peak:-0}" -le "$((pend_peak + 8192))"
	chain_peaks+=("${chain_peak:-0}")
	sql kll 'DROP TABLE peak' >/dev/null || bail "cleanup failed"
done
check "quantile memory stays flat as partitions double (${peaks[*]} bytes)" \
	test "${peaks[0]}" -gt 0 -a "${peaks[1]}" -le "$((peaks[0] + 8192))" -a "${peaks[2]}" -le "$((peaks[0] + 8192))"
check "row count memory stays flat as partitions with slabs double (${chain_peaks[*]} bytes)" \
	test "${chain_peaks[1]}" -le "$((chain_peaks[0] + 8192))" -a "${chain_peaks[2]}" -le "$((chain_peaks[0] + 8192))"
finish
