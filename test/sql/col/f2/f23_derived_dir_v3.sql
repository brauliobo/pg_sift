\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET maintenance_work_mem = '1MB';
SET sift.agg_force = on;

CREATE FUNCTION pg_temp.ledger_work(OUT pages bigint, OUT records bigint)
RETURNS record AS '$libdir/pg_sift', 'sift_test_ledger_work' LANGUAGE C;

CREATE FUNCTION pg_temp.bounds(OUT width bigint, OUT reused bigint, OUT streamed bigint, OUT peak bigint)
RETURNS record AS '$libdir/pg_sift', 'sift_test_refresh_bounds' LANGUAGE C;

CREATE FUNCTION pg_temp.ledger_format(regclass, int DEFAULT 0) RETURNS int
AS '$libdir/pg_sift', 'sift_test_derived_format' LANGUAGE C;

CREATE FUNCTION pg_temp.v3_state(
	regclass,
	OUT is_v3 bool,
	OUT levels int,
	OUT nleaves int,
	OUT val_ver bigint,
	OUT val_cnt int,
	OUT res_gen bigint,
	OUT res_gran int
) RETURNS record AS '$libdir/pg_sift', 'sift_test_derived_v3_state' LANGUAGE C;

CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION pg_temp.require_compat(regclass, bigint) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_require_compat' LANGUAGE C STRICT;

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

