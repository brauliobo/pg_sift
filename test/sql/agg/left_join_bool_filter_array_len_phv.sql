-- LEFT JOIN period spine over multi-period UNION ALL CTE projecting a joined BoolExpr with
-- jsonb_array_length(doc2) wrapped in a nullable PlaceHolderVar inside aggregate FILTER clauses.
-- Verifies Sift Aggregate pushdown, null-extended unmatched spine row parity under strict
-- (IS TRUE / bare) and non-strict (IS NOT TRUE / IS FALSE / IS NULL) filters, and short-circuit
-- error parity for non-array jsonb_array_length().
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

\ir test/common/sql/agg/base.sql
\set ECHO none

CREATE TABLE ljbf_dims (
	id int PRIMARY KEY,
	enabled boolean NOT NULL,
	c1 text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ljbf_dims VALUES
	(1, true,  'all'),
	(2, true,  'wc'),
	(3, true,  'none'),
	(4, false, 'all');

CREATE TABLE ljbf_facts (
	id bigint NOT NULL,
	ent_id int NOT NULL,
	src_id int NOT NULL,
	dt date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL,
	doc2 jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ljbf_facts (id, ent_id, src_id, dt, deleted_at, doc, doc2)
SELECT g,
	   1 + (g % 40),
	   1 + (g % 4),
	   DATE '2025-01-01' + ((g % 365)::int),
	   NULL,
	   jsonb_build_object('k0', round((4.0 + (g % 7))::numeric, 1)),
	   CASE (g % 3)
		   WHEN 0 THEN '[{"c1":"u"},{"c1":"m"}]'::jsonb
		   WHEN 1 THEN '[{"c1":"u"}]'::jsonb
		   ELSE '[]'::jsonb
	   END
FROM generate_series(1, 10000) g;

CREATE INDEX ljbf_col_idx ON ljbf_facts USING sift_col (id, ent_id, src_id, dt, deleted_at, doc, doc2)
WITH (key_order = 'ent_id, dt', paths = 'doc.* float8, doc2[]{c1 text}', preagg = basic);

VACUUM ANALYZE ljbf_dims, ljbf_facts;
SET seq_page_cost = 1000;

CREATE TABLE ljbf_queries (name text, sql text);
INSERT INTO ljbf_queries VALUES
('strict_is_true_and_bare', $q$
	WITH periods AS (
		SELECT * FROM (VALUES ('p1'::text), ('p2'::text), ('p3'::text)) AS p(period)
	),
	f_rows AS NOT MATERIALIZED (
		SELECT f.id, f.ent_id, 'p1'::text AS bucket_period,
			   (CASE WHEN (f.doc ->> 'k0')::float8 > 6.0 THEN 'hi' ELSE 'lo' END) AS band,
			   (d.c1 != 'none' AND (d.c1 = 'all' OR d.c1 != 'wc' OR jsonb_array_length(f.doc2) != 0)) AS flag_a
		FROM ljbf_facts f
		INNER JOIN ljbf_dims d ON d.id = f.src_id AND d.enabled IS TRUE
		WHERE f.deleted_at IS NULL AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
		UNION ALL
		SELECT f.id, f.ent_id, 'p2'::text AS bucket_period,
			   (CASE WHEN (f.doc ->> 'k0')::float8 > 6.0 THEN 'hi' ELSE 'lo' END) AS band,
			   (d.c1 != 'none' AND (d.c1 = 'all' OR d.c1 != 'wc' OR jsonb_array_length(f.doc2) != 0)) AS flag_a
		FROM ljbf_facts f
		INNER JOIN ljbf_dims d ON d.id = f.src_id AND d.enabled IS TRUE
		WHERE f.deleted_at IS NULL AND f.dt >= DATE '2025-05-01' AND f.dt <= DATE '2025-05-31'
	)
	SELECT p.period, f.band,
		   count(f.id) AS cnt_all,
		   count(DISTINCT f.ent_id) AS cnt_ent,
		   count(f.id) FILTER (WHERE f.flag_a IS TRUE) AS cnt_flag_true,
		   count(*) FILTER (WHERE f.flag_a) AS cnt_star_bare
	FROM periods p
	LEFT JOIN f_rows f ON p.period = f.bucket_period
	GROUP BY p.period, f.band
$q$),
('nonstrict_is_not_true_and_false', $q$
	WITH periods AS (
		SELECT * FROM (VALUES ('p1'::text), ('p2'::text), ('p3'::text)) AS p(period)
	),
	f_rows AS NOT MATERIALIZED (
		SELECT f.id, 'p1'::text AS bucket_period,
			   (d.c1 != 'none' AND (d.c1 = 'all' OR d.c1 != 'wc' OR jsonb_array_length(f.doc2) != 0)) AS flag_a
		FROM ljbf_facts f
		INNER JOIN ljbf_dims d ON d.id = f.src_id AND d.enabled IS TRUE
		WHERE f.deleted_at IS NULL AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
		UNION ALL
		SELECT f.id, 'p2'::text AS bucket_period,
			   (d.c1 != 'none' AND (d.c1 = 'all' OR d.c1 != 'wc' OR jsonb_array_length(f.doc2) != 0)) AS flag_a
		FROM ljbf_facts f
		INNER JOIN ljbf_dims d ON d.id = f.src_id AND d.enabled IS TRUE
		WHERE f.deleted_at IS NULL AND f.dt >= DATE '2025-05-01' AND f.dt <= DATE '2025-05-31'
	)
	SELECT p.period,
		   count(f.id) FILTER (WHERE f.flag_a IS TRUE) AS id_true,
		   count(f.id) FILTER (WHERE f.flag_a IS NOT TRUE) AS id_not_true,
		   count(*) FILTER (WHERE f.flag_a IS NOT TRUE) AS star_not_true,
		   count(*) FILTER (WHERE f.flag_a IS FALSE) AS star_false,
		   count(*) FILTER (WHERE f.flag_a IS NULL) AS star_null
	FROM periods p
	LEFT JOIN f_rows f ON p.period = f.bucket_period
	GROUP BY p.period
$q$);

\set ECHO all

-- Pushdown and exact PG parity across strict (IS TRUE / bare) and non-strict (IS NOT TRUE / IS FALSE / IS NULL) filters
SELECT name, pushed(sql) AS pushed, runq(sql, true) = runq(sql, false) AS parity
FROM ljbf_queries ORDER BY name;

-- Verify unmatched spine period p3 values explicitly (star_not_true = 1, star_null = 1, id_not_true = 0, star_false = 0, id_true = 0)
WITH periods AS (
	SELECT * FROM (VALUES ('p1'::text), ('p2'::text), ('p3'::text)) AS p(period)
),
f_rows AS NOT MATERIALIZED (
	SELECT f.id, 'p1'::text AS bucket_period,
		   (d.c1 != 'none' AND (d.c1 = 'all' OR d.c1 != 'wc' OR jsonb_array_length(f.doc2) != 0)) AS flag_a
	FROM ljbf_facts f
	INNER JOIN ljbf_dims d ON d.id = f.src_id AND d.enabled IS TRUE
	WHERE f.deleted_at IS NULL AND f.dt >= DATE '2025-11-01' AND f.dt <= DATE '2025-11-30'
	UNION ALL
	SELECT f.id, 'p2'::text AS bucket_period,
		   (d.c1 != 'none' AND (d.c1 = 'all' OR d.c1 != 'wc' OR jsonb_array_length(f.doc2) != 0)) AS flag_a
	FROM ljbf_facts f
	INNER JOIN ljbf_dims d ON d.id = f.src_id AND d.enabled IS TRUE
	WHERE f.deleted_at IS NULL AND f.dt >= DATE '2025-05-01' AND f.dt <= DATE '2025-05-31'
)
SELECT p.period,
	   count(f.id) FILTER (WHERE f.flag_a IS TRUE) AS id_true,
	   count(f.id) FILTER (WHERE f.flag_a IS NOT TRUE) AS id_not_true,
	   count(*) FILTER (WHERE f.flag_a IS NOT TRUE) AS star_not_true,
	   count(*) FILTER (WHERE f.flag_a IS FALSE) AS star_false,
	   count(*) FILTER (WHERE f.flag_a IS NULL) AS star_null
FROM periods p
LEFT JOIN f_rows f ON p.period = f.bucket_period
GROUP BY p.period
HAVING p.period = 'p3';

-- Short-circuiting and raising parity for non-array doc2:
-- src_id=3 (c1='none') short-circuits before jsonb_array_length -> must not raise;
-- src_id=2 (c1='wc') reaches jsonb_array_length -> must raise identically.
BEGIN;
INSERT INTO ljbf_facts VALUES (99001, 1, 3, DATE '2025-11-15', NULL, '{"k0":7.0}'::jsonb, '{"not":"array"}'::jsonb);
SELECT name, runq(sql, true) = runq(sql, false) AS parity_short_circuited
FROM ljbf_queries WHERE name = 'strict_is_true_and_bare';

INSERT INTO ljbf_facts VALUES (99002, 1, 2, DATE '2025-11-15', NULL, '{"k0":7.0}'::jsonb, '{"not":"array"}'::jsonb);
SELECT name,
	   runq(sql, true) LIKE 'ERR 22023%' AS raised_22023,
	   runq(sql, true) = runq(sql, false) AS parity_reached_bad
FROM ljbf_queries WHERE name = 'strict_is_true_and_bare';
ROLLBACK;

DROP TABLE ljbf_queries, ljbf_facts, ljbf_dims;
DROP FUNCTION outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
