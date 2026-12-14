\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE SCHEMA scope_compaction_lineage;
SET search_path = scope_compaction_lineage, public;

CREATE FUNCTION pg_temp.scope_stored(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE line text; txt text := '';
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) ' || q LOOP
		txt := txt || E'\n' || line;
	END LOOP;
	RETURN txt LIKE '%Scope Source: Stored summary%';
END $$;

CREATE TABLE groups_map (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id));
INSERT INTO groups_map SELECT i, i % 2 FROM generate_series(1, 128) i;

CREATE TABLE facts (id int, entity_id int, event_date date, kind int, amount int);
INSERT INTO facts SELECT i, (i % 128) + 1, date '2025-01-01' + (i % 30), i % 4, (i % 97) + 1
FROM generate_series(1, 512) i;
VACUUM (FREEZE, ANALYZE) facts, groups_map;

CREATE INDEX facts_base ON facts USING sift_col (id, entity_id, event_date, kind, amount)
	WITH (key_order = 'id', track_changes = 'ctid');

-- Produce two separate L1 parts P1 and P2 in facts_base.
INSERT INTO facts SELECT i, (i % 128) + 1, date '2025-02-01' + (i % 28), i % 4, (i % 89) + 1
FROM generate_series(513, 1024) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, sift._test_f2_compact('facts_base', 1, NULL, p.ids) \g /dev/null
VACUUM (FREEZE) facts;

CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
	WITH (base = 'facts_base', pairs = 'groups_map(entity_id, group_id)', dims = 'kind', measures = 'amount', refresh = 'manual');

SELECT $$SELECT kind, count(*), sum(amount)
	FROM facts JOIN groups_map USING (entity_id)
	WHERE group_id = 1 GROUP BY kind$$ AS q \gset
SELECT $$SELECT event_date, amount FROM facts
	WHERE entity_id IN (SELECT entity_id FROM groups_map WHERE group_id = 1)
	ORDER BY event_date DESC, amount DESC LIMIT 5$$ AS topq \gset

SELECT 'baseline',
	(SELECT count(*) FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level > 0) = 2,
	pg_temp.derived_same(:'q'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'facts_scope'),
	pg_temp.derived_clean('facts_scope');

-- Case A: Pure compaction [P1, P2] -> Pnew (contiguous join).
WITH gens AS (SELECT array_agg(part_gen ORDER BY part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level > 0)
SELECT 'pure_compact', done, dead_dropped = 0
FROM gens, sift._test_f2_compact('facts_base', 1, NULL, gens.ids);

-- Immediately after compaction, live query still serves Stored summary.
SELECT 'pure_live',
	pg_temp.derived_same(:'q'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'facts_scope'),
	pg_temp.scope_stored(:'q');

-- Refresh must perform metadata-only handoff (zero fact decodes).
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('facts_scope') \gset
SELECT 'pure_handoff',
	s.granules = 0, s.row_decodes = 0, s.full = 0, s.last_mode = 'handoff',
	pg_temp.derived_same(:'q'), pg_temp.derived_same(:'topq'),
	pg_temp.scope_stored(:'q'),
	pg_temp.derived_clean('facts_scope')
FROM sift._test_f2_scope_build_stats(false) s;

-- Case B: Non-contiguous pure compaction [P_a, P_c] -> P_ac with P_b untouched in the middle.
INSERT INTO facts SELECT i, (i % 128) + 1, date '2025-03-01' + (i % 30), i % 4, (i % 73) + 1
FROM generate_series(1025, 1280) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, sift._test_f2_compact('facts_base', 1, NULL, p.ids) \g /dev/null
INSERT INTO facts SELECT i, (i % 128) + 1, date '2025-04-01' + (i % 30), i % 4, (i % 67) + 1
FROM generate_series(1281, 1536) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, sift._test_f2_compact('facts_base', 1, NULL, p.ids) \g /dev/null
VACUUM (FREEZE) facts;
SELECT * FROM sift.maintain('facts_scope') \gset

WITH ordered AS (
	SELECT part_gen, row_number() OVER (ORDER BY part_gen) AS rn
	FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level > 0
),
noncontig AS (SELECT array_agg(part_gen ORDER BY rn) AS ids FROM ordered WHERE rn IN (1, 3))
SELECT 'reloc_compact', done, dead_dropped = 0
FROM noncontig, sift._test_f2_compact('facts_base', 1, NULL, noncontig.ids);

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('facts_scope') \gset
SELECT 'reloc_handoff',
	s.granules = 0, s.row_decodes = 0, s.full = 0, s.last_mode = 'handoff',
	pg_temp.derived_same(:'q'), pg_temp.derived_same(:'topq'),
	pg_temp.scope_stored(:'q'),
	pg_temp.derived_clean('facts_scope')
FROM sift._test_f2_scope_build_stats(false) s;

-- Case C: Folded deletes replayed cleanly on standalone derived sift_scope.
DELETE FROM facts WHERE id % 17 = 0;
VACUUM (FREEZE) facts;
WITH gens AS (SELECT array_agg(part_gen ORDER BY part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level > 0)
SELECT 'del_compact', done, dead_dropped > 0
FROM gens, sift._test_f2_compact('facts_base', 1, NULL, gens.ids);

SELECT * FROM sift.maintain('facts_scope') \gset
SELECT 'folded_deletes',
	pg_temp.derived_same(:'q'), pg_temp.derived_same(:'topq'),
	pg_temp.scope_stored(:'q'),
	pg_temp.derived_clean('facts_scope');

-- Case D: Folded col-delta updates on sift_table replayed cleanly on standalone derived sift_scope.
CREATE TABLE tbl_facts USING sift_table AS
	SELECT id, entity_id, event_date, kind, amount FROM facts WHERE id <= 512;
VACUUM (FREEZE, ANALYZE) tbl_facts;
CREATE INDEX tbl_scope ON tbl_facts USING sift_scope (entity_id, event_date)
	WITH (pairs = 'groups_map(entity_id, group_id)', dims = 'kind', measures = 'amount', refresh = 'manual');
SELECT $$SELECT kind, count(*), sum(amount)
	FROM tbl_facts JOIN groups_map USING (entity_id)
	WHERE group_id = 1 GROUP BY kind$$ AS tq \gset
UPDATE tbl_facts SET amount = amount + 50 WHERE id % 19 = 0;
VACUUM (FREEZE) tbl_facts;
SELECT * FROM sift.maintain('tbl_scope') \gset
SELECT 'folded_updates',
	pg_temp.derived_same(:'tq'),
	pg_temp.scope_stored(:'tq'),
	pg_temp.derived_clean('tbl_scope');

DROP TABLE tbl_facts, facts, groups_map;
DROP SCHEMA scope_compaction_lineage;
DROP EXTENSION pg_sift_test, pg_sift;
