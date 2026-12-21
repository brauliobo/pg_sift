\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
-- Format 2.3 derived V3 directory watermark vs emitted links invariants:
-- 1. Serial & parallel partial refresh cursor wrap across two 2->1 compactions (4->2)
--    must NOT carry stale validated watermarks into fewer links with resume = 0.
-- 2. Metadata-only l1_parts_current with frozen L0 >= granule parts must NOT inflate
--    validated.count past live L1 links.
-- 3. True corruption (bad CRC, bogus validated.count, zero validated.version,
--    non-READY state with oversized count, non-invalid head with zero count) must
--    still raise XX002.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.on_corruption = error;
SET sift.agg_force = on;

CREATE FUNCTION pg_temp.v3_state(
	regclass,
	OUT is_v3 bool, OUT levels int, OUT nleaves int,
	OUT val_ver bigint, OUT val_cnt int, OUT res_gen bigint, OUT res_gran int
) RETURNS record AS '$libdir/pg_sift', 'sift_test_derived_v3_state' LANGUAGE C;

CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION pg_temp.exact_parity(q text)
RETURNS boolean LANGUAGE plpgsql SET sift.enable_agg = on SET sift.enable_scan = on AS $$
DECLARE
	diff_count bigint;
BEGIN
	DROP TABLE IF EXISTS _sift_res, _pg_res;
	CREATE TEMP TABLE _sift_res (row_text text) ON COMMIT DROP;
	CREATE TEMP TABLE _pg_res (row_text text) ON COMMIT DROP;
	EXECUTE format('INSERT INTO _sift_res SELECT r::text FROM (%s) r', q);
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	EXECUTE format('INSERT INTO _pg_res SELECT r::text FROM (%s) r', q);
	SELECT count(*) INTO diff_count FROM (
		(SELECT row_text FROM _sift_res EXCEPT ALL SELECT row_text FROM _pg_res)
		UNION ALL
		(SELECT row_text FROM _pg_res EXCEPT ALL SELECT row_text FROM _sift_res)
	) d;
	RETURN diff_count = 0;
END;
$$;

