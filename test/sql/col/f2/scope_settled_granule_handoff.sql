\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE members (member int, grp int, PRIMARY KEY (member, grp));
INSERT INTO members SELECT i, i % 4 FROM generate_series(1, 64) i;
CREATE TABLE facts (id bigint, member int, day date, amount int) WITH (autovacuum_enabled = off);
CREATE INDEX facts_base ON facts USING sift_col (id, member, day, amount)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid', scope = 'g: member -> members(member, grp)');
SELECT sift._test_f2_split_many('facts_base', 1, NULL, 1, 1000) \g /dev/null
INSERT INTO facts SELECT p * 1000 + i, 1 + i % 64, date '2025-01-01' + i % 30, i % 7 FROM generate_series(0, 1) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts, members;

CREATE FUNCTION pg_temp.settle() RETURNS void LANGUAGE sql AS $$
	SELECT count(*) FROM sift._test_f2_partitions('facts_base') p WHERE p.has_slab AND sift._test_f2_slab_flush('facts_base', p.part_id, p.key_lo);
	SELECT count(*) FROM sift._test_f2_partitions('facts_base') p
	CROSS JOIN LATERAL sift._test_f2_compact('facts_base', p.part_id, p.key_lo,
		ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_base', p.part_id, p.key_lo) WHERE level = 0)) c
	WHERE p.l0_parts > 0 AND c.done;
	SELECT count(*) FROM sift._test_f2_partitions('facts_base') p
	CROSS JOIN LATERAL sift._test_f2_parts('facts_base', p.part_id, p.key_lo) x
	CROSS JOIN LATERAL sift._test_f2_compact('facts_base', p.part_id, p.key_lo, ARRAY[x.part_gen]) c
	WHERE x.level = 1 AND c.done;
$$;
CREATE FUNCTION pg_temp.merge_upper() RETURNS bool LANGUAGE sql AS $$
	SELECT c.done FROM (SELECT part_id, key_lo FROM sift._test_f2_partitions('facts_base') ORDER BY key_lo NULLS FIRST LIMIT 1 OFFSET 1) p
	CROSS JOIN LATERAL sift._test_f2_compact('facts_base', p.part_id, p.key_lo,
		ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_base', p.part_id, p.key_lo) WHERE level = 2)) c
$$;
CREATE FUNCTION pg_temp.slots() RETURNS text LANGUAGE sql AS $$
	SELECT format('slots %s live %s, rows %s', substring(sift._test_f2_scope_info('facts_base', 0) FROM 'granules=([0-9]+)'), v.live_granules,
		(SELECT sum(rows) FROM sift._test_f2_scope_keys('facts_base', 0)) = (SELECT count(*) FROM facts))
	FROM sift._test_f2_scope_v3_info('facts_base', 0) v
$$;
\set q 'SELECT m.grp, count(*), sum(amount) FROM facts f JOIN members m USING (member) GROUP BY m.grp'

SELECT pg_temp.settle() \g /dev/null
SELECT sift._test_f2_scope_refresh('facts_base', true) > 0 AS built \g /dev/null

-- Rows a transaction writes, compacts to the top level and summarizes before it commits: their part is unfrozen until a later merge settles it
SELECT 'before', pg_temp.slots();
BEGIN;
INSERT INTO facts SELECT i, 1 + i % 64, date '2025-01-01' + i % 30, i % 7 FROM generate_series(1300, 1315) i;
SELECT sift._test_f2_stage_flush('facts_base') \g /dev/null
SELECT pg_temp.settle() \g /dev/null
SELECT 'unfrozen part', bool_or(x.flags & 1 = 1) FROM sift._test_f2_partitions('facts_base') p, sift._test_f2_parts('facts_base', p.part_id, p.key_lo) x;
SELECT sift._test_f2_scope_refresh('facts_base', true) > 0 AS summarized \g /dev/null
COMMIT;
SELECT 'merged', pg_temp.merge_upper();
SELECT sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT sift._test_f2_scope_refresh('facts_base', true) > 0 AS refreshed \g /dev/null
SELECT 'handed off', pg_temp.slots(), decoded_rows_by_partition FROM sift._test_f2_scope_refresh_stats();
SELECT 'same', pg_temp.derived_same(:'q');

DROP TABLE facts, members;
DROP EXTENSION pg_sift_test, pg_sift;
