-- Compact PAG2 v8 columnar float MEAS and FACT streams:
-- verifies cube byte ceilings and exact sum/avg/min/max/count/per_fact/enum/buckets
-- across singleton, multi-element, zero, -0.0, non-zero sum_lo, and fact==elem / fact!=elem cells.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
\set VERBOSITY terse

CREATE FUNCTION pcfd_except_cnt(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	diff_ab bigint;
	diff_ba bigint;
BEGIN
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	EXECUTE format('CREATE TEMP TABLE _pcfd_idx ON COMMIT DROP AS %s', q);

	PERFORM set_config('enable_seqscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE format('CREATE TEMP TABLE _pcfd_heap ON COMMIT DROP AS %s', q);

	SELECT count(*) INTO diff_ab FROM (SELECT * FROM _pcfd_idx EXCEPT ALL SELECT * FROM _pcfd_heap) x;
	SELECT count(*) INTO diff_ba FROM (SELECT * FROM _pcfd_heap EXCEPT ALL SELECT * FROM _pcfd_idx) x;
	DROP TABLE _pcfd_idx, _pcfd_heap;
	RETURN diff_ab + diff_ba;
END $$;

-- 1. Direct per_fact + element_enum + buckets + float8 preagg (mixed fact==elem and fact!=elem)
CREATE TABLE pcfd_facts (
	id bigint PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	doc jsonb NOT NULL
);

INSERT INTO pcfd_facts
SELECT
	i,
	1 + (i % 64),
	DATE '2025-01-01' + ((i * 5) % 90),
	jsonb_build_object(
		'items',
		CASE WHEN i % 17 = 0 THEN
			-- Same tag twice in one fact: fact_count < elem_count (fact != elem)
			jsonb_build_array(
				jsonb_build_object(
					'tag', 'tag_' || lpad((i % 16)::text, 2, '0'),
					'flag', CASE WHEN i % 3 = 0 THEN 'a' WHEN i % 3 = 1 THEN 'b' ELSE 'c' END,
					'val', (5 + (i % 6))::float8
				),
				jsonb_build_object(
					'tag', 'tag_' || lpad((i % 16)::text, 2, '0'),
					'flag', CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END,
					'val', (4 + ((i + 1) % 7))::float8
				)
			)
		ELSE
			-- Distinct tags in one fact: fact == elem for most cells
			jsonb_build_array(
				jsonb_build_object(
					'tag', 'tag_' || lpad((i % 16)::text, 2, '0'),
					'flag', CASE WHEN i % 3 = 0 THEN 'a' WHEN i % 3 = 1 THEN 'b' ELSE 'c' END,
					'val', (5 + (i % 6))::float8
				),
				jsonb_build_object(
					'tag', 'tag_' || lpad(((i + 5) % 16)::text, 2, '0'),
					'flag', CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END,
					'val', (4 + ((i + 1) % 7))::float8
				)
			)
		END
	)
FROM generate_series(1, 8192) i;

CREATE INDEX pcfd_facts_col ON pcfd_facts USING sift_col (id, entity_id, event_date, doc)
	WITH (
		key_order = 'entity_id, event_date',
		paths = 'doc.items[]{tag astext, flag astext, val float8}'
	);

CREATE INDEX pcfd_facts_preagg ON pcfd_facts
	USING sift_preagg (entity_id, event_date)
	WITH (
		base = pcfd_facts_col,
		unnest = 'doc.items',
		dims = tag,
		measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
		element_enum = flag,
		granularity = part
	);

VACUUM (FREEZE, ANALYZE) pcfd_facts;

SELECT count(*) AS fact_check_problems FROM sift.check('pcfd_facts_preagg');

-- Cube raw/stored bytes per logical cell must be compact after columnar FACT + float MEAS
WITH cells AS (
	SELECT count(DISTINCT (f.entity_id, f.event_date, i.tag)) AS ncells
	FROM pcfd_facts f
	CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text)
)
SELECT
	b.version = 8 AS is_soa_v8,
	round(b.cell_bytes::numeric / c.ncells, 1) <= 55.0 AS fact_raw_bpc_ok,
	round(b.stored_bytes::numeric / c.ncells, 1) <= 13.0 AS fact_stored_bpc_ok
FROM sift._test_f2_preagg_storage_breakdown('pcfd_facts_preagg') b
CROSS JOIN cells c;

-- Exact parity for element-level sum/avg/min/max/count and per-fact aggregates
SELECT pcfd_except_cnt($q$
	SELECT i.tag,
		   count(i.val) AS cnt,
		   round(sum(i.val)::numeric, 6) AS sv,
		   min(i.val) AS mnv,
		   max(i.val) AS mxv
	FROM pcfd_facts f
	CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, flag text, val float8)
	WHERE f.event_date BETWEEN DATE '2025-01-10' AND DATE '2025-03-10'
	GROUP BY i.tag
	ORDER BY i.tag
$q$) AS fact_elem_diff;

