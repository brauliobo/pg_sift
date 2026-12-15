\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET maintenance_work_mem = '16MB';

CREATE SCHEMA rc9_dir_def;
SET search_path = rc9_dir_def, public;

CREATE FUNCTION pg_temp.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION pg_temp.except_all_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
BEGIN
	DROP TABLE IF EXISTS _on, _off;
	EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = on;
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM _on EXCEPT ALL SELECT * FROM _off)
		UNION ALL
		(SELECT * FROM _off EXCEPT ALL SELECT * FROM _on)
	) d;
	RETURN diff_cnt = 0;
END $$;

-- Permanent 256-granule (16,384 rows at f2_granule_rows=64) domain-neutral fixtures
CREATE TABLE dim_entities (
	entity_id int PRIMARY KEY,
	etype text NOT NULL
);
CREATE TABLE dim_mappings (
	id int PRIMARY KEY,
	etype text NOT NULL,
	cat text NOT NULL,
	sub text NOT NULL,
	mapped_cat text,
	mapped_sub text,
	scope_ids int[]
);
CREATE TABLE dim_pairs (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
);
CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	kind int NOT NULL,
	amount int NOT NULL,
	doc jsonb NOT NULL
);

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, cat, sub);

-- 256 referenced entities (1..256) + 1 unreferenced entity (999)
INSERT INTO dim_entities (entity_id, etype)
SELECT g, 't' || g FROM generate_series(1, 256) g;
INSERT INTO dim_entities VALUES (999, 't_unused');

-- 256 active mappings + 1 unreferenced mapping (999) + pre-seeded target mappings for entity/route-only edits
INSERT INTO dim_mappings (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids)
SELECT g, 't' || g, 'c' || g, 's0', 'mc' || g, 'ms' || g, '{}'::int[]
FROM generate_series(1, 256) g;
INSERT INTO dim_mappings VALUES (999, 't_unused', 'c_unused', 's0', 'mc_u', 'ms_u', '{}');
INSERT INTO dim_mappings VALUES (1001, 't1_ent', 'c1', 's0', 'mc1_ent', 'ms1_ent', '{}');
INSERT INTO dim_mappings VALUES (1003, 't3_alias', 'c3', 's0', 'mc3', 'ms3', '{}');

-- 256 entities partitioned into 64 scope groups
INSERT INTO dim_pairs (entity_id, group_id)
SELECT g, ((g - 1) % 64) + 1 FROM generate_series(1, 256) g;

-- Load 4 batches of 4,096 rows (64 granules each) = 16,384 rows (256 granules total) across 4 L1 parts.
-- Granule g (0..255) holds exclusively entity_id = g + 1.
INSERT INTO facts (id, entity_id, event_date, kind, amount, doc)
SELECT i,
       1 + (i - 1) / 64,
       DATE '2025-01-01' + ((i - 1) % 28),
       i % 4,
       (i % 97) + 1,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (1 + (i - 1) / 64), 'sub', 's0',
                            'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)
       ))
FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, dim_pairs, facts;

CREATE INDEX facts_base ON facts USING sift_col (id, entity_id, event_date, kind, amount, doc)
WITH (key_order = 'entity_id, event_date',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      preagg = 'off',
      track_changes = 'ctid');

-- Append 3 more L1 parts (64 granules each -> 4 L1 parts, 256 granules total)
INSERT INTO facts (id, entity_id, event_date, kind, amount, doc)
SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28), i % 4, (i % 97) + 1,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (1 + (i - 1) / 64), 'sub', 's0',
                            'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)))
FROM generate_series(4097, 8192) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL \g /dev/null

INSERT INTO facts (id, entity_id, event_date, kind, amount, doc)
SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28), i % 4, (i % 97) + 1,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (1 + (i - 1) / 64), 'sub', 's0',
                            'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)))
FROM generate_series(8193, 12288) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL \g /dev/null

INSERT INTO facts (id, entity_id, event_date, kind, amount, doc)
SELECT i, 1 + (i - 1) / 64, DATE '2025-01-01' + ((i - 1) % 28), i % 4, (i % 97) + 1,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (1 + (i - 1) / 64), 'sub', 's0',
                            'pol', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'score', (i % 5) + 1.0)))
