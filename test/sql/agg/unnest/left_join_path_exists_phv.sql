-- LEFT JOIN spine over multi-period UNION ALL CTE with GROUPING SETS over a JSONB float8 CASE
-- expression and FILTER (WHERE has_items IS TRUE / IS NOT TRUE) over jsonb_path_exists() wrapped in
-- a nullable PlaceHolderVar. Verifies Sift Aggregate pushdown, null-extended empty-period parity,
-- and raising JSONB cast error parity.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

\ir test/common/sql/agg/base.sql
\set ECHO none

CREATE TABLE ljpe_dims (
	id int PRIMARY KEY,
	active boolean NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ljpe_dims (id, active)
SELECT g, (g <= 18) FROM generate_series(1, 20) g;

CREATE TABLE ljpe_facts (
	id int NOT NULL,
	ent_id int NOT NULL,
	dim_id int NOT NULL,
	d date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL,
	doc2 jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO ljpe_facts (id, ent_id, dim_id, d, deleted_at, doc, doc2)
SELECT g,
	   1 + (g % 100),
	   1 + (g % 20),
	   DATE '2026-01-01' + (g % 180),
	   NULL,
	   jsonb_build_object('k1', (g % 10)::double precision),
	   CASE g % 4
		   WHEN 0 THEN '[]'::jsonb
		   WHEN 1 THEN '[{"k2":"a"}]'::jsonb
		   WHEN 2 THEN '[{"k2":"x"}]'::jsonb
		   ELSE NULL
	   END
FROM generate_series(1, 10000) g;

CREATE INDEX ljpe_col_idx ON ljpe_facts USING sift_col (id, ent_id, dim_id, d, deleted_at, doc, doc2)
WITH (key_order = 'ent_id, d', paths = 'doc.* float8, doc2[]{k2 text}');

VACUUM ANALYZE ljpe_dims, ljpe_facts;
SET seq_page_cost = 1000;

CREATE TABLE ljpe_queries (name text, sql text);
INSERT INTO ljpe_queries VALUES
('matching_is_true', $q$
	WITH periods AS (
		SELECT * FROM (VALUES ('p1'::text), ('p2'::text)) AS v(p)
	),
	f AS NOT MATERIALIZED (
		SELECT ljpe_facts.id, 'p1'::text AS bp,
			   (CASE WHEN ((ljpe_facts.doc ->> 'k1')::double precision > 6) THEN 'hi' ELSE 'lo' END) AS band,
			   jsonb_path_exists(ljpe_facts.doc2, '$[*] ? (@.k2 != "x")') AS has_items
		FROM ljpe_facts INNER JOIN ljpe_dims ON ljpe_dims.id = ljpe_facts.dim_id AND ljpe_dims.active IS TRUE
		WHERE ljpe_facts.deleted_at IS NULL AND ljpe_facts.d >= DATE '2026-01-01' AND ljpe_facts.d <= DATE '2026-02-28'
		UNION ALL
		SELECT ljpe_facts.id, 'p2'::text AS bp,
			   (CASE WHEN ((ljpe_facts.doc ->> 'k1')::double precision > 6) THEN 'hi' ELSE 'lo' END) AS band,
			   jsonb_path_exists(ljpe_facts.doc2, '$[*] ? (@.k2 != "x")') AS has_items
		FROM ljpe_facts INNER JOIN ljpe_dims ON ljpe_dims.id = ljpe_facts.dim_id AND ljpe_dims.active IS TRUE
		WHERE ljpe_facts.deleted_at IS NULL AND ljpe_facts.d >= DATE '2026-03-01' AND ljpe_facts.d <= DATE '2026-04-30'
	)
	SELECT coalesce(band, 'all') AS cat, p, count(id) AS total_cnt,
		   count(id) FILTER (WHERE has_items IS TRUE) AS items_cnt
	FROM (SELECT f.*, periods.p FROM periods LEFT JOIN f ON periods.p = f.bp) s
	GROUP BY GROUPING SETS((band, p), (p))
	HAVING (band IS NOT NULL) OR (grouping(band) > 0)
$q$),
('empty_period_strict', $q$
	WITH periods AS (
		SELECT * FROM (VALUES ('p1'::text), ('p2'::text), ('p3'::text)) AS v(p)
	),
	f AS NOT MATERIALIZED (
		SELECT ljpe_facts.id, 'p1'::text AS bp,
			   (CASE WHEN ((ljpe_facts.doc ->> 'k1')::double precision > 6) THEN 'hi' ELSE 'lo' END) AS band,
			   jsonb_path_exists(ljpe_facts.doc2, '$[*] ? (@.k2 != "x")') AS has_items
		FROM ljpe_facts INNER JOIN ljpe_dims ON ljpe_dims.id = ljpe_facts.dim_id AND ljpe_dims.active IS TRUE
		WHERE ljpe_facts.deleted_at IS NULL AND ljpe_facts.d >= DATE '2026-01-01' AND ljpe_facts.d <= DATE '2026-02-28'
		UNION ALL
		SELECT ljpe_facts.id, 'p2'::text AS bp,
			   (CASE WHEN ((ljpe_facts.doc ->> 'k1')::double precision > 6) THEN 'hi' ELSE 'lo' END) AS band,
			   jsonb_path_exists(ljpe_facts.doc2, '$[*] ? (@.k2 != "x")') AS has_items
		FROM ljpe_facts INNER JOIN ljpe_dims ON ljpe_dims.id = ljpe_facts.dim_id AND ljpe_dims.active IS TRUE
		WHERE ljpe_facts.deleted_at IS NULL AND ljpe_facts.d >= DATE '2026-03-01' AND ljpe_facts.d <= DATE '2026-04-30'
	)
	SELECT coalesce(band, 'all') AS cat, p,
		   count(*) AS star_cnt,
		   count(id) AS total_cnt,
		   count(id) FILTER (WHERE has_items IS TRUE) AS id_true,
		   count(*) FILTER (WHERE has_items IS TRUE) AS star_true,
		   count(*) FILTER (WHERE has_items) AS star_bare,
		   count(*) FILTER (WHERE NOT has_items) AS star_not
	FROM (SELECT f.*, periods.p FROM periods LEFT JOIN f ON periods.p = f.bp) s
	GROUP BY GROUPING SETS((band, p), (p))
	HAVING (band IS NOT NULL) OR (grouping(band) > 0)
$q$),
('empty_period_is_not_true', $q$
	WITH periods AS (
		SELECT * FROM (VALUES ('p1'::text), ('p2'::text), ('p3'::text)) AS v(p)
	),
	f AS NOT MATERIALIZED (
		SELECT ljpe_facts.id, 'p1'::text AS bp,
			   (CASE WHEN ((ljpe_facts.doc ->> 'k1')::double precision > 6) THEN 'hi' ELSE 'lo' END) AS band,
			   jsonb_path_exists(ljpe_facts.doc2, '$[*] ? (@.k2 != "x")') AS has_items
		FROM ljpe_facts INNER JOIN ljpe_dims ON ljpe_dims.id = ljpe_facts.dim_id AND ljpe_dims.active IS TRUE
		WHERE ljpe_facts.deleted_at IS NULL AND ljpe_facts.d >= DATE '2026-01-01' AND ljpe_facts.d <= DATE '2026-02-28'
		UNION ALL
		SELECT ljpe_facts.id, 'p2'::text AS bp,
			   (CASE WHEN ((ljpe_facts.doc ->> 'k1')::double precision > 6) THEN 'hi' ELSE 'lo' END) AS band,
			   jsonb_path_exists(ljpe_facts.doc2, '$[*] ? (@.k2 != "x")') AS has_items
		FROM ljpe_facts INNER JOIN ljpe_dims ON ljpe_dims.id = ljpe_facts.dim_id AND ljpe_dims.active IS TRUE
		WHERE ljpe_facts.deleted_at IS NULL AND ljpe_facts.d >= DATE '2026-03-01' AND ljpe_facts.d <= DATE '2026-04-30'
	)
	SELECT coalesce(band, 'all') AS cat, p,
		   count(*) AS star_cnt,
		   count(id) AS total_cnt,
		   count(id) FILTER (WHERE has_items IS TRUE) AS id_true,
		   count(id) FILTER (WHERE has_items IS NOT TRUE) AS id_not_true,
		   count(*) FILTER (WHERE has_items IS NOT TRUE) AS star_not_true
	FROM (SELECT f.*, periods.p FROM periods LEFT JOIN f ON periods.p = f.bp) s
	GROUP BY GROUPING SETS((band, p), (p))
	HAVING (band IS NOT NULL) OR (grouping(band) > 0)
$q$);

\set ECHO all

-- Pushdown and exact PG parity across matching periods, empty period (0 fact rows), IS TRUE, NOT, IS NOT TRUE
SELECT name, pushed(sql) AS pushed, runq(sql, true) = runq(sql, false) AS parity
FROM ljpe_queries ORDER BY name;

-- Verify empty period p3 row values explicitly (star_not_true = 1, id_not_true = 0, id_true = 0)
WITH periods AS (
	SELECT * FROM (VALUES ('p1'::text), ('p2'::text), ('p3'::text)) AS v(p)
),
f AS NOT MATERIALIZED (
	SELECT ljpe_facts.id, 'p1'::text AS bp,
		   (CASE WHEN ((ljpe_facts.doc ->> 'k1')::double precision > 6) THEN 'hi' ELSE 'lo' END) AS band,
		   jsonb_path_exists(ljpe_facts.doc2, '$[*] ? (@.k2 != "x")') AS has_items
	FROM ljpe_facts INNER JOIN ljpe_dims ON ljpe_dims.id = ljpe_facts.dim_id AND ljpe_dims.active IS TRUE
	WHERE ljpe_facts.deleted_at IS NULL AND ljpe_facts.d >= DATE '2026-01-01' AND ljpe_facts.d <= DATE '2026-02-28'
	UNION ALL
	SELECT ljpe_facts.id, 'p2'::text AS bp,
		   (CASE WHEN ((ljpe_facts.doc ->> 'k1')::double precision > 6) THEN 'hi' ELSE 'lo' END) AS band,
		   jsonb_path_exists(ljpe_facts.doc2, '$[*] ? (@.k2 != "x")') AS has_items
	FROM ljpe_facts INNER JOIN ljpe_dims ON ljpe_dims.id = ljpe_facts.dim_id AND ljpe_dims.active IS TRUE
	WHERE ljpe_facts.deleted_at IS NULL AND ljpe_facts.d >= DATE '2026-03-01' AND ljpe_facts.d <= DATE '2026-04-30'
)
SELECT coalesce(band, 'all') AS cat, p,
	   count(*) AS star_cnt,
	   count(id) AS total_cnt,
	   count(id) FILTER (WHERE has_items IS TRUE) AS id_true,
	   count(id) FILTER (WHERE has_items IS NOT TRUE) AS id_not_true,
	   count(*) FILTER (WHERE has_items IS NOT TRUE) AS star_not_true
FROM (SELECT f.*, periods.p FROM periods LEFT JOIN f ON periods.p = f.bp) s
GROUP BY GROUPING SETS((band, p), (p))
HAVING ((band IS NOT NULL) OR (grouping(band) > 0)) AND p = 'p3';

-- Raising JSONB cast parity: bad row dropped by INNER JOIN dims must not raise; matched bad row must raise identically
BEGIN;
INSERT INTO ljpe_facts VALUES (99001, 1, 20, DATE '2026-01-15', NULL, '{"k1":"bad"}'::jsonb, '[{"k2":"a"}]'::jsonb);
SELECT name, runq(sql, true) = runq(sql, false) AS parity_dropped_bad
FROM ljpe_queries WHERE name = 'empty_period_strict';

INSERT INTO ljpe_facts VALUES (99002, 1, 1, DATE '2026-01-15', NULL, '{"k1":"bad"}'::jsonb, '[{"k2":"a"}]'::jsonb);
SELECT name,
	   runq(sql, true) LIKE 'ERR 22P02%' AS raised_22p02,
	   runq(sql, true) = runq(sql, false) AS parity_matched_bad
FROM ljpe_queries WHERE name = 'empty_period_strict';
ROLLBACK;

DROP TABLE ljpe_queries, ljpe_facts, ljpe_dims;
DROP FUNCTION outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
