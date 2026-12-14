\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '64MB';
SET max_parallel_maintenance_workers = 0;

-- Exact EXCEPT ALL parity helper against stock PostgreSQL sequential scan.
CREATE FUNCTION pg_temp.except_all_zero(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	cnt bigint;
	sift_rows text[];
	pg_rows text[];
BEGIN
	EXECUTE format('SELECT array_agg(r::text ORDER BY r::text) FROM (%s) r', q) INTO sift_rows;
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	PERFORM set_config('enable_indexonlyscan', 'off', true);
	EXECUTE format('SELECT array_agg(r::text ORDER BY r::text) FROM (%s) r', q) INTO pg_rows;
	PERFORM set_config('enable_indexscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	PERFORM set_config('enable_indexonlyscan', 'on', true);
	SELECT count(*) INTO cnt FROM (
		(SELECT unnest(coalesce(sift_rows, ARRAY[]::text[])) EXCEPT ALL SELECT unnest(coalesce(pg_rows, ARRAY[]::text[])))
		UNION ALL
		(SELECT unnest(coalesce(pg_rows, ARRAY[]::text[])) EXCEPT ALL SELECT unnest(coalesce(sift_rows, ARRAY[]::text[])))
	) d;
	RETURN cnt = 0;
END $$;

-- 1. Neutral domain schema: 4-partition facts + set dim_pairs + multiset dim_mappings
CREATE TABLE facts (id int, part_id int, member int, day date, kind int, score int);
CREATE TABLE dim_pairs (member int NOT NULL, grp int NOT NULL, PRIMARY KEY (member, grp));
CREATE TABLE dim_mappings (member int NOT NULL, grp int NOT NULL);
CREATE INDEX dim_mappings_ix ON dim_mappings (member, grp);

-- 4,000 sequential members in dim_pairs:
--   grp 1: members 1..20 (with facts) + members 101..2500 (pair-only)
--   grp 2..16: members 2501..4000 (control groups)
INSERT INTO dim_pairs SELECT i, 1 FROM generate_series(1, 20) i;
INSERT INTO dim_pairs SELECT i, 1 FROM generate_series(101, 2500) i;
INSERT INTO dim_pairs SELECT i, 2 + (i - 2501) % 15 FROM generate_series(2501, 4000) i;

-- 4,000 members with 4x duplicate multiplicity in dim_mappings (16,000 pairs)
INSERT INTO dim_mappings
SELECT m, g FROM (
	SELECT i AS m, 1 AS g FROM generate_series(1, 20) i
	UNION ALL
	SELECT i, 1 FROM generate_series(101, 2500) i
	UNION ALL
	SELECT i, 2 + (i - 2501) % 15 FROM generate_series(2501, 4000) i
) base, generate_series(1, 4) rep;

-- Facts across 4 partitions:
--   part 1: members 1..20 (200 rows) + pair-less members 4001..4020 (200 rows, no logical pair initially)
--   part 2..4: control members 2501..2650 (6,000 rows)
INSERT INTO facts
SELECT i, 1, 1 + (i - 1) % 20, date '2025-01-01' + i % 60, i % 3, i % 17
FROM generate_series(1, 200) i;
INSERT INTO facts
SELECT 1000 + i, 1, 4001 + (i - 1) % 20, date '2025-01-01' + i % 60, i % 3, i % 13
FROM generate_series(1, 200) i;
INSERT INTO facts
SELECT 2000 + i, 2 + (i - 1) % 3, 2501 + (i - 1) % 150, date '2025-01-01' + i % 60, i % 3, i % 19
FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) facts, dim_pairs, dim_mappings;

-- 2. Verify compact PairCheckpointV2 (0x041F) size vs rc7 and physical postings (0x0420)
CREATE INDEX facts_set_col ON facts USING sift_col (id, part_id, member, day, kind, score)
	WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid',
		scope = 'grp: member -> dim_pairs(member, grp)');
CREATE INDEX facts_multi_col ON facts USING sift_col (id, part_id, member, day, kind, score)
	WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid',
		scope = 'grp: member -> dim_mappings(member, grp)');

