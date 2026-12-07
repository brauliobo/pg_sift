-- R1: Indexed sift_table bgworker keep_dead (0 zombie B-tree entries / Index-Only Scan parity),
-- VACUUM (INDEX_CLEANUP OFF) freezing without dropping dead rows, relfrozenxid safety with un-flushed slabs,
-- and SEC_COL_STATS accuracy after hybrid compaction.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\set VERBOSITY terse

-- 1. Indexed sift_table bgworker keep_dead: L0/L1 consolidation and col_delta folding preserve dead/aborted rows
-- until VACUUM runs index_bulk_delete, avoiding zombie B-tree entries and Index-Only Scan phantom rows.
SET sift.test_limits = 'f2_granule_rows=256,l0_slab_flush_rows=128';
CREATE TABLE r1_tbl (id int, k int, v int, pad text) USING sift_table WITH (autovacuum_enabled = false);
CREATE INDEX r1_tbl_k ON r1_tbl (k);

INSERT INTO r1_tbl SELECT g, g, 0, repeat('a', 64) FROM generate_series(1, 200) g;
INSERT INTO r1_tbl SELECT g, g, 0, repeat('b', 64) FROM generate_series(201, 400) g;
INSERT INTO r1_tbl SELECT g, g, 0, repeat('c', 64) FROM generate_series(401, 600) g;
INSERT INTO r1_tbl SELECT g, g, 0, repeat('d', 64) FROM generate_series(601, 800) g;
INSERT INTO r1_tbl SELECT g, g, 0, repeat('e', 64) FROM generate_series(801, 1000) g;
INSERT INTO r1_tbl SELECT g, g, 0, repeat('f', 64) FROM generate_series(1001, 1200) g;

-- Also add an aborted subtransaction insert and delete 400 committed rows.
BEGIN;
SAVEPOINT sp_abort;
INSERT INTO r1_tbl SELECT g, g, -1, 'aborted' FROM generate_series(1201, 1400) g;
ROLLBACK TO sp_abort;
COMMIT;
DELETE FROM r1_tbl WHERE id <= 400;
UPDATE r1_tbl SET v = v + 1 WHERE id BETWEEN 401 AND 500;

-- Bgworker compaction step consolidates L0 parts while keeping dead/aborted rows for VACUUM.
SELECT sift._test_f2_compact_step('r1_tbl', 0, 1) IN ('done', 'more') AS bg_compact_ok;
SELECT dead_rows = 400 AS dead_preserved, l0_parts < 6 AS l0_consolidated FROM sift.status('r1_tbl');

-- Index scan / Index-Only scan parity before and after VACUUM.
SET enable_seqscan = off; SET enable_bitmapscan = off;
SELECT count(*), sum(k) FROM r1_tbl WHERE k >= 0;
RESET enable_seqscan; RESET enable_bitmapscan;
SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_bitmapscan = off;
SELECT count(*), sum(k) FROM r1_tbl WHERE k >= 0;
RESET enable_indexscan; RESET enable_indexonlyscan; RESET enable_bitmapscan;

VACUUM r1_tbl;
SELECT dead_rows = 0 AS dead_reclaimed FROM sift.status('r1_tbl');
SET enable_seqscan = off; SET enable_bitmapscan = off;
EXPLAIN (COSTS OFF) SELECT k FROM r1_tbl WHERE k >= 0;
SELECT count(*), sum(k) FROM r1_tbl WHERE k >= 0;
RESET enable_seqscan; RESET enable_bitmapscan;

-- 2. VACUUM (INDEX_CLEANUP OFF) freezes XIDs without dropping dead rows; subsequent VACUUM drops them.
DELETE FROM r1_tbl WHERE id BETWEEN 401 AND 700;
VACUUM (INDEX_CLEANUP OFF, FREEZE) r1_tbl;
SELECT dead_rows = 300 AS idx_cleanup_off_kept_dead,
       (SELECT bool_and(NOT unfrozen) FROM sift.parts('r1_tbl') WHERE kind = 'immutable') AS all_parts_frozen
FROM sift.status('r1_tbl');
SET enable_seqscan = off; SET enable_bitmapscan = off;
SELECT count(*), sum(k) FROM r1_tbl WHERE k >= 0;
RESET enable_seqscan; RESET enable_bitmapscan;

VACUUM (INDEX_CLEANUP ON) r1_tbl;
SELECT dead_rows = 0 AS idx_cleanup_on_dropped_dead FROM sift.status('r1_tbl');
SET enable_seqscan = off; SET enable_bitmapscan = off;
SELECT count(*), sum(k) FROM r1_tbl WHERE k >= 0;
RESET enable_seqscan; RESET enable_bitmapscan;

-- 3. relfrozenxid safety with un-flushed slabs + actual slab/pend_del min_xid checks.
CREATE TABLE r1_slab (id int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO r1_slab SELECT g, g FROM generate_series(1, 10) g;
VACUUM FREEZE r1_slab;
-- Leave a small young un-flushed slab and advance cluster XID past it.
BEGIN;
INSERT INTO r1_slab VALUES (11, 11);
SELECT txid_current() AS slab_xid \gset
COMMIT;
BEGIN; SELECT txid_current() > :slab_xid AS xid_advanced; COMMIT;
VACUUM r1_slab;
SELECT l0_slabs = 1 AS slab_unflushed,
       (SELECT relfrozenxid::text::bigint <= :slab_xid FROM pg_class WHERE relname = 'r1_slab') AS frozenxid_safe
FROM sift.status('r1_slab');
VACUUM FREEZE r1_slab;
SELECT l0_slabs = 0 AS slab_flushed FROM sift.status('r1_slab');

-- 4. SEC_COL_STATS accuracy after hybrid compaction (partial pass-through + rewritten granules + all-NULL + dict).
CREATE TABLE r1_hyb (id int, grp text, nul int, v int) WITH (autovacuum_enabled = false);
INSERT INTO r1_hyb SELECT g * 10, 'grp-' || lpad((g % 300)::text, 4, '0') || '-' || repeat('x', 16), NULL, g FROM generate_series(1, 4096) g;
CREATE INDEX r1_hyb_idx ON r1_hyb USING sift_col (id, grp, nul, v) WITH (key_order = 'id');
SELECT sift.col_maintain('r1_hyb_idx') IS NOT NULL AS build_l2;
-- Overlap only the first granule of the L2 part so hybrid compaction mixes pass-through and rewritten granules.
INSERT INTO r1_hyb SELECT g * 10 + 1, 'grp-' || lpad((g % 300)::text, 4, '0') || '-' || repeat('x', 16), NULL, g FROM generate_series(1, 50) g;
DELETE FROM r1_hyb WHERE id = 20;
SELECT sift.col_maintain('r1_hyb_idx') IS NOT NULL AS hybrid_ok;
SELECT sift._test_f2_check('r1_hyb_idx') ~ '^parts=' AS hybrid_consistent;
SELECT leaf, path,
       const_chunks + for_chunks + pack_chunks + codec_chunks + inline_chunks =
           (SELECT granules FROM sift.status('r1_hyb_idx')) AS exact_chunk_count,
       chunk_bytes > 0 AS has_bytes,
       (path = 'grp') = (dict_bytes > 0) AS dict_ok
FROM sift.col_leaves('r1_hyb_idx')
ORDER BY leaf;

DROP TABLE r1_hyb, r1_slab, r1_tbl;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