FROM generate_series(12289, 16384) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL \g /dev/null
VACUUM (FREEZE, ANALYZE) facts;

SELECT $$entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.mapped$$ AS lookup \gset

CREATE INDEX facts_pa ON facts USING sift_preagg (entity_id)
WITH (base = 'facts_base', unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), per_fact',
      element_enum = 'pol', granularity = 'granule', refresh = 'manual',
      list_lookup = :'lookup');

CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
WITH (base = 'facts_base', pairs = 'dim_pairs(entity_id, group_id)',
      dims = 'kind', measures = 'amount', refresh = 'manual');

SELECT $$
WITH items AS NOT MATERIALIZED (
	SELECT f.id, f.entity_id, m.cat, m.sub, m.score
	FROM facts f
	JOIN dim_entities e ON e.entity_id = f.entity_id
	JOIN LATERAL (
		SELECT CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_cat ELSE lm.mapped_cat END AS cat,
		       CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_sub ELSE lm.mapped_sub END AS sub,
		       it.score
		FROM LATERAL (
			SELECT cat AS src_cat, sub AS src_sub, pol, score
			FROM jsonb_to_recordset(f.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
			WHERE it.score IS NOT NULL
		) it
		LEFT JOIN LATERAL (
			SELECT mapped_cat, mapped_sub
			FROM dim_mappings
			WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL
			  AND dim_mappings.etype = e.etype
			  AND dim_mappings.cat = it.src_cat
			  AND dim_mappings.sub = it.src_sub
			  AND NOT jsonb_exists(f.doc, 'mapped')
			LIMIT 1
		) lm ON true
	) m ON true
	WHERE m.cat IS NOT NULL
)
SELECT a.entity_id, a.cat, a.sub, round(avg(a.score)::numeric, 6) AS avg_score, count(DISTINCT a.id) AS total_n
FROM (SELECT id, entity_id, cat, sub, avg(score) AS score FROM items GROUP BY id, entity_id, cat, sub) a
GROUP BY 1, 2, 3
$$ AS pa_q \gset

SELECT $$SELECT kind, count(*), sum(amount)
	FROM facts JOIN dim_pairs USING (entity_id)
	WHERE group_id IN (1, 2) GROUP BY kind$$ AS scope_q \gset

SELECT 'baseline',
	(SELECT count(*) FROM sift.parts('facts_base') WHERE kind = 'immutable') >= 1,
	(SELECT sum(granules) FROM sift.parts('facts_base') WHERE kind = 'immutable') = 256,
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0,
	(SELECT dirty_granules FROM sift.status('facts_scope')) = 0,
	NOT EXISTS (SELECT 1 FROM sift.health() WHERE relation IN ('facts_pa'::regclass, 'facts_scope'::regclass) AND check_name = 'derived_lag'),
	(SELECT count(*) FROM sift.check('facts_pa')) = 0,
	(SELECT count(*) FROM sift.check('facts_scope')) = 0,
	pg_temp.except_all_parity(:'pa_q'),
	pg_temp.except_all_parity(:'scope_q');

SELECT manifest_version AS base_mv0 FROM sift._test_f2_meta('facts_base') \gset

-- 1. Unused lookup edits (entity 999 + mapping 999): base manifest unchanged, 0 dirty granules, no health lag
UPDATE dim_entities SET etype = 't_unused_2' WHERE entity_id = 999;
UPDATE dim_mappings SET mapped_cat = 'mc_u2' WHERE id = 999;
SELECT 'unused_lookup',
	(SELECT manifest_version FROM sift._test_f2_meta('facts_base')) = :base_mv0,
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0,
	NOT EXISTS (SELECT 1 FROM sift.health('facts_pa') WHERE check_name = 'derived_lag');
SELECT NOT busy FROM sift.maintain('facts_pa') \g /dev/null

-- 2. Entity lookup edit (1 granule out of 256) with base manifest unchanged
UPDATE dim_entities SET etype = 't1_ent' WHERE entity_id = 1;
SELECT 'entity_lookup_health',
	(SELECT manifest_version FROM sift._test_f2_meta('facts_base')) = :base_mv0,
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 1,
	EXISTS (SELECT 1 FROM sift.health('facts_pa')
	        WHERE check_name = 'derived_lag'
	          AND detail LIKE 'Derived index is behind lookup changes (entity: 1 dirty part(s), 1 dirty granule(s), ~%bytes to rewrite)');
SELECT NOT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT 'entity_lookup_after',
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0,
	NOT EXISTS (SELECT 1 FROM sift.health('facts_pa') WHERE check_name = 'derived_lag'),
	(SELECT count(*) FROM sift.check('facts_pa')) = 0,
	pg_temp.except_all_parity(:'pa_q');

-- 3. Mapping lookup edit (1 granule out of 256) with base manifest unchanged
UPDATE dim_mappings SET mapped_cat = 'mc2_map' WHERE etype = 't2' AND cat = 'c2' AND sub = 's0';
SELECT 'mapping_lookup_health',
	(SELECT manifest_version FROM sift._test_f2_meta('facts_base')) = :base_mv0,
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 1,
	EXISTS (SELECT 1 FROM sift.health('facts_pa')
	        WHERE check_name = 'derived_lag'
	          AND detail LIKE 'Derived index is behind lookup changes (mapping: 1 dirty part(s), 1 dirty granule(s), ~%bytes to rewrite)');
SELECT NOT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT 'mapping_lookup_after',
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0,
	NOT EXISTS (SELECT 1 FROM sift.health('facts_pa') WHERE check_name = 'derived_lag'),
	(SELECT count(*) FROM sift.check('facts_pa')) = 0,
	pg_temp.except_all_parity(:'pa_q');

-- 4. Route-only lookup edit (entity 3 switches etype to t3_alias mapping to identical mc3/ms3)
UPDATE dim_entities SET etype = 't3_alias' WHERE entity_id = 3;
SELECT 'route_only_health',
	(SELECT manifest_version FROM sift._test_f2_meta('facts_base')) = :base_mv0,
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 1,
	EXISTS (SELECT 1 FROM sift.health('facts_pa')
	        WHERE check_name = 'derived_lag'
	          AND detail LIKE 'Derived index is behind lookup changes (route-only: 1 dirty part(s), 1 dirty granule(s), ~%bytes to rewrite)');
SELECT NOT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT 'route_only_after',
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0,
	NOT EXISTS (SELECT 1 FROM sift.health('facts_pa') WHERE check_name = 'derived_lag'),
	(SELECT count(*) FROM sift.check('facts_pa')) = 0,
	pg_temp.except_all_parity(:'pa_q');

-- 5. Exact DV + lookup dirty granule union (overlapping granule 4 + granule 5 = 2 granules, not 3 or 256)
--    plus resumable cursor on facts_pa
DELETE FROM facts WHERE id = 200;
VACUUM (FREEZE) facts;
UPDATE dim_mappings SET mapped_cat = 'mc4_union' WHERE etype = 't4' AND cat = 'c4' AND sub = 's0';
UPDATE dim_mappings SET mapped_cat = 'mc5_union' WHERE etype = 't5' AND cat = 'c5' AND sub = 's0';
SELECT 'union_health',
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 2,
	EXISTS (SELECT 1 FROM sift.health('facts_pa')
	        WHERE check_name = 'derived_lag'
	          AND detail LIKE '%behind its base (1 dirty part(s), 2 dirty granule(s), ~%bytes to rewrite)');
SELECT more AS pa_resumed_more FROM pg_temp.budgeted_step('facts_pa', 10, 100000000) \gset
SELECT NOT busy FROM sift.maintain('facts_pa') \g /dev/null
SELECT 'union_after',
	:'pa_resumed_more'::bool,
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0,
	NOT EXISTS (SELECT 1 FROM sift.health('facts_pa') WHERE check_name = 'derived_lag'),
	(SELECT count(*) FROM sift.check('facts_pa')) = 0,
	pg_temp.except_all_parity(:'pa_q');

-- Catch up facts_scope after the delete, then add 2 fresh L1 parts for pure compaction
SELECT NOT busy FROM sift.maintain('facts_scope') \g /dev/null
INSERT INTO facts (id, entity_id, event_date, kind, amount, doc)
SELECT i, 1 + ((i - 1) % 32), DATE '2025-02-01' + (i % 10), i % 4, (i % 73) + 1,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (1 + ((i - 1) % 32)), 'sub', 's0', 'pol', 'pos', 'score', 3.0)))
FROM generate_series(20001, 20256) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL \g /dev/null

