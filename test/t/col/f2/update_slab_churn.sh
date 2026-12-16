#!/usr/bin/env bash
# 128 individual fresh-row updates against a slab-resident sift_col index must not trigger
# synchronous slab publications, must keep L0 part count bounded, and must preserve heap parity
# and sift.check() cleanliness.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 8
node_init slab_upd 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off"
node_start slab_upd || bail "start failed"

out=$(sql slab_upd <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE items (id int PRIMARY KEY, val int NOT NULL, note text NOT NULL);
CREATE TABLE items_heap (LIKE items);
CREATE INDEX items_idx ON items USING sift_col (id, val, note)
  WITH (key_order = 'id', track_changes = 'id');

INSERT INTO items SELECT i, i * 10, 'v0-' || i FROM generate_series(1, 128) i;
INSERT INTO items_heap SELECT i, i * 10, 'v0-' || i FROM generate_series(1, 128) i;

CREATE PROCEDURE run_updates() LANGUAGE plpgsql AS $$
BEGIN
  FOR i IN 1..128 LOOP
    UPDATE items SET val = val + 1, note = 'v1-' || i WHERE id = i;
    COMMIT;
  END LOOP;
END $$;

SELECT * FROM sift._test_f2_l0_stats(true) \gset reset_
CALL run_updates();
SELECT slab_flushes, href_flushes FROM sift._test_f2_l0_stats(false);
SQL
) || bail "update loop failed"
IFS='|' read -r slab_flushes href_flushes <<< "$out"
check "128 fresh-row updates trigger 0 forced slab publications ($slab_flushes)" test "$slab_flushes" -eq 0
check "128 fresh-row updates trigger 0 forced href slab flushes ($href_flushes)" test "$href_flushes" -eq 0

out=$(sql slab_upd "SELECT l0_parts, l1_parts FROM sift.status('items_idx')") || bail "status failed"
IFS='|' read -r l0_parts l1_parts <<< "$out"
check "L0 part count remains bounded at 0 ($l0_parts)" test "$l0_parts" -eq 0

sql slab_upd "UPDATE items_heap SET val = val + 1, note = 'v1-' || id WHERE id BETWEEN 1 AND 128" >/dev/null || bail "heap update failed"

parity=$(sql slab_upd <<'SQL'
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM (
  (SELECT id, val, note FROM items EXCEPT ALL SELECT id, val, note FROM items_heap)
  UNION ALL
  (SELECT id, val, note FROM items_heap EXCEPT ALL SELECT id, val, note FROM items)
) diff;
SQL
) || bail "parity check failed"
check "EXCEPT ALL heap parity before maintenance ($parity)" test "$parity" -eq 0

chk=$(sql slab_upd "SELECT count(*) FROM sift.check('items_idx'::regclass, heapallindexed => true)") || bail "check failed"
check "sift.check clean before maintenance ($chk)" test "$chk" -eq 0

sql slab_upd "VACUUM items" "SELECT * FROM sift.maintain('items_idx'::regclass)" >/dev/null || bail "maintain failed"

out=$(sql slab_upd "SELECT l0_parts, l1_parts FROM sift.status('items_idx')") || bail "post-maintain status failed"
IFS='|' read -r l0_after l1_after <<< "$out"
check "L0 parts remain bounded after maintenance (l0=$l0_after, l1=$l1_after)" test "$l0_after" -le 1

parity_after=$(sql slab_upd <<'SQL'
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM (
  (SELECT id, val, note FROM items EXCEPT ALL SELECT id, val, note FROM items_heap)
  UNION ALL
  (SELECT id, val, note FROM items_heap EXCEPT ALL SELECT id, val, note FROM items)
) diff;
SQL
) || bail "post-maintain parity failed"
check "EXCEPT ALL heap parity after maintenance ($parity_after)" test "$parity_after" -eq 0

chk_after=$(sql slab_upd "SELECT count(*) FROM sift.check('items_idx'::regclass, heapallindexed => true)") || bail "post-maintain check failed"
check "sift.check clean after maintenance ($chk_after)" test "$chk_after" -eq 0

finish