-- rc7 SEC_SCOPE_MEMBER_KEYS raw bytes:
--   set (3920 members, 16 keys): 32 + 8*16 + 8*16 + 12*3920 = 47,328 B
--   multiset 4x (3920 members, 16 keys): 32 + 8*16 + 8*16 + 12*3920 + 4*(3920*5) = 125,728 B
SELECT 'compact ckpt v2 set',
	(regexp_match(info, 'pair_ckpt_v2:([0-9]+)'))[1]::bigint > 0,
	(regexp_match(info, 'pair_ckpt_v2:([0-9]+)'))[1]::bigint * 4 < 47328,
	(regexp_match(info, 'member_postings:([0-9]+)'))[1]::bigint > 0
FROM (SELECT sift._test_f2_scope_info('facts_set_col', 0) AS info) s;

SELECT 'compact ckpt v2 multiset',
	(regexp_match(info, 'pair_ckpt_v2:([0-9]+)'))[1]::bigint > 0,
	(regexp_match(info, 'pair_ckpt_v2:([0-9]+)'))[1]::bigint * 6 < 125728,
	(regexp_match(info, 'member_postings:([0-9]+)'))[1]::bigint > 0
FROM (SELECT sift._test_f2_scope_info('facts_multi_col', 0) AS info) s;

SELECT (regexp_match(sift._test_f2_scope_info('facts_set_col', 0), 'member_postings:([0-9]+)'))[1]::bigint AS set_mpost_before \gset

SELECT $$SELECT kind, count(*), sum(score), min(score), max(score) FROM facts
WHERE member IN (SELECT member FROM dim_pairs WHERE grp = 1) GROUP BY kind$$ AS q_set_1,
$$SELECT kind, count(*), sum(score), min(score), max(score) FROM facts
WHERE member IN (SELECT member FROM dim_pairs WHERE grp = 5) GROUP BY kind$$ AS q_set_5,
$$SELECT f.kind, count(*), sum(f.score) FROM facts f
JOIN dim_mappings m ON m.member = f.member WHERE m.grp = 1 GROUP BY f.kind$$ AS q_multi_1,
$$SELECT f.kind, count(*), sum(f.score) FROM facts f
JOIN dim_mappings m ON m.member = f.member WHERE m.grp = 5 GROUP BY f.kind$$ AS q_multi_5 \gset

-- 3. Set streaming iterator diff under journal overflow (>2,048 pair edits)
--    + assign previously pair-less members (4001..4010) to grp 1 via postings.
DELETE FROM dim_pairs WHERE grp = 1 AND member BETWEEN 101 AND 2200;
INSERT INTO dim_pairs SELECT i, 1 FROM generate_series(4001, 4010) i;
SELECT c.oid::regclass AS set_journal
FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_am am ON am.oid = c.relam
WHERE i.indrelid = 'dim_pairs'::regclass AND am.amname = 'sift_col' \gset
REINDEX INDEX :set_journal;

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT sift._test_f2_scope_refresh('facts_set_col', true) > 0 AS set_refreshed \gset
SELECT 'set stream diff + postings', :'set_refreshed'::bool, s.full = 0,
	(regexp_match(sift._test_f2_scope_info('facts_set_col', 0), 'member_postings:([0-9]+)'))[1]::bigint = :set_mpost_before,
	pg_temp.except_all_zero(:'q_set_1'),
	pg_temp.except_all_zero(:'q_set_5'),
	NOT EXISTS (SELECT FROM sift.check('facts_set_col', true))
FROM sift._test_f2_scope_build_stats(false) s;

-- 4. Multiset streaming iterator diff under journal overflow (>2,048 pair edits)
--    Change multiplicity on grp 1 (delete 2,100 rows + insert 15 duplicate rows) while control groups stay untouched.
DELETE FROM dim_mappings WHERE grp = 1 AND member BETWEEN 101 AND 625;
INSERT INTO dim_mappings SELECT i, 1 FROM generate_series(1, 15) i;
SELECT c.oid::regclass AS multi_journal
FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_am am ON am.oid = c.relam
WHERE i.indrelid = 'dim_mappings'::regclass AND am.amname = 'sift_col' \gset
REINDEX INDEX :multi_journal;

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT sift._test_f2_scope_refresh('facts_multi_col', true) > 0 AS multi_refreshed \gset
SELECT 'multiset stream diff', :'multi_refreshed'::bool, s.full = 0,
	pg_temp.except_all_zero(:'q_multi_1'),
	pg_temp.except_all_zero(:'q_multi_5'),
	NOT EXISTS (SELECT FROM sift.check('facts_multi_col', true))