CREATE FUNCTION pg_temp.fails_xx002(stmt text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE stmt;
	RETURN false;
EXCEPTION WHEN index_corrupted THEN
	RETURN true;
END;
$$;

-- Shared lookup tables (strictly domain-neutral telemetry vocabulary)
CREATE TABLE lk_nodes (node_id int PRIMARY KEY, family text NOT NULL);
CREATE TABLE lk_labels (rule_id int PRIMARY KEY, family text NOT NULL, raw_key text NOT NULL, label text NOT NULL);
INSERT INTO lk_nodes SELECT i, 'f' || i FROM generate_series(0, 7) i;
INSERT INTO lk_labels SELECT i + 1, 'f' || i, 'k1', 'lbl_' || i FROM generate_series(0, 7) i;
CREATE INDEX lk_nodes_col ON lk_nodes USING sift_col (node_id, family) WITH (preagg = 'off');
CREATE INDEX lk_labels_col ON lk_labels USING sift_col (rule_id, family, raw_key, label) WITH (preagg = 'off');

CREATE TABLE telemetry (
	id bigint PRIMARY KEY,
	k bigint NOT NULL,
	node_id int NOT NULL,
	payload jsonb NOT NULL
);
CREATE INDEX telemetry_base ON telemetry USING sift_col (id, k, node_id, payload)
WITH (key_order = 'k', preagg = 'off', track_changes = 'ctid', paths = 'payload.items[]{key text, score int4}');
SELECT sift._test_f2_split_many('telemetry_base', 1, NULL, 7, 1000) \g /dev/null

-- 10 L1 parts: 1 per partition 0..7 + 2nd L1 part in partitions 5 and 6
INSERT INTO telemetry
SELECT p * 1000 + i, p * 1000 + i, p,
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'k1', 'score', i)))
FROM generate_series(0, 7) p CROSS JOIN generate_series(1, 64) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) telemetry;
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('telemetry_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
CROSS JOIN LATERAL sift._test_f2_compact('telemetry_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('telemetry_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

INSERT INTO telemetry
SELECT p * 1000 + 200 + i, p * 1000 + 200 + i, p,
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'k1', 'score', i)))
FROM generate_series(5, 6) p CROSS JOIN generate_series(1, 64) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) telemetry;
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('telemetry_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
CROSS JOIN LATERAL sift._test_f2_compact('telemetry_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('telemetry_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

CREATE INDEX telemetry_pa ON telemetry USING sift_preagg (node_id)
WITH (
	granularity = 'part',
	refresh = 'manual',
	unnest = 'payload.items',
	dims = 'label',
	measures = 'count(*), sum(score)',
	list_lookup = 'node_id -> lk_nodes(node_id, family) | lk_labels(family, raw_key=key) -> (label)'
);

\set q_lu 'SELECT r.label, count(*), sum((it->>''score'')::int) FROM telemetry t JOIN lk_nodes n ON n.node_id = t.node_id CROSS JOIN LATERAL jsonb_array_elements(t.payload->''items'') it JOIN lk_labels r ON r.family = n.family AND r.raw_key = it->>''key'' GROUP BY r.label ORDER BY r.label'

SELECT 'serial_init', s.is_v3, s.val_ver > 0, s.val_cnt = 10, s.res_gen = 0,
	pg_temp.exact_parity(:'q_lu'), pg_temp.derived_clean('telemetry_pa')
FROM pg_temp.v3_state('telemetry_pa') s;

-- 1. Serial cursor wrap + two 2->1 compactions (4->2)
SET max_parallel_maintenance_workers = 0;
UPDATE lk_labels SET label = label || '_v2';

SELECT more, busy FROM pg_temp.step('telemetry_pa', 10, 67108863) \gset s1_
SELECT 'serial_step1', :'s1_more'::bool, NOT :'s1_busy'::bool,
	s.is_v3, s.val_ver > 0, s.val_cnt = 10, s.res_gen > 0,
	pg_temp.exact_parity(:'q_lu'), pg_temp.derived_clean('telemetry_pa')
FROM pg_temp.v3_state('telemetry_pa') s;

-- Dirty earliest source (before cursor) + two 2->1 compactions (4->2, net -2 links)
UPDATE lk_labels SET label = 'lbl_0_v3' WHERE family = 'f0';
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
CROSS JOIN LATERAL sift._test_f2_compact('telemetry_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('telemetry_base', p.part_id, p.key_lo))) c
WHERE p.nparts = 2 AND c.done \g /dev/null

-- Step 2: finishes tail after cursor -> cursor wraps to 0 with more = true;
-- watermark MUST be cleared (val_ver = 0, val_cnt = 0), no XX002, no stale certification!
SELECT more, busy FROM pg_temp.step('telemetry_pa', 10, 0) \gset s2_
SELECT 'serial_wrap', :'s2_more'::bool, NOT :'s2_busy'::bool,
	s.is_v3, s.val_ver = 0, s.val_cnt = 0, s.res_gen = 0,
	pg_temp.exact_parity(:'q_lu'), pg_temp.derived_clean('telemetry_pa')
FROM pg_temp.v3_state('telemetry_pa') s;

-- Step 3: full drain finishes the deferred before-cursor source -> val_cnt = 8
SELECT NOT busy AS ok FROM sift.maintain('telemetry_pa') \gset s3_
SELECT 'serial_drain', :'s3_ok'::bool, s.is_v3, s.val_ver > 0, s.val_cnt = 8, s.res_gen = 0,
	pg_temp.exact_parity(:'q_lu'), pg_temp.derived_clean('telemetry_pa')
FROM pg_temp.v3_state('telemetry_pa') s;

-- Idempotent follow-up maintain
SELECT val_ver AS pre_idem_ver FROM pg_temp.v3_state('telemetry_pa') \gset
SELECT NOT busy AS ok FROM sift.maintain('telemetry_pa') \gset s4_
SELECT 'serial_idempotent', :'s4_ok'::bool, s.val_ver = :pre_idem_ver, s.val_cnt = 8, s.res_gen = 0,
	pg_temp.derived_clean('telemetry_pa')
FROM pg_temp.v3_state('telemetry_pa') s;

-- 2. Parallel cursor wrap + two 2->1 compactions (4->2)
INSERT INTO telemetry
SELECT p * 1000 + 300 + i, p * 1000 + 300 + i, p,
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'k1', 'score', i)))
FROM generate_series(5, 6) p CROSS JOIN generate_series(1, 64) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) telemetry;
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('telemetry_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
CROSS JOIN LATERAL sift._test_f2_compact('telemetry_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('telemetry_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null
SELECT NOT busy FROM sift.maintain('telemetry_pa') \g /dev/null

SET max_parallel_maintenance_workers = 2;
UPDATE lk_labels SET label = label || '_p2';

SELECT more, busy FROM pg_temp.step('telemetry_pa', 10, 67108863) \gset p1_
UPDATE lk_labels SET label = 'lbl_0_p3' WHERE family = 'f0';
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
CROSS JOIN LATERAL sift._test_f2_compact('telemetry_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('telemetry_base', p.part_id, p.key_lo))) c
WHERE p.nparts = 2 AND c.done \g /dev/null

SELECT more, busy FROM pg_temp.step('telemetry_pa', 10, 0) \gset p2_
SELECT 'parallel_wrap', :'p1_more'::bool, :'p2_more'::bool, NOT :'p2_busy'::bool,
	s.is_v3, s.val_ver = 0, s.val_cnt = 0, s.res_gen = 0,
	pg_temp.exact_parity(:'q_lu'), pg_temp.derived_clean('telemetry_pa')
FROM pg_temp.v3_state('telemetry_pa') s;

SELECT NOT busy AS ok FROM sift.maintain('telemetry_pa') \gset p3_
SELECT 'parallel_drain', :'p3_ok'::bool, s.is_v3, s.val_ver > 0, s.val_cnt = 8, s.res_gen = 0,
	pg_temp.exact_parity(:'q_lu'), pg_temp.derived_clean('telemetry_pa')
FROM pg_temp.v3_state('telemetry_pa') s;
RESET max_parallel_maintenance_workers;

-- 3. Metadata-only l1_parts_current with 2 frozen L0 >= SIFT_GRANULE_ROWS parts
CREATE TABLE series_l0 (id bigint PRIMARY KEY, k bigint NOT NULL, grp int NOT NULL, val int NOT NULL);
CREATE INDEX series_l0_base ON series_l0 USING sift_col (id, k, grp, val)
WITH (key_order = 'k', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('series_l0_base', 1, NULL, 3, 100000) \g /dev/null

INSERT INTO series_l0
SELECT p * 100000 + i, p * 100000 + i, i % 4, i
FROM generate_series(0, 1) p CROSS JOIN generate_series(1, 64) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) series_l0;
SELECT count(*) FROM sift._test_f2_partitions('series_l0_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('series_l0_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('series_l0_base') p
CROSS JOIN LATERAL sift._test_f2_compact('series_l0_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('series_l0_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

CREATE INDEX series_l0_pa ON series_l0 USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'part', refresh = 'manual');

-- Add 2 frozen L0 parts with nrows = 8192 (SIFT_GRANULE_ROWS) alongside 2 stable L1 parts
SELECT sift._test_f2_add_part('series_l0_base', 3, 200000, 8192, 250000, 258191) \g /dev/null
SELECT sift._test_f2_add_part('series_l0_base', 4, 300000, 8192, 350000, 358191) \g /dev/null

SELECT NOT busy AS ok FROM sift.maintain('series_l0_pa') \gset l0m_
SELECT 'frozen_l0_stable', :'l0m_ok'::bool, s.is_v3, s.val_ver > 0, s.val_cnt = 2, s.res_gen = 0,
	pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM series_l0 WHERE k < 200000 GROUP BY grp ORDER BY grp'),
	pg_temp.derived_clean('series_l0_pa')
FROM pg_temp.v3_state('series_l0_pa') s;

-- 4. Recovery of already-published affected rc8 V3 directory (READY, synced_ver=0,
--    val_ver > 0, val_cnt = nrecords + 2, no resume flag, valid checksum & epochs)
CREATE FUNCTION pg_temp.v3_root_blk(rel regclass) RETURNS int8 LANGUAGE sql AS $$
	SELECT b FROM generate_series(0, pg_relation_size(rel) / 8192 - 1) b,
		LATERAL sift._test_page(rel, b) p
	WHERE p.type = 50 ORDER BY p.gen DESC, b DESC LIMIT 1;
$$;

-- Create 10 L1 parts (2 in partition 5, 2 in partition 6), compact partition 5 (2->1 -> g11),
-- then add 1 new L1 part in partition 7 (g12 > g11, not a compaction of existing parts).
-- Stepping with tiny budget processes g11 (nrecords = 9 < val_cnt = 10) and defers g12 (res_gen = g11 > 0).
INSERT INTO telemetry
SELECT p * 1000 + 400 + i, p * 1000 + 400 + i, p,
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'k1', 'score', i)))
FROM generate_series(5, 6) p CROSS JOIN generate_series(1, 64) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) telemetry;
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('telemetry_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
CROSS JOIN LATERAL sift._test_f2_compact('telemetry_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('telemetry_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null
SELECT NOT busy FROM sift.maintain('telemetry_pa') \g /dev/null

SET max_parallel_maintenance_workers = 0;
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
CROSS JOIN LATERAL sift._test_f2_compact('telemetry_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('telemetry_base', p.part_id, p.key_lo))) c
WHERE p.part_id = 6 AND c.done \g /dev/null
INSERT INTO telemetry
SELECT 7 * 1000 + 500 + i, 7 * 1000 + 500 + i, 7,
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'k1', 'score', i)))
FROM generate_series(1, 32) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) telemetry;
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('telemetry_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('telemetry_base') p
CROSS JOIN LATERAL sift._test_f2_compact('telemetry_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('telemetry_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

SELECT more, busy FROM pg_temp.step('telemetry_pa', 10, 67108863) \gset r8_
-- Clear ONLY DERIVED_ROOT_V3_HAS_RESUME (bit 1 of flags at 24+64+64=152) and resume.src_gen (at 24+64+16=104)
-- to construct the exact byte-for-byte on-disk rc8 affected V3 directory root (val_cnt=11 > nrecords=9, res_gen=0):
-- the MORE checkpoint keeps the 10 validated epochs and records the one source the claim settled.
SELECT pg_temp.v3_root_blk('telemetry_pa') AS rblk \gset
SELECT sift._test_f2_poke_sealed('telemetry_pa', :rblk, 24 + 64 + 16, 0, 8) \g /dev/null
SELECT sift._test_f2_poke_sealed('telemetry_pa', :rblk, 24 + 64 + 64, 1, 4) \g /dev/null

SELECT 'rc8_recover_read', :'r8_more'::bool, NOT :'r8_busy'::bool,
	s.is_v3, s.val_ver > 0, s.val_cnt = 11, s.res_gen = 0,
	pg_temp.exact_parity(:'q_lu'), pg_temp.derived_clean('telemetry_pa')
FROM pg_temp.v3_state('telemetry_pa') s;

SELECT NOT busy AS ok FROM sift.maintain('telemetry_pa') \gset r8m_
SELECT 'rc8_recover_heal', :'r8m_ok'::bool, s.is_v3, s.val_ver > 0, s.val_cnt = 10, s.res_gen = 0,
	pg_temp.exact_parity(:'q_lu'), pg_temp.derived_clean('telemetry_pa')
FROM pg_temp.v3_state('telemetry_pa') s;
RESET max_parallel_maintenance_workers;

-- 4b. External 2-page EPOCH_MAGIC chain (> EPOCH_CAP = 253 L1 parts) with stale watermark
--     (validated.count > nrecords, resume.src_gen = 0, derived_state = READY, validated.version != 0):
--     verify safe recovery, healing on sift.maintain(), and FSM retirement of old external epoch pages.
CREATE TABLE ext_t (id bigint PRIMARY KEY, k bigint NOT NULL, grp int NOT NULL, val int NOT NULL);
CREATE INDEX ext_base ON ext_t USING sift_col (id, k, grp, val)
WITH (key_order = 'k', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('ext_base', 1, NULL, 259, 10) \g /dev/null

INSERT INTO ext_t
SELECT p * 10 + 1, p * 10 + 1, p % 4, p + 1
FROM generate_series(0, 259) p;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) ext_t;
SELECT count(*) FROM sift._test_f2_partitions('ext_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('ext_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('ext_base') p
CROSS JOIN LATERAL sift._test_f2_compact('ext_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('ext_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

-- Add a 2nd L1 part in partition 0 -> 261 L1 parts (> 253 => 2-page external EPOCH_MAGIC chain)
INSERT INTO ext_t VALUES (2, 2, 0, 2);
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) ext_t;
SELECT count(*) FROM sift._test_f2_partitions('ext_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('ext_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('ext_base') p
CROSS JOIN LATERAL sift._test_f2_compact('ext_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('ext_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

CREATE INDEX ext_pa ON ext_t USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'part', refresh = 'manual');

SET max_parallel_maintenance_workers = 0;
-- Compact partition 0 (2->1) and add 1 new L1 part in partition 259, then step with tiny budget
-- so nrecords = 260 < validated.count with a 2-page external EPOCH_MAGIC chain and res_gen > 0: the checkpoint keeps
-- the 261 validated epochs and records the one source the claim settled, 262.
SELECT count(*) FROM sift._test_f2_partitions('ext_base') p
CROSS JOIN LATERAL sift._test_f2_compact('ext_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('ext_base', p.part_id, p.key_lo))) c
WHERE p.nparts = 2 AND c.done \g /dev/null
INSERT INTO ext_t VALUES (2592, 2592, 3, 260);
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) ext_t;
SELECT count(*) FROM sift._test_f2_partitions('ext_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('ext_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('ext_base') p
CROSS JOIN LATERAL sift._test_f2_compact('ext_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('ext_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

SELECT more, busy FROM pg_temp.step('ext_pa', 10, 67108863) \gset ext_s_
SELECT pg_temp.v3_root_blk('ext_pa') AS ext_rblk \gset
-- Clear ONLY resume.src_gen and DERIVED_ROOT_V3_HAS_RESUME -> exact rc8 state with 2-page external epoch chain
SELECT sift._test_f2_poke_sealed('ext_pa', :ext_rblk, 24 + 64 + 16, 0, 8) \g /dev/null
SELECT sift._test_f2_poke_sealed('ext_pa', :ext_rblk, 24 + 64 + 64, 1, 4) \g /dev/null

SELECT 'ext_epoch2_recover', :'ext_s_more'::bool, NOT :'ext_s_busy'::bool,
	s.is_v3, s.val_ver > 0, s.val_cnt = 262, s.res_gen = 0,
	pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM ext_t GROUP BY grp ORDER BY grp'),
	pg_temp.derived_clean('ext_pa')
FROM pg_temp.v3_state('ext_pa') s;

SELECT NOT busy AS ok FROM sift.maintain('ext_pa') \gset ext_m_
VACUUM ext_t;
SELECT 'ext_epoch2_heal_retire', :'ext_m_ok'::bool, s.is_v3, s.val_ver > 0, s.val_cnt = 261, s.res_gen = 0,
	pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM ext_t GROUP BY grp ORDER BY grp'),
	pg_temp.derived_clean('ext_pa')
FROM pg_temp.v3_state('ext_pa') s;
DROP TABLE ext_t;
RESET max_parallel_maintenance_workers;

-- 5. True-corruption negative controls MUST still raise XX002

-- 4a. Bogus validated.count > nrecords with sealed checksum (disagrees with inline epoch bytes)
CREATE INDEX neg_cnt_pa ON series_l0 USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'part', refresh = 'manual');
SELECT pg_temp.v3_root_blk('neg_cnt_pa') AS rblk \gset
SELECT sift._test_f2_poke_sealed('neg_cnt_pa', :rblk, 24 + 64 + 12, 99, 4) \g /dev/null
SELECT 'neg_bogus_count', pg_temp.fails_xx002('SELECT * FROM pg_temp.v3_state(''neg_cnt_pa'')');

-- 4b. validated.version = 0 with validated.count > nrecords (sealed checksum)
CREATE INDEX neg_ver0_pa ON series_l0 USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'part', refresh = 'manual');
SELECT pg_temp.v3_root_blk('neg_ver0_pa') AS rblk \gset
SELECT sift._test_f2_poke_sealed('neg_ver0_pa', :rblk, 24 + 64 + 0, 0, 8) \g /dev/null
SELECT sift._test_f2_poke_sealed('neg_ver0_pa', :rblk, 24 + 64 + 12, 5, 4) \g /dev/null
SELECT 'neg_zero_version', pg_temp.fails_xx002('SELECT * FROM pg_temp.v3_state(''neg_ver0_pa'')');

-- 4c. derived_state = BUILDING (1) with validated.count > nrecords (sealed checksum)
CREATE INDEX neg_state_pa ON series_l0 USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'part', refresh = 'manual');
SELECT pg_temp.v3_root_blk('neg_state_pa') AS rblk \gset
SELECT sift._test_f2_poke_sealed('neg_state_pa', :rblk, 24 + 32, 1, 1) \g /dev/null
SELECT sift._test_f2_poke_sealed('neg_state_pa', :rblk, 24 + 64 + 12, 5, 4) \g /dev/null
SELECT 'neg_non_ready_state', pg_temp.fails_xx002('SELECT * FROM pg_temp.v3_state(''neg_state_pa'')');

-- 4d. validated.count = 0 with valid head block (sealed checksum)
CREATE INDEX neg_head_pa ON series_l0 USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'part', refresh = 'manual');
SELECT pg_temp.v3_root_blk('neg_head_pa') AS rblk \gset
SELECT sift._test_f2_poke_sealed('neg_head_pa', :rblk, 24 + 64 + 8, 1, 4) \g /dev/null
SELECT sift._test_f2_poke_sealed('neg_head_pa', :rblk, 24 + 64 + 12, 0, 4) \g /dev/null
SELECT 'neg_zero_count_valid_head', pg_temp.fails_xx002('SELECT * FROM pg_temp.v3_state(''neg_head_pa'')');

-- 4e. Bad CRC checksum on V3 root page
CREATE INDEX neg_crc_pa ON series_l0 USING sift_preagg (grp) INCLUDE (val)
WITH (granularity = 'part', refresh = 'manual');
SELECT pg_temp.v3_root_blk('neg_crc_pa') AS rblk \gset
SELECT sift._test_poke('neg_crc_pa', :rblk, 24 + 64 + 12, 77, 1) \g /dev/null
SELECT 'neg_bad_crc', pg_temp.fails_xx002('SELECT * FROM pg_temp.v3_state(''neg_crc_pa'')');

DROP TABLE series_l0, telemetry, lk_labels, lk_nodes;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