INSERT INTO facts (id, entity_id, event_date, kind, amount, doc)
SELECT i, 33 + ((i - 1) % 32), DATE '2025-02-11' + (i % 10), i % 4, (i % 73) + 1,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c' || (33 + ((i - 1) % 32)), 'sub', 's0', 'pol', 'pos', 'score', 3.0)))
FROM generate_series(20257, 20512) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL \g /dev/null
SELECT NOT busy FROM sift.maintain('facts_scope') \g /dev/null

-- 6. Combined scope: pure compact [last 2 clean L1 parts] + flush 1 new L1 part (1 granule) + concurrent pair edit
WITH ordered AS (
	SELECT part_gen, row_number() OVER (ORDER BY part_gen DESC) AS rn
	FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level > 0
),
pair_gens AS (SELECT array_agg(part_gen ORDER BY part_gen) AS ids FROM ordered WHERE rn <= 2)
SELECT 'scope_pure_compact', done, dead_dropped = 0
FROM pair_gens, sift._test_f2_compact('facts_base', 1, NULL, pair_gens.ids);

-- Flush 1 tiny new part (1 granule = 64 rows for entity_id = 1)
INSERT INTO facts (id, entity_id, event_date, kind, amount, doc)
SELECT i, 1, DATE '2025-03-01', i % 4, 10,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'c1', 'sub', 's0', 'pol', 'pos', 'score', 4.0)))
FROM generate_series(30001, 30064) i;
SELECT bool_or(sift._test_f2_slab_flush('facts_base', part_id, key_lo))
FROM sift._test_f2_partitions('facts_base') WHERE has_slab \g /dev/null
WITH p AS (SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('facts_base', 1, NULL) WHERE level = 0)
SELECT done FROM p, LATERAL sift._test_f2_compact('facts_base', 1, NULL, p.ids) WHERE p.ids IS NOT NULL \g /dev/null

