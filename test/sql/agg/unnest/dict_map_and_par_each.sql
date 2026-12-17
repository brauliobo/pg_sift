-- Dictionary-level split_part(key, '_', ...) + LEFT JOIN key_mappings resolution and parallel SAGG_E_EACH execution.
SET client_min_messages = warning;
SET jit = off;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	dim1_id int NOT NULL,
	metrics jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT i, i % 6, i % 4,
	CASE
		WHEN i % 17 = 0 THEN NULL
		WHEN i % 19 = 0 THEN '{}'::jsonb
		ELSE jsonb_build_object(
			'alpha_10', (i % 13) + 0.5,
			'beta_20', (i % 7) * 1.25,
			'unmapped_99', 2.0,
			'shared_1', i % 5
		)
	END
FROM generate_series(1, 24000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim1_id, metrics)
	WITH (paths = 'metrics.* float8');
VACUUM (FREEZE, ANALYZE) facts;

CREATE TABLE key_mappings_uniq (
	code text NOT NULL,
	cat_id int NOT NULL,
	sub_id int
) WITH (autovacuum_enabled = false);
INSERT INTO key_mappings_uniq VALUES
	('alpha', 10, 100),
	('beta', 20, 200);
ANALYZE key_mappings_uniq;

CREATE TABLE key_mappings (
	code text NOT NULL,
	cat_id int NOT NULL,
	sub_id int
) WITH (autovacuum_enabled = false);
INSERT INTO key_mappings VALUES
	('alpha', 10, 100),
	('beta', 20, 200),
	('shared', 30, 301),
	('shared', 31, 302);
ANALYZE key_mappings;

CREATE TABLE key_mappings_2d (
	entity_id int NOT NULL,
	code text NOT NULL,
	cat_id int NOT NULL,
	sub_id int
) WITH (autovacuum_enabled = false);
INSERT INTO key_mappings_2d VALUES
	(0, 'alpha', 100, 1000),
	(1, 'beta', 200, 2000),
	(2, 'alpha', 101, 1001),
	(3, 'shared', 300, 3001),
	(3, 'shared', 301, 3002);
ANALYZE key_mappings_2d;

