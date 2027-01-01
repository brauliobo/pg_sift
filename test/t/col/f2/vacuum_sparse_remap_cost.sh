#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Bounded remap cost and reused DV masks in sparse VACUUM:
# Across 32 parts with 64 column-delta remaps, sparse VACUUM uses a part-range cursor so
# remap checks stay bounded by O(rm->n) instead of O(nparts * rm->n), and reuses DV masks
# when a part has both dead remapped rows and dead base rows.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 9
node_init vsrc 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start vsrc || bail "start failed"

{
	cat <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE items (
	id bigint PRIMARY KEY,
	v int NOT NULL,
	payload text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX items_col ON items USING sift_col (id, v, payload)
	WITH (key_order = 'id', track_changes = 'id', preagg = 'off');
SQL
	for p in $(seq 0 31); do
		cat <<SQL
INSERT INTO items
SELECT $((p * 128)) + g, g, repeat('x', 1500) || '_' || ($((p * 128)) + g)
FROM generate_series(1, 128) g;
SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo)
FROM sift._test_f2_partitions('items_col');
SQL
	done
	cat <<'SQL'
-- Give part 0 an existing DV (bulk delete >= 64 rows in part 0).
DELETE FROM items WHERE id BETWEEN 60 AND 124;

-- Mark all heap pages all-visible WITHOUT touching/compacting the 32 index parts.
VACUUM (INDEX_CLEANUP OFF) items;

-- Create 64 column-delta remaps (4 rows per part in parts 0..15, keeping dirty heap blocks <= 32 << 1024/16).
UPDATE items SET v = v + 1 WHERE id <= 2048 AND (id - 1) % 128 IN (0, 1, 2, 3);

-- Delete a remapped row (id=1) and a base row (id=10) in part 0 (which already has dv_blk != InvalidBlockNumber)
-- plus a remapped row in part 1 (id=129).
DELETE FROM items WHERE id IN (1, 10, 129);
SQL
} | sql vsrc >/dev/null || bail "setup failed"

nparts=$(sql vsrc "SELECT count(*) FROM sift._test_f2_parts('items_col', 1, NULL)")
check "32 parts present before sparse VACUUM (got $nparts)" test "$nparts" -eq 32

# Run reset, VACUUM, and stats read in ONE backend session so backend-local counters are observed.
stats_line=$(sql vsrc <<'SQL' | tail -1
SELECT sift._test_f2_vac_stats(true);
SELECT sift._test_f2_vac_remap_stats();
VACUUM items;
SELECT r.s[1] || ' ' || r.s[2] || ' ' || v.parts_clean_skipped || ' ' || v.parts_sparse_probed || ' ' || v.parts_tid_scanned
FROM (SELECT sift._test_f2_vac_remap_stats() AS s) r,
     sift._test_f2_vac_stats(false) v;
SQL
)
read -r remap_checks remap_dv_reads clean_skipped sparse_probed tid_scanned <<<"$stats_line"
diag "nparts=$nparts remap_checks=$remap_checks remap_dv_reads=$remap_dv_reads clean_skipped=$clean_skipped sparse_probed=$sparse_probed tid_scanned=$tid_scanned"

# With 16 dirty parts and 64 remaps, old O(nparts * rm->n) scanned 16 * 64 = 1024 remaps.
# With the part-range cursor, each dirty part visits only its own 4 remaps, so total checks <= 64.
check "sparse VACUUM skipped clean parts and probed sparse path (clean_skipped=$clean_skipped sparse_probed=$sparse_probed tid_scanned=$tid_scanned)" \
	test "$clean_skipped" -ge 16
check "remap checks bounded by O(rm->n), not O(nparts * rm->n) (checks=$remap_checks <= 64)" \
	test "$remap_checks" -gt 0 -a "$remap_checks" -le 64
check "DV masks loaded at most once per hit part in remap scan (dv_reads=$remap_dv_reads <= 2)" \
	test "$remap_dv_reads" -ge 1 -a "$remap_dv_reads" -le 2

parity_check() {
	local idx_out heap_out query="SELECT id, count(*), sum(v) FROM items GROUP BY id ORDER BY id"
	idx_out=$(sql vsrc "SET sift.agg_force = on" "$query") || return 1
	heap_out=$(sql vsrc "SET sift.enable_scan = off; SET sift.enable_agg = off" "$query") || return 1
	[[ $idx_out == "$heap_out" ]]
}

check "the column aggregate agrees with the heap" parity_check
check "sift.check is clean" test "$(sql vsrc "SELECT count(*) FROM sift.check('items_col'::regclass, true)")" -eq 0
compacted=$(sql vsrc "WITH gens AS (SELECT array_agg(part_gen ORDER BY part_gen) AS ids FROM sift._test_f2_parts('items_col', 1, NULL))
	SELECT done FROM gens, sift._test_f2_compact('items_col', 1, NULL, gens.ids)")
check "compact the remapped parts" test "$compacted" = t
sql vsrc "UPDATE items SET v = v + 2 WHERE id BETWEEN 130 AND 155" \
	"DELETE FROM items WHERE id IN (130, 150, 160)" "VACUUM items" >/dev/null || bail "vacuum after compaction failed"
check "remapped survivors and deletes agree with the heap after compaction and VACUUM" parity_check
check "the compacted index verifies" test "$(sql vsrc "SELECT count(*) FROM sift.check('items_col', true)")" -eq 0
finish