-- Concurrent pair edit (1 member moved between groups 1 and 2)
UPDATE dim_pairs SET group_id = 2 WHERE entity_id = 1;

-- sift.health() must reflect bounded incremental dirty work (NOT 256+ granules of full table!)
SELECT 'scope_combined_health',
	(SELECT dirty_granules FROM sift.status('facts_scope')) BETWEEN 1 AND 16,
	EXISTS (SELECT 1 FROM sift.health('facts_scope')
	        WHERE check_name = 'derived_lag'
	          AND detail LIKE '%behind its base (%dirty part(s), %dirty granule(s), ~%bytes to rewrite)');

SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \g /dev/null
SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT sift._test_f2_scope_chunks_rewritten(true) \g /dev/null

-- Resumable budgeted step (pre-seeded step budget defers safely without corrupting state), then complete via maintain()
SELECT more AS scope_resumed_more FROM pg_temp.budgeted_step('facts_scope', 10, 1073741824) \gset
SELECT NOT busy FROM sift.maintain('facts_scope') \g /dev/null

SELECT 'scope_combined_refresh',
	:'scope_resumed_more'::bool,
	rs.full_builds = 0,
	rs.metadata_swaps >= 1,
	rs.lineage_events_replayed >= 1,
	bs.full = 0,
	sift._test_f2_scope_chunks_rewritten(false) > 0,
	sift._test_f2_scope_chunks_rewritten(false) < ps.total_chunks,
	ps.reused_chunks > 0,
	(SELECT dirty_granules FROM sift.status('facts_scope')) = 0,
	NOT EXISTS (SELECT 1 FROM sift.health('facts_scope') WHERE check_name = 'derived_lag'),
	(SELECT count(*) FROM sift.check('facts_scope')) = 0,
	(SELECT count(*) FROM sift.check('facts_base')) = 0,
	pg_temp.except_all_parity(:'scope_q')
FROM sift._test_f2_scope_refresh_stats(false) rs,
     sift._test_f2_scope_build_stats(false) bs,
     sift._test_f2_scope_pack_stats(false) ps;

DROP TABLE facts, dim_pairs, dim_mappings, dim_entities;
DROP SCHEMA rc9_dir_def;
DROP EXTENSION pg_sift_test, pg_sift;
