#!/usr/bin/env bash
# A slab flush detoasts an external column. Opening the toast relation can drop the
# cached column state, and the next column must not read it.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 2
node_init dt 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_limits = 'f2_granule_rows=64'"
node_start dt || bail "start failed"

sql dt <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE items (id bigint PRIMARY KEY, grp int NOT NULL, val int NOT NULL, pad text NOT NULL);
CREATE INDEX items_col ON items USING sift_col (id, grp, val, pad)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('items_col', 1, NULL, 6, 10000);
INSERT INTO items
SELECT p * 10000 + i,
       (p * 10000 + i) % 8,
       (i % 25) + 1,
       (SELECT string_agg(md5(((p * 10000 + i) * 100 + k)::text), '') FROM generate_series(1, 140) k)
FROM generate_series(0, 5) p CROSS JOIN generate_series(1, 256) i;
SQL

sql dt <<'SQL' >/dev/null || bail "slab flush failed"
SELECT set_config('debug_discard_caches', '1', false)
FROM pg_settings WHERE name = 'debug_discard_caches' AND max_val::int > 0;
SELECT sift._test_f2_stage_flush('items_col');
SELECT sift._test_f2_slab_flush('items_col', part_id, key_lo) FROM sift._test_f2_partitions('items_col');
SQL

check "slab flush detoasts the external column" test "$(sql dt "SELECT count(*) FROM items")" = 1536
GOT=$(sql dt "SET enable_seqscan = off; SET enable_indexscan = off; SET enable_bitmapscan = on; SELECT count(*) FROM items WHERE pad LIKE '%'")
check "index read after the flush matches the heap ($GOT)" test "$GOT" = 1536

finish