FROM sift._test_f2_scope_build_stats(false) s;

-- 5. Standalone sift_scope index: streaming diff under journal overflow + EXCEPT ALL parity
CREATE INDEX facts_base ON facts USING sift_col (id, part_id, member, day, kind, score)
	WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid');
CREATE INDEX facts_scope ON facts USING sift_scope (member, day)
	WITH (base = 'facts_base', pairs = 'dim_pairs(member, grp)', dims = 'kind',
		measures = 'score', topk = '16', refresh = 'manual');

DELETE FROM dim_pairs WHERE grp = 1 AND member BETWEEN 2201 AND 2500;
INSERT INTO dim_pairs SELECT i, 1 FROM generate_series(4011, 4020) i;
REINDEX INDEX :set_journal;

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT busy FROM sift.maintain('facts_scope') \g /dev/null
SELECT 'standalone scope stream diff', s.full = 0,
	pg_temp.except_all_zero(:'q_set_1'),
	pg_temp.except_all_zero(:'q_set_5'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q_set_1'), 'facts_scope'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q_set_5'), 'facts_scope'),
	NOT EXISTS (SELECT FROM sift.check('facts_scope', true))
FROM sift._test_f2_scope_build_stats(false) s;

SELECT 'ckpt_v2_visits', count(*) = 43,
	bool_and(backend_visits > 0) FILTER (WHERE resource_id IN (
		'pair_iter_diff.visits', 'pck2_write_iter.visits', 'pck2_lookup.visits',
		'pck2_iter_open.visits', 'pck2_iter_next.visits', 'pck2_check.visits',
		'spm_iter_open.visits', 'spm_iter_next.visits', 'ckpt_diff_cb.visits',
		'mpost_finish.visits', 'mpost_lookup_parts.visits', 'mpost_refresh_merge.visits',
		'granules_hit.visits', 'mpost_hit_cb.visits'))
FROM sift._test_phases()
WHERE phase_id = 'scope.pair.ckpt_v2' AND unit = 'count' AND resource_id IN (
	'pair_iter_diff.visits', 'encode_member_grans.visits', 'find_coarse.visits',
	'mpost_build_layout.visits', 'mpost_finish.visits', 'mpost_local_to_global.visits',
	'mpost_note_coarse.visits', 'mpost_note_granule.visits', 'mpost_collect_pids.visits',
	'mpost_mw_push_block.visits', 'decode_member_grans.visits', 'decode_meta_part.visits',
	'decode_part_to_acc.visits', 'mpost_lookup_in_part.visits', 'mw_copy_part_verbatim.visits',
	'mpost_check.visits', 'mpost_lookup_parts.visits', 'mpost_merge_sources.visits',
	'mpost_refresh_merge.visits', 'spm_iter_close.visits', 'pck2_fetch_block_bytes.visits',
	'pck2_find_block.visits',
	'pck2_iter_close.visits', 'pck2_iter_next.visits', 'pck2_probe_close.visits',
	'pck2_probe_key_at.visits', 'pck2_decode_block.visits', 'pck2_probe_lower_bound.visits',
	'pck2_probe_member_at.visits', 'pck2_probe_ordinal_at.visits', 'route_iter_next.visits',
	'ent_route_iter_open.visits', 'pck2_check.visits', 'pck2_iter_open.visits',
	'pck2_lookup.visits', 'pck2_pairmap.visits', 'pck2_write_iter.visits',
	'spm_iter_open.visits', 'spm_iter_next.visits', 'stage_flush.visits',
	'granules_hit.visits', 'mpost_hit_cb.visits', 'ckpt_diff_cb.visits');

DROP TABLE facts, dim_pairs, dim_mappings;
DROP EXTENSION pg_sift_test, pg_sift;