CREATE TABLE facts (id bigint PRIMARY KEY, k bigint NOT NULL, kind int NOT NULL, amount int NOT NULL);
CREATE INDEX base_idx ON facts USING sift_col (id, k, kind, amount)
WITH (key_order = 'k', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('base_idx', 1, NULL, 63, 1000) \g /dev/null

-- 1. Single-level V3 directory (8 populated partitions <= 20 root leaf cap): 1-page lookup
INSERT INTO facts
SELECT p * 1000 + i, p * 1000 + i, i % 4, i
FROM generate_series(0, 7) p CROSS JOIN generate_series(1, 64) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
SELECT count(*) FROM sift._test_f2_partitions('base_idx') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base_idx', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base_idx') p
CROSS JOIN LATERAL sift._test_f2_compact('base_idx', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('base_idx', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

CREATE INDEX summary_idx ON facts USING sift_preagg (kind) INCLUDE (amount)
WITH (granularity = 'granule', refresh = 'manual') WHERE k >= 1000 AND k < 2000;

SELECT 'v3_caps', f.major, f.minor,
	(m.compat_flags & (1::bigint << 30)) <> 0,
	(m.compat_flags & (1::bigint << 17)) = 0
FROM sift.index_format('summary_idx') f, sift._test_f2_meta_caps('summary_idx') m;

DO $$
DECLARE
	flags bigint;
BEGIN
	SELECT compat_flags INTO flags FROM sift._test_f2_meta_caps('summary_idx');
	BEGIN
		PERFORM pg_temp.require_compat('summary_idx', flags & ~(1::bigint << 30));
		RAISE EXCEPTION 'expected compat refusal for missing bit 30';
	EXCEPTION WHEN feature_not_supported THEN
		NULL;
	END;
END;
$$;
SELECT 'compat_refusal', true;

\set q1 'SELECT kind, sum(amount) FROM facts WHERE k >= 1000 AND k < 2000 GROUP BY kind'
SELECT is_v3, levels, nleaves FROM pg_temp.v3_state('summary_idx') \gset l1_
SELECT pg_temp.derived_uses(pg_temp.derived_plan(:'q1'), 'summary_idx') AS used \gset p1_
SET plan_cache_mode = force_generic_plan;
PREPARE q1_stmt AS SELECT kind, sum(amount) FROM facts WHERE k >= 1000 AND k < 2000 GROUP BY kind;
EXECUTE q1_stmt \g /dev/null
SELECT * FROM pg_temp.ledger_work() \g /dev/null
EXECUTE q1_stmt \g /dev/null
SELECT 'level1_lookup', :'l1_is_v3'::bool, :'l1_levels'::int = 1, w.pages = 1, w.records <= 20,
	:'p1_used'::bool, pg_temp.exact_parity(:'q1')
FROM pg_temp.ledger_work() w;
DEALLOCATE q1_stmt;

DROP INDEX summary_idx;

-- 2. Multi-level V3 directory (64 partitions -> 4 leaves, height 2): O(log N) 1-page-per-level lookup (pages = 2)
INSERT INTO facts
SELECT p * 1000 + i, p * 1000 + i, i % 4, i
FROM generate_series(8, 63) p CROSS JOIN generate_series(1, 64) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
SELECT count(*) FROM sift._test_f2_partitions('base_idx') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base_idx', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base_idx') p
CROSS JOIN LATERAL sift._test_f2_compact('base_idx', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('base_idx', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

CREATE INDEX summary_win_idx ON facts USING sift_preagg (kind) INCLUDE (amount)
WITH (granularity = 'granule', refresh = 'manual') WHERE k >= 32000 AND k < 33000;

\set q_mid 'SELECT kind, sum(amount) FROM facts WHERE k >= 32000 AND k < 33000 GROUP BY kind'
SELECT is_v3, levels, nleaves FROM pg_temp.v3_state('summary_win_idx') \gset l2_
SELECT pg_temp.derived_uses(pg_temp.derived_plan(:'q_mid'), 'summary_win_idx') AS used \gset p2_
PREPARE q_mid_stmt AS SELECT kind, sum(amount) FROM facts WHERE k >= 32000 AND k < 33000 GROUP BY kind;
EXECUTE q_mid_stmt \g /dev/null
SELECT * FROM pg_temp.ledger_work() \g /dev/null
EXECUTE q_mid_stmt \g /dev/null
SELECT 'level2_lookup', :'l2_is_v3'::bool, :'l2_levels'::int = 2, :'l2_nleaves'::int >= 4,
	w.pages = 2, w.records <= 21, :'p2_used'::bool, pg_temp.exact_parity(:'q_mid')
FROM pg_temp.ledger_work() w;
DEALLOCATE q_mid_stmt;
RESET plan_cache_mode;

DROP INDEX summary_win_idx;

CREATE INDEX summary_idx ON facts USING sift_preagg (kind) INCLUDE (amount)
WITH (granularity = 'granule', refresh = 'manual');

-- 3. Path-local COW without rewriting unrelated siblings
SELECT * FROM pg_temp.bounds() \g /dev/null
INSERT INTO facts SELECT 1200 + i, 1200 + i, i % 4, 999 FROM generate_series(1, 200) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
SELECT count(*) FROM sift._test_f2_partitions('base_idx') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base_idx', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base_idx') p
CROSS JOIN LATERAL sift._test_f2_compact('base_idx', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('base_idx', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null
SELECT NOT busy FROM sift.maintain('summary_idx');
SELECT 'path_local_cow', s.is_v3, b.reused >= s.nleaves - 1,
	pg_temp.exact_parity(:'q1'),
	pg_temp.exact_parity(:'q_mid'),
	pg_temp.derived_clean('summary_idx')
FROM pg_temp.v3_state('summary_idx') s, pg_temp.bounds() b;

-- 4. Separated validated watermark and resume cursor during budgeted partial refresh
SELECT val_ver, val_cnt FROM pg_temp.v3_state('summary_idx') \gset pre_
INSERT INTO facts
SELECT p * 1000 + 500 + i, p * 1000 + 500 + i, i % 4, i * 3
FROM generate_series(0, 15) p CROSS JOIN generate_series(1, 32) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
SELECT count(*) FROM sift._test_f2_partitions('base_idx') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base_idx', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base_idx') p
CROSS JOIN LATERAL sift._test_f2_compact('base_idx', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('base_idx', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE p.l0_parts > 0 AND c.done \g /dev/null

SELECT more, busy FROM pg_temp.step('summary_idx', 10, 67108863) \gset mid_
-- MORE checkpoint keeps :pre_val_cnt validated epochs plus the one source the claim settled.
SELECT 'separated_cursor', :'mid_more'::bool, NOT :'mid_busy'::bool,
	s.is_v3, s.val_ver = :pre_val_ver, s.val_cnt = :pre_val_cnt + 1, s.res_gen > 0
FROM pg_temp.v3_state('summary_idx') s;

SELECT NOT busy FROM sift.maintain('summary_idx');
SELECT 'resumed_done', s.is_v3, s.val_ver > :pre_val_ver, s.val_cnt >= 64,
	s.res_gen = 0, s.res_gran = 0,
	pg_temp.exact_parity('SELECT kind, sum(amount) FROM facts GROUP BY kind ORDER BY kind'),
	pg_temp.derived_clean('summary_idx')
FROM pg_temp.v3_state('summary_idx') s;

-- 5. Isolated transitional Format 2.0 / 2.1 / 2.2 readers and monotonic upgrade back to 2.3
SELECT count(*) FROM sift._test_f2_partitions('base_idx') p
CROSS JOIN LATERAL sift._test_f2_compact('base_idx', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('base_idx', p.part_id, p.key_lo))) c
WHERE p.nparts > 1 AND c.done \g /dev/null
CREATE INDEX detail_idx ON facts USING sift_proj (kind, id) WITH (refresh = 'manual');
\set q_proj 'SELECT kind, id FROM facts WHERE kind = 2 ORDER BY kind, id'

SELECT pg_temp.ledger_format('detail_idx', 20) AS fmt \gset d20_
SELECT 'legacy_20', :'d20_fmt'::int,
	(m.compat_flags & (1::bigint << 30)) = 0,
	pg_temp.exact_parity(:'q_proj'),
	pg_temp.derived_clean('detail_idx')
FROM sift._test_f2_meta_caps('detail_idx') m;
SELECT NOT busy FROM sift.maintain('detail_idx');
SELECT 'upgrade_20_to_23', pg_temp.ledger_format('detail_idx'),
	s.is_v3, (m.compat_flags & (1::bigint << 30)) <> 0,
	pg_temp.exact_parity(:'q_proj')
FROM pg_temp.v3_state('detail_idx') s, sift._test_f2_meta_caps('detail_idx') m;

SELECT pg_temp.ledger_format('detail_idx', 21) AS fmt \gset d21_
SELECT 'legacy_21', :'d21_fmt'::int,
	(m.compat_flags & (1::bigint << 30)) = 0,
	(m.compat_flags & (1::bigint << 17)) <> 0,
	pg_temp.exact_parity(:'q_proj'),
	pg_temp.derived_clean('detail_idx')
FROM sift._test_f2_meta_caps('detail_idx') m;
SELECT NOT busy FROM sift.maintain('detail_idx');
SELECT 'upgrade_21_to_23', pg_temp.ledger_format('detail_idx'),
	s.is_v3, (m.compat_flags & (1::bigint << 30)) <> 0,
	pg_temp.exact_parity(:'q_proj')
FROM pg_temp.v3_state('detail_idx') s, sift._test_f2_meta_caps('detail_idx') m;

SELECT pg_temp.ledger_format('detail_idx', 22) AS fmt \gset d22_
SELECT 'legacy_22', :'d22_fmt'::int,
	(m.compat_flags & (1::bigint << 30)) = 0,
	(m.compat_flags & (1::bigint << 17)) <> 0,
	pg_temp.exact_parity(:'q_proj'),
	pg_temp.derived_clean('detail_idx')
FROM sift._test_f2_meta_caps('detail_idx') m;
SELECT NOT busy FROM sift.maintain('detail_idx');
SELECT 'upgrade_22_to_23', pg_temp.ledger_format('detail_idx'),
	s.is_v3, (m.compat_flags & (1::bigint << 30)) <> 0,
	pg_temp.exact_parity(:'q_proj')
FROM pg_temp.v3_state('detail_idx') s, sift._test_f2_meta_caps('detail_idx') m;

-- Also verify transitional 2.2 keyed preaggregate cursor read and upgrade to 2.3
SELECT pg_temp.ledger_format('summary_idx', 22) AS fmt \gset p22_
SELECT 'preagg_legacy_22', :'p22_fmt'::int,
	(m.compat_flags & (1::bigint << 30)) = 0,
	pg_temp.exact_parity(:'q_mid'),
	pg_temp.derived_clean('summary_idx')
FROM sift._test_f2_meta_caps('summary_idx') m;
SELECT NOT busy FROM sift.maintain('summary_idx');
SELECT 'preagg_upgrade_22_to_23', pg_temp.ledger_format('summary_idx'),
	s.is_v3, (m.compat_flags & (1::bigint << 30)) <> 0,
	pg_temp.exact_parity(:'q_mid')
FROM pg_temp.v3_state('summary_idx') s, sift._test_f2_meta_caps('summary_idx') m;

-- Root-only validation watermark update reuses all V3 child branches without rewriting leaves
DELETE FROM facts WHERE id = 20001;
VACUUM (FREEZE, INDEX_CLEANUP ON) facts;
SELECT NOT busy FROM sift.maintain('detail_idx');
SELECT 'root_only_validate', s.is_v3, pg_temp.exact_parity(:'q_proj'), pg_temp.derived_clean('detail_idx')
FROM pg_temp.v3_state('detail_idx') s;

SELECT 'v3_owners', bool_and(backend_visits > 0) AND count(*) = 5
FROM sift._test_phases()
WHERE phase_id = 'col.derived.v3' AND unit = 'count' AND resource_id IN (
	'cursor_leaf_bsearch.visits',
	'v3_branch_summary.visits',
	'v3_check_branch.visits',
	'v3_cursor_find.visits',
	'v3_read_root_branches.visits');

DROP TABLE facts;
DROP EXTENSION pg_sift_test, pg_sift;
