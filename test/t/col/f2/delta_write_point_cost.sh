#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Constant O(1) column-delta placement cost on point updates across 1 / 32 / 128 parts:
# staging carries the validated partition manifest_gen so flush_part skips reading the full
# part list and rebuilding the generation hash set when manifest_gen is unchanged.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 8
node_init dwpc 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start dwpc || bail "start failed"

sql dwpc <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE items (
	id bigint PRIMARY KEY,
	v int NOT NULL,
	payload text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX items_col ON items USING sift_col (id, v, payload)
	WITH (key_order = 'id', track_changes = 'id', preagg = 'off');
SQL

add_parts() {
	local from=$1 to=$2 p
	{
		for ((p = from; p <= to; p++)); do
			cat <<SQL
INSERT INTO items
SELECT $(( (p - 1) * 16 )) + g, g, 'p_${p}_' || g
FROM generate_series(1, 16) g;
SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo)
FROM sift._test_f2_partitions('items_col');
SQL
		done
	} | sql dwpc >/dev/null || bail "add_parts $from..$to failed"
}

measure_point_updates() {
	sql dwpc <<'SQL' | tail -1
SELECT sift._test_col_delta_partlist_reads();
UPDATE items SET v = v + 1 WHERE id = 1;
UPDATE items SET v = v + 1 WHERE id = 2;
UPDATE items SET v = v + 1 WHERE id = 3;
UPDATE items SET v = v + 1 WHERE id = 4;
UPDATE items SET v = v + 1 WHERE id = 5;
UPDATE items SET v = v + 1 WHERE id = 6;
UPDATE items SET v = v + 1 WHERE id = 7;
UPDATE items SET v = v + 1 WHERE id = 8;
SELECT sift._test_col_delta_partlist_reads();
SQL
}

parity_check() {
	local idx_out heap_out
	idx_out=$(sql dwpc "SET enable_seqscan = off; SET sift.enable_scan = on; SET sift.enable_agg = off;" \
		"SELECT id, v, payload FROM items WHERE id >= 1 ORDER BY id") || return 1
	heap_out=$(sql dwpc "SET sift.enable_scan = off; SET sift.enable_agg = off; SET enable_indexscan = off; SET enable_bitmapscan = off;" \
		"SELECT id, v, payload FROM items WHERE id >= 1 ORDER BY id") || return 1
	[[ $idx_out == "$heap_out" ]]
}

add_parts 1 1
p1=$(sql dwpc "SELECT count(*) FROM sift._test_f2_parts('items_col', 1, NULL)")
r1=$(measure_point_updates)
diag "1 part: parts=$p1 partlist_reads=$r1"
check "1-part partition created (got $p1)" test "$p1" -eq 1
check "O(1) point updates at 1 part do 0 partlist reads (got $r1)" test "$r1" -eq 0

add_parts 2 32
p32=$(sql dwpc "SELECT count(*) FROM sift._test_f2_parts('items_col', 1, NULL)")
r32=$(measure_point_updates)
diag "32 parts: parts=$p32 partlist_reads=$r32"
check "32-part partition created (got $p32)" test "$p32" -eq 32
check "O(1) point updates at 32 parts do 0 partlist reads (got $r32)" test "$r32" -eq 0

add_parts 33 128
p128=$(sql dwpc "SELECT count(*) FROM sift._test_f2_parts('items_col', 1, NULL)")
r128=$(measure_point_updates)
diag "128 parts: parts=$p128 partlist_reads=$r128"
check "128-part partition created (got $p128)" test "$p128" -eq 128
check "O(1) point updates at 128 parts do 0 partlist reads (got $r128)" test "$r128" -eq 0

check "EXCEPT ALL parity between sift_col index and heap" parity_check
check "sift.check is clean" test "$(sql dwpc "SELECT count(*) FROM sift.check('items_col'::regclass, true)")" -eq 0
finish