SELECT pcfd_except_cnt($q$
	WITH per_fact AS (
		SELECT f.id, i.tag, avg(i.val) AS fv, count(i.val) AS fn
		FROM pcfd_facts f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, flag text, val float8)
		WHERE f.entity_id <= 32
		GROUP BY f.id, i.tag
	)
	SELECT tag,
		   round(avg(fv)::numeric, 6) AS avg_fv,
		   sum(fn) AS sum_fn,
		   count(DISTINCT id) AS nfacts
	FROM per_fact
	GROUP BY tag
	ORDER BY tag
$q$) AS fact_per_fact_diff;

-- 2. Scalar float8/float4 cube: singletons, uniform multi-row, mixed multi-row, zeros, -0.0, non-zero sum_lo
CREATE TABLE pcfd_floats (
	id int PRIMARY KEY,
	grp int NOT NULL,
	sub int NOT NULL,
	v8 double precision,
	v4 real
);

INSERT INTO pcfd_floats
-- 600 singleton groups (cnt = 1, exact integers + zeros + -0.0)
SELECT i, i, 0,
	   CASE WHEN i % 10 = 0 THEN 0.0::float8
	        WHEN i % 10 = 1 THEN '-0.0'::float8
	        WHEN i % 10 = 2 THEN NULL
	        ELSE (i % 50)::float8 END,
	   CASE WHEN i % 10 = 0 THEN 0.0::float4
	        WHEN i % 10 = 2 THEN NULL
	        ELSE (i % 50)::float4 END
FROM generate_series(1, 600) i
UNION ALL
-- 200 multi-row groups with exact integer floats (min < max, sum_lo = 0)
SELECT 1000 + g * 4 + k, 1000 + g, k % 2,
	   ((g + k * 3) % 40)::float8,
	   ((g + k * 3) % 40)::float4
FROM generate_series(1, 200) g, generate_series(0, 3) k
UNION ALL
-- 100 uniform multi-row groups (cnt = 3, min == max, sum_lo = 0)
SELECT 3000 + g * 3 + k, 2000 + g, 0,
	   (g % 25)::float8,
	   (g % 25)::float4
FROM generate_series(1, 100) g, generate_series(0, 2) k
UNION ALL
-- 50 groups with fractional values + non-zero Kahan sum_lo (0.1 + 0.2 + 0.3)
SELECT 5000 + g * 3 + k, 3000 + g, 0,
	   (g::float8 + (k + 1) * 0.1)::float8,
	   (g::float4 * 0.25::float4 + k::float4 * 0.125::float4)
FROM generate_series(1, 50) g, generate_series(0, 2) k;

CREATE INDEX pcfd_floats_col ON pcfd_floats USING sift_col (id, grp, sub, v8, v4)
	WITH (compression = 'zstd', preagg = 'cube(grp: v8, v4)');

VACUUM (FREEZE, ANALYZE) pcfd_floats;

SELECT count(*) AS float_check_problems FROM sift.check('pcfd_floats_col');

-- Raw cell bytes per group must stay compact even with mixed singletons + non-zero sum_lo
WITH cells AS (SELECT count(DISTINCT grp) AS ncells FROM pcfd_floats)
SELECT
	b.version = 8 AS is_soa_v8,
	round(b.cell_bytes::numeric / c.ncells, 1) <= 36.0 AS float_raw_bpc_ok
FROM sift._test_f2_preagg_storage_breakdown('pcfd_floats_col') b
CROSS JOIN cells c;

SELECT pcfd_except_cnt($q$
	SELECT grp, count(*) AS c, count(v8) AS c8, round(sum(v8)::numeric, 10) AS s8, min(v8) AS mn8, max(v8) AS mx8,
		   count(v4) AS c4, sum(v4) AS s4, min(v4) AS mn4, max(v4) AS mx4
	FROM pcfd_floats
	GROUP BY grp
	ORDER BY grp
$q$) AS float_all_groups_diff;

-- Verify -0.0 sign bit preservation on singleton -0.0 group
SELECT pcfd_except_cnt($q$
	SELECT grp, sum(v8)::text AS s8_txt, min(v8)::text AS mn8_txt, max(v8)::text AS mx8_txt
	FROM pcfd_floats
	WHERE grp IN (1, 10, 11, 21)
	GROUP BY grp
	ORDER BY grp
$q$) AS float_neg_zero_diff;

DROP TABLE pcfd_floats, pcfd_facts;
DROP FUNCTION pcfd_except_cnt(text);
DROP EXTENSION pg_sift_test, pg_sift;