CREATE FUNCTION plan_text(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	p text := '';
	l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		p := p || l || E'\n';
	END LOOP;
	RETURN p;
END $$;

CREATE FUNCTION query_rows(q text, enabled bool) RETURNS text[] LANGUAGE plpgsql AS $$
DECLARE
	r text[];
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	EXECUTE format('SELECT coalesce(array_agg(t::text ORDER BY t::text), ''{}'') FROM (%s) t', q) INTO r;
	RETURN r;
END $$;

CREATE FUNCTION verify_each(label text, q text, workers int)
RETURNS TABLE (tag text, same bool, node bool, nonempty bool, planned_workers int)
LANGUAGE plpgsql AS $$
DECLARE
	a text[];
	b text[];
	p text;
	m text[];
BEGIN
	PERFORM set_config('max_parallel_workers_per_gather', workers::text, true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	p := plan_text(q);
	m := regexp_match(p, 'Workers Planned:\s*(\d+)');
	a := query_rows(q, true);
	b := query_rows(q, false);
	RETURN QUERY SELECT
		label,
		a = b,
		p ~ 'Custom Scan \(Sift Aggregate\)',
		a <> '{}',
		coalesce(m[1]::int, 0);
END $$;

-- 1. Parallel SAGG_E_EACH plans (Workers Planned > 0 with max_parallel_workers_per_gather = 2)
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SET work_mem = '64MB';

EXPLAIN (COSTS OFF)
SELECT split_part(kv.key, '_', 1) AS kpart, count(*), sum(kv.value::float8)
FROM facts f
CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
GROUP BY 1;

EXPLAIN (COSTS OFF)
SELECT kv.key, count(*), sum((kv.value #>> '{}')::float8)
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) kv
GROUP BY 1;

-- 2. Serial verification (max_parallel_workers_per_gather = 0): dict split_part + 1-key / 2-key / multi-match / empty+NULL JSONB
SELECT * FROM verify_each('serial_split_only', $q$
	SELECT split_part(kv.key, '_', 1), count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
	GROUP BY 1
$q$, 0);

SELECT * FROM verify_each('serial_1key_uniq_left', $q$
	SELECT split_part(kv.key, '_', 1), km.cat_id, km.sub_id, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
	LEFT JOIN key_mappings_uniq km ON km.code = split_part(kv.key, '_', 1)
	GROUP BY 1, 2, 3
$q$, 0);

SELECT * FROM verify_each('serial_1key_multi_fallback', $q$
	SELECT split_part(kv.key, '_', 1), km.cat_id, km.sub_id, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
	LEFT JOIN key_mappings km ON km.code = split_part(kv.key, '_', 1)
	GROUP BY 1, 2, 3
$q$, 0);

SELECT * FROM verify_each('serial_left_lateral_empty_null', $q$
	SELECT f.dim1_id, split_part(kv.key, '_', 1), km.cat_id, count(*), count(kv.key), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f LEFT JOIN LATERAL jsonb_each_text(f.metrics) kv ON true
	LEFT JOIN key_mappings km ON km.code = split_part(kv.key, '_', 1)
	GROUP BY 1, 2, 3
$q$, 0);

SELECT * FROM verify_each('serial_2key_left_with_multi', $q$
	SELECT f.entity_id, split_part(kv.key, '_', 1), km.cat_id, km.sub_id, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
	LEFT JOIN key_mappings_2d km ON km.entity_id = f.entity_id AND km.code = split_part(kv.key, '_', 1)
	GROUP BY 1, 2, 3, 4
$q$, 0);

SELECT * FROM verify_each('serial_dict_elem_where_left', $q$
	SELECT split_part(kv.key, '_', 1), km.cat_id, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
	LEFT JOIN key_mappings km ON km.code = split_part(kv.key, '_', 1)
	WHERE kv.key LIKE 'alpha%' OR kv.key = 'shared_1' OR kv.key = 'unmapped_99'
	GROUP BY 1, 2
$q$, 0);

-- 3. Parallel verification (max_parallel_workers_per_gather = 2): Gather Workers Planned > 0 & compute-thread pool
SELECT * FROM verify_each('par_each_text_split', $q$
	SELECT split_part(kv.key, '_', 1), count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
	GROUP BY 1
$q$, 2);

SELECT * FROM verify_each('par_each_jsonb_left', $q$
	SELECT f.dim1_id, kv.key, count(*), count(kv.key), round(sum((kv.value #>> '{}')::float8)::numeric, 2)
	FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) kv ON true
	GROUP BY 1, 2
$q$, 2);

SELECT * FROM verify_each('par_each_text_uniq_left', $q$
	SELECT split_part(kv.key, '_', 1), km.cat_id, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
	LEFT JOIN key_mappings_uniq km ON km.code = split_part(kv.key, '_', 1)
	GROUP BY 1, 2
$q$, 2);

SELECT * FROM verify_each('par_each_text_multi_fallback', $q$
	SELECT split_part(kv.key, '_', 1), km.cat_id, km.sub_id, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
	LEFT JOIN key_mappings km ON km.code = split_part(kv.key, '_', 1)
	GROUP BY 1, 2, 3
$q$, 2);

SELECT * FROM verify_each('par_each_text_2key_left', $q$
	SELECT f.entity_id, split_part(kv.key, '_', 1), km.cat_id, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
	LEFT JOIN key_mappings_2d km ON km.entity_id = f.entity_id AND km.code = split_part(kv.key, '_', 1)
	GROUP BY 1, 2, 3
$q$, 2);

-- 4. Dirty / live DML rows (updates, deletes, inserts) + heap fallback parity in serial & parallel
UPDATE facts SET metrics = jsonb_build_object('alpha_10', 9.5, 'shared_1', 3.0) WHERE id % 97 = 1;
DELETE FROM facts WHERE id % 101 = 2;
INSERT INTO facts SELECT 24000 + i, i % 6, i % 4,
	CASE WHEN i % 5 = 0 THEN NULL WHEN i % 5 = 1 THEN '{}'::jsonb ELSE jsonb_build_object('beta_20', i, 'unmapped_99', 1.5) END
FROM generate_series(1, 300) i;

SELECT * FROM verify_each('par_dirty_after_dml', $q$
	SELECT split_part(kv.key, '_', 1), km.cat_id, count(*), round(sum(kv.value::float8)::numeric, 2)
	FROM facts f LEFT JOIN LATERAL jsonb_each_text(f.metrics) kv ON true
	LEFT JOIN key_mappings km ON km.code = split_part(kv.key, '_', 1)
	GROUP BY 1, 2
$q$, 2);

-- 5. Expanding (non-unique) lookup joins before a dict-mapped LEFT JOIN (pre_mask across pipe expand levels)
CREATE TABLE entity_bands (
	entity_id int NOT NULL,
	band_id int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO entity_bands VALUES (0, 1), (1, 1), (2, 1), (2, 2), (3, 2), (4, 2);
ANALYZE entity_bands;

CREATE TABLE entity_permits (
	entity_id int,
	band_id int,
	owner_id int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO entity_permits VALUES (0, NULL, 9), (0, NULL, 9), (5, NULL, 9), (NULL, 1, 9), (NULL, 2, 9), (NULL, 1, 10);
ANALYZE entity_permits;

CREATE VIEW entity_audiences AS
	SELECT entity_id, band_id AS audience FROM entity_bands
	UNION ALL
	SELECT entity_id, owner_id FROM (
		SELECT entity_id, owner_id FROM entity_permits WHERE entity_id IS NOT NULL
		UNION
		SELECT eb.entity_id, ep.owner_id FROM entity_permits ep JOIN entity_bands eb ON eb.band_id = ep.band_id
	) u;

CREATE TABLE dim1_groups (
	dim1_id int NOT NULL,
	grp_id int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dim1_groups VALUES (0, 10), (0, 11), (1, 10), (2, 11), (2, 12), (3, 12);
ANALYZE dim1_groups;

CREATE TABLE key_labels (
	wire text PRIMARY KEY,
	label text
) WITH (autovacuum_enabled = false);
INSERT INTO key_labels VALUES ('alpha_10', 'grp_a'), ('beta_20', 'grp_a'), ('shared_1', NULL);
ANALYZE key_labels;

SELECT * FROM verify_each('serial_expand_before_dict_left', $q$
	SELECT d.audience, kl.label,
		round(avg((kv.value)::float8)::numeric, 4),
		count(DISTINCT f.id),
		count(DISTINCT f.id) FILTER (WHERE (kv.value)::float8 >= 8),
		count(DISTINCT f.entity_id)
	FROM facts f
	JOIN (SELECT * FROM entity_audiences) d USING (entity_id)
	CROSS JOIN LATERAL jsonb_each(f.metrics) kv
	LEFT JOIN key_labels kl ON kl.wire = kv.key
	WHERE f.id <= 4000
	GROUP BY d.audience, kl.label
$q$, 0);

SELECT * FROM verify_each('par_expand_before_dict_left', $q$
	SELECT d.audience, kl.label,
		count(*),
		round(sum((kv.value)::float8)::numeric, 2)
	FROM facts f
	JOIN (SELECT * FROM entity_audiences) d USING (entity_id)
	CROSS JOIN LATERAL jsonb_each(f.metrics) kv
	LEFT JOIN key_labels kl ON kl.wire = kv.key
	GROUP BY d.audience, kl.label
$q$, 2);

SELECT * FROM verify_each('serial_two_expands_before_dict_left', $q$
	SELECT d.audience, g.grp_id, kl.label,
		count(*),
		round(sum((kv.value)::float8)::numeric, 2)
	FROM facts f
	JOIN (SELECT * FROM entity_audiences) d USING (entity_id)
	JOIN dim1_groups g USING (dim1_id)
	CROSS JOIN LATERAL jsonb_each(f.metrics) kv
	LEFT JOIN key_labels kl ON kl.wire = kv.key
	WHERE f.id <= 4000
	GROUP BY d.audience, g.grp_id, kl.label
$q$, 0);

DROP VIEW entity_audiences;
DROP FUNCTION verify_each(text, text, int), query_rows(text, bool), plan_text(text);
DROP TABLE facts, key_mappings_uniq, key_mappings, key_mappings_2d, entity_bands, entity_permits, dim1_groups, key_labels;
