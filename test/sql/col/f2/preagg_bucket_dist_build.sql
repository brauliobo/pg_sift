-- Analytics R3 preagg build verification (F2-first, 100% domain-neutral):
--   1) bucket_dist prioritizes key_order lead / scope member column (entity_id) over lower-card columns
--   2) buckets-declared cubes (bin_meas != 0) are exempt from the 4% shared element budget (100% granule retention, no mid-part dropoff)
--   3) SIFT_PREAGG_MAX_CUBES = 16 prevents starvation on schemas with maps + 3-dim list + notes + row dims
--   4) 3-dim buckets list emits prefix 2-dim (d0, d1) SIFT_PCUBE_PER_FACT cube
--   5) (deleted_at_nullflag, #key) 2-dim map cube keeps edist / ndistinct and preserves exact parity
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET sift.agg_force = on;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO r;
	RETURN r;
END $$;

CREATE FUNCTION explain_agg(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
		preagg int := 0;
		two int := 0;
		scan int := 0;
		scope_sum bool := false;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		preagg := preagg + coalesce(substring(l from '(\d+) answered from stored aggregates')::int, 0);
		two := two + coalesce(substring(l from 'Pre-Aggregated Granules: (\d+)')::int, 0);
		scan := scan + coalesce(substring(l from 'Granules: (\d+) scanned')::int, 0);
		IF l LIKE '%Scope Source: Stored summary%' THEN
			scope_sum := true;
		END IF;
	END LOOP;
	RETURN format('preagg=%s two=%s scan=%s scope=%s', preagg, two, scan, scope_sum);
END $$;

CREATE FUNCTION check_q(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; st text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	a := answer(q);
	st := explain_agg(q);
	SET LOCAL sift.enable_agg = off;
	b := answer(q);
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFF' ELSE 'same' END) || ' ' || st;
END $$;

CREATE TABLE entity_clusters (
	id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
	entity_id bigint NOT NULL,
	cluster_id bigint NOT NULL,
	deleted_at timestamptz
);
CREATE UNIQUE INDEX entity_clusters_active_pairs
	ON entity_clusters (entity_id, cluster_id)
	WHERE deleted_at IS NULL;

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	src_id int NOT NULL,
	prod_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	region_code text NOT NULL,
	comp boolean NOT NULL,
	kind text NOT NULL,
	doc jsonb NOT NULL,
	notes jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO entity_clusters (entity_id, cluster_id)
SELECT e, ((e - 1) / 4) + 1 FROM generate_series(1, 36) e;

-- 65,536 rows ordered by (entity_id, event_date):
--   - entity_id has 32 distinct values, while comp (2), kind (3), prod_id (3), src_id (4) are lower globally
--   - entries[] has 3 items where item 1 and item 3 share (cat, sub) with different pol & scores (tests exact per_fact AVG)
--   - deleted_at is sparse (~0.2% non-null) so deleted_at_nullflag row and (deleted_at_nullflag, #key) map cubes are built
INSERT INTO facts
SELECT
	g,
	((g - 1) / 2048) + 1,
	((g - 1) % 4) + 1,
	((g - 1) % 3) + 1,
	DATE '2025-01-01' + ((g - 1) % 365),
	CASE WHEN g % 512 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00Z' ELSE NULL END,
	(ARRAY['US', 'GB', 'DE', 'BR'])[1 + (g % 4)],
	(g % 2 = 0),
	(ARRAY['a', 'b', 'c'])[1 + (g % 3)],
	format('{"overall":%s,"overall_sub":%s,"metric1":%s}',
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		round((3.5 + ((g * 3) % 65) * 0.1)::numeric, 1),
		round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb,
	'[{"kind":"note"}]'::jsonb,
	format(
		'{"lang":"%s","mapped":"%s","entries":[{"cat":"%s","sub":"%s","pol":"%s","score":%s},{"cat":"%s","sub":"%s","pol":"%s","score":%s},{"cat":"%s","sub":"%s","pol":"%s","score":%s}]}',
		(ARRAY['en', 'es', 'de'])[1 + (g % 3)],
		CASE WHEN g % 2 = 0 THEN 'yes' ELSE 'no' END,
		(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + (g % 4)],
		(ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + (g % 3)],
		'pos',
		round((8.0 + (g % 21) * 0.1)::numeric, 1),
		(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + ((g + 1) % 4)],
		(ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + ((g + 1) % 3)],
		CASE WHEN ((g + 2) % 10) >= 6 THEN 'pos' WHEN ((g + 2) % 10) <= 2 THEN 'neg' ELSE 'neu' END,
		round((4.5 + ((g * 3) % 55) * 0.1)::numeric, 1),
		(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + (g % 4)],
		(ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + (g % 3)],
		'neg',
		round((4.0 + (g % 21) * 0.1)::numeric, 1)
	)::jsonb
FROM generate_series(1, 65536) g; -- 65536 rows fills 25 full granules to verify multi-granule preagg cube retention and budget exemption

VACUUM (FREEZE, ANALYZE) facts;
VACUUM (FREEZE, ANALYZE) entity_clusters;

CREATE INDEX facts_cluster_col ON facts USING sift_col (
	id, entity_id, src_id, prod_id, event_date, deleted_at,
	region_code, comp, kind, doc, notes, items
) WITH (
	preagg = 'cube(deleted_at)',
	key_order = 'entity_id, event_date',
	paths     = 'doc.* float8, notes[]{kind text}, items.lang astext, items.mapped astext, items.entries[]{cat astext, sub astext, pol astext, score float8}',
	buckets   = 'doc.*: [6.0, 8.0]; items.entries[].score: [6.0, 8.0]',
	scope     = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(3)'
);

SELECT count(*) AS granules, bool_and(has_preagg) AS all_have_preagg
FROM sift.col_granules('facts_cluster_col');

SELECT sum(preagg_bytes) > 0 AS has_preagg_bytes FROM sift.parts('facts_cluster_col');

-- A0: map_preagg retains all granules (no mid-part dropoff) and exact PG parity
SELECT check_q($$
	SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	       round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
	       count(*) AS n_rows,
	       count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi,
	       count(*) FILTER (WHERE (r.value #>> '{}')::float8 <= 6.0) AS n_le6,
	       count(*) FILTER (WHERE (r.value #>> '{}')::float8 > 6.0 AND (r.value #>> '{}')::float8 < 8.0) AS n_mid
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	WHERE (r.key = 'overall' OR r.key LIKE 'overall_%')
	GROUP BY 1, 2
$$) AS a0_all_granules;

-- A-ENT: bucket_dist prioritized entity_id (key_order lead + scope member) for COUNT(DISTINCT entity_id)
SELECT check_q($$
	SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	       count(DISTINCT f.entity_id) AS n_ent,
	       count(DISTINCT f.entity_id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_ent_hi,
	       count(*) FILTER (WHERE (r.value #>> '{}')::float8 <= 6.0) AS n_le6
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	WHERE (r.key = 'overall' OR r.key LIKE 'overall_%')
	GROUP BY 1, 2
$$) AS a_ent_all_granules;

-- C0: 1-dim list two_preagg retains all granules + COUNT(DISTINCT entity_id) via bucket_dist
SELECT check_q($$
	WITH per_fact AS (
		SELECT f.id, f.entity_id, e->>'cat' AS cat, avg((e->>'score')::float8) AS score
		FROM facts f CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
		GROUP BY 1, 2, 3
	)
	SELECT cat, round(avg(score)::numeric, 6) AS avg_s, count(*) AS n_facts,
	       count(DISTINCT entity_id) AS n_ent,
	       count(*) FILTER (WHERE score >= 8.0) AS n_hi,
	       count(*) FILTER (WHERE score <= 6.0) AS n_le6,
	       count(*) FILTER (WHERE score > 6.0 AND score < 8.0) AS n_mid
	FROM per_fact GROUP BY 1
$$) AS c0_1dim_all_granules;

-- C2: prefix 2-dim (cat, sub) SIFT_PCUBE_PER_FACT cube answers 2-dim per_fact AVG + buckets + COUNT(DISTINCT entity_id) on all granules
SELECT check_q($$
	WITH per_fact AS (
		SELECT f.id, f.entity_id, e->>'cat' AS cat, e->>'sub' AS sub, avg((e->>'score')::float8) AS score
		FROM facts f CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
		GROUP BY 1, 2, 3, 4
	)
	SELECT cat, sub, round(avg(score)::numeric, 6) AS avg_s, count(*) AS n_facts,
	       count(DISTINCT entity_id) AS n_ent,
	       count(*) FILTER (WHERE score >= 8.0) AS n_hi,
	       count(*) FILTER (WHERE score <= 6.0) AS n_le6,
	       count(*) FILTER (WHERE score > 6.0 AND score < 8.0) AS n_mid
	FROM per_fact GROUP BY 1, 2
$$) AS c2_prefix_all_granules;

-- C3: 3-dim (cat, sub, pol) cube is still retained alongside prefix (cat, sub) on all granules
SELECT check_q($$
	WITH per_fact AS (
		SELECT f.id, e->>'cat' AS cat, e->>'sub' AS sub, e->>'pol' AS pol, avg((e->>'score')::float8) AS score
		FROM facts f CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
		GROUP BY 1, 2, 3, 4
	)
	SELECT cat, sub, pol, round(avg(score)::numeric, 6) AS avg_s, count(*) AS n_facts,
	       count(*) FILTER (WHERE score >= 8.0) AS n_hi
	FROM per_fact GROUP BY 1, 2, 3
$$) AS c3_all_granules;

-- B0 + deleted_at IS NULL parity (scope summary + sparse deleted_at_nullflag map cube with edist)
SELECT check_q($$
	SELECT round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
	       count(DISTINCT f.id) AS n_rows,
	       count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi,
	       count(*) FILTER (WHERE (f.doc->>'overall')::float8 < 6.0) AS n_lt6
	FROM facts f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
$$) AS b0_scope_parity;

SELECT check_q($$
	SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	       count(DISTINCT f.entity_id) AS n_ent,
	       count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	WHERE f.deleted_at IS NULL
	  AND (r.key = 'overall' OR r.key LIKE 'overall_%')
	GROUP BY 1, 2
$$) AS a_del_nullflag_parity;

-- Part join (sift_preagg_v2_join): append 8,192 rows, compact, and verify all granules retain exempt buckets cubes
INSERT INTO facts
SELECT
	g,
	((g - 1) / 2048) + 1,
	((g - 1) % 4) + 1,
	((g - 1) % 3) + 1,
	DATE '2025-01-01' + ((g - 1) % 365),
	CASE WHEN g % 512 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00Z' ELSE NULL END,
	(ARRAY['US', 'GB', 'DE', 'BR'])[1 + (g % 4)],
	(g % 2 = 0),
	(ARRAY['a', 'b', 'c'])[1 + (g % 3)],
	format('{"overall":%s,"overall_sub":%s,"metric1":%s}',
		round((4.0 + (g % 61) * 0.1)::numeric, 1),
		round((3.5 + ((g * 3) % 65) * 0.1)::numeric, 1),
		round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb,
	'[{"kind":"note"}]'::jsonb,
	format(
		'{"lang":"%s","mapped":"%s","entries":[{"cat":"%s","sub":"%s","pol":"%s","score":%s},{"cat":"%s","sub":"%s","pol":"%s","score":%s},{"cat":"%s","sub":"%s","pol":"%s","score":%s}]}',
		(ARRAY['en', 'es', 'de'])[1 + (g % 3)],
		CASE WHEN g % 2 = 0 THEN 'yes' ELSE 'no' END,
		(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + (g % 4)],
		(ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + (g % 3)],
		'pos',
		round((8.0 + (g % 21) * 0.1)::numeric, 1),
		(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + ((g + 1) % 4)],
		(ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + ((g + 1) % 3)],
		CASE WHEN ((g + 2) % 10) >= 6 THEN 'pos' WHEN ((g + 2) % 10) <= 2 THEN 'neg' ELSE 'neu' END,
		round((4.5 + ((g * 3) % 55) * 0.1)::numeric, 1),
		(ARRAY['cat_a', 'cat_b', 'cat_c', 'cat_d'])[1 + (g % 4)],
		(ARRAY['sub_1', 'sub_2', 'sub_3'])[1 + (g % 3)],
		'neg',
		round((4.0 + (g % 21) * 0.1)::numeric, 1)
	)::jsonb
FROM generate_series(65537, 73728) g;

VACUUM (FREEZE, ANALYZE) facts;
SELECT sift.merge('facts_cluster_col', true) >= 0 AS compacted;

SELECT check_q($$
	SELECT split_part(r.key, '_', 1) AS k1, nullif(split_part(r.key, '_', 2), '') AS k2,
	       count(DISTINCT f.entity_id) AS n_ent,
	       count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi
	FROM facts f
	CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
	WHERE (r.key = 'overall' OR r.key LIKE 'overall_%')
	GROUP BY 1, 2
$$) AS a_ent_joined_granules;

SELECT check_q($$
	WITH per_fact AS (
		SELECT f.id, f.entity_id, e->>'cat' AS cat, e->>'sub' AS sub, avg((e->>'score')::float8) AS score
		FROM facts f CROSS JOIN LATERAL jsonb_array_elements(f.items->'entries') AS e
		GROUP BY 1, 2, 3, 4
	)
	SELECT cat, sub, round(avg(score)::numeric, 6) AS avg_s, count(*) AS n_facts,
	       count(DISTINCT entity_id) AS n_ent,
	       count(*) FILTER (WHERE score >= 8.0) AS n_hi
	FROM per_fact GROUP BY 1, 2
$$) AS c2_joined_granules;

CREATE TABLE enum_facts (id int PRIMARY KEY, entity_id int NOT NULL, doc jsonb NOT NULL)
	WITH (autovacuum_enabled = false);
CREATE FUNCTION pg_temp.enum_doc(pol text, i int) RETURNS jsonb LANGUAGE sql AS $$
	SELECT jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object('cat', 'c' || (i % 6), 'pol', pol, 'score', 7.0)))
$$;
INSERT INTO enum_facts
SELECT i, 1 + (i - 1) / 4096, pg_temp.enum_doc((ARRAY['pos', 'neg'])[1 + i % 2], i)
FROM generate_series(1, 25000) i;
VACUUM (FREEZE, ANALYZE) enum_facts;
CREATE INDEX enum_facts_idx ON enum_facts USING sift_col (id, entity_id, doc)
WITH (key_order = 'entity_id, id', paths = 'doc.items[]{cat astext, pol astext, score float8}',
      buckets = 'doc.items[].score: [6.0, 8.0]');

CREATE TEMP VIEW enum_counts AS
WITH per_fact AS (
	SELECT f.id, i.cat,
	       count(f.id) FILTER (WHERE i.pol = 'neg') AS neg,
	       count(f.id) FILTER (WHERE i.pol = 'neu') AS neu,
	       count(f.id) FILTER (WHERE i.pol = 'pos') AS pos,
	       count(f.id) FILTER (WHERE i.pol = 'mixed') AS mixed,
	       count(f.id) FILTER (WHERE i.pol = 'unknown') AS unknown
	FROM enum_facts f
	CROSS JOIN LATERAL (SELECT * FROM jsonb_to_recordset(f.doc -> 'items') AS i(cat text, pol text, score float8)
		WHERE i.score IS NOT NULL) i
	GROUP BY f.id, i.cat
)
SELECT cat, sum(neg) AS neg, sum(neu) AS neu, sum(pos) AS pos, sum(mixed) AS mixed, sum(unknown) AS unknown
FROM per_fact GROUP BY cat;

-- The sorted union moves pos from code 1 to code 2 in both input dictionaries.
INSERT INTO enum_facts
SELECT i, 5, pg_temp.enum_doc((ARRAY['neu', 'pos'])[1 + i % 2], i)
FROM generate_series(25001, 25500) i;
VACUUM (FREEZE, ANALYZE) enum_facts;
SELECT sift.col_maintain('enum_facts_idx') AS maintained;
SELECT sift.col_merge('enum_facts_idx', true) > 0 AS merged;
SELECT count(*) = 0 AS enum_union_clean FROM sift.check('enum_facts_idx', true);
SELECT check_q('SELECT * FROM enum_counts') AS enum_union_parity;

-- The next union has five values and cannot retain the element enum cube.
INSERT INTO enum_facts
SELECT i, 5, pg_temp.enum_doc((ARRAY['mixed', 'unknown'])[1 + i % 2], i)
FROM generate_series(25501, 26000) i;
VACUUM (FREEZE, ANALYZE) enum_facts;
SELECT sift.col_maintain('enum_facts_idx') AS maintained;
SELECT sift.col_merge('enum_facts_idx', true) > 0 AS merged;
SELECT count(*) = 0 AS enum_overflow_clean FROM sift.check('enum_facts_idx', true);
SELECT check_q('SELECT * FROM enum_counts') AS enum_overflow_parity;
DROP VIEW enum_counts;
DROP TABLE enum_facts;

DROP TABLE facts, entity_clusters;
DROP FUNCTION check_q(text), explain_agg(text), answer(text);
