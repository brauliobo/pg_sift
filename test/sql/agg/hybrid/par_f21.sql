-- Track 61-F: Format 2.1 parallel superblock hybrid Text + f2 OLAP (partitions, joins, multi-@@>,
-- unbounded compact-bitmap single-chunk scans, parallel execution) and sift.facets() on f2 doc-values.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.format_version = '2.1';
SET sift.async_maintenance = off;
RESET client_min_messages;

-- Helper: extract Custom Plan Provider names and Candidate Row Batches from EXPLAIN JSON
CREATE FUNCTION plan_providers(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO j;
	RETURN coalesce((SELECT string_agg(DISTINCT n ->> 'Custom Plan Provider', ',' ORDER BY n ->> 'Custom Plan Provider')
					 FROM jsonb_path_query(j, 'strict $.**') n
					 WHERE n ? 'Custom Plan Provider'), 'none');
END $$;

CREATE FUNCTION plan_batches(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO j;
	RETURN coalesce((SELECT max((n ->> 'Candidate Row Batches')::bigint)
					 FROM jsonb_path_query(j, 'strict $.**') n
					 WHERE n ? 'Candidate Row Batches'), -1);
END $$;

-- 1. Partitioned facts table + dimension table (joins, partitions, multi-@@>, parallel)
CREATE TABLE dims (
	id int PRIMARY KEY,
	region text NOT NULL,
	entity_group int NOT NULL
);
INSERT INTO dims
SELECT i, (ARRAY['north', 'south', 'east', 'west'])[1 + i % 4], i % 5
FROM generate_series(1, 20) i;
ANALYZE dims;

CREATE TABLE facts_part (
	id int NOT NULL,
	dim_id int NOT NULL,
	event_date date NOT NULL,
	metrics int NOT NULL,
	category text,
	body text NOT NULL,
	pad text NOT NULL
) PARTITION BY RANGE (event_date);

CREATE TABLE facts_p1 PARTITION OF facts_part FOR VALUES FROM ('2025-01-01') TO ('2025-04-01');
CREATE TABLE facts_p2 PARTITION OF facts_part FOR VALUES FROM ('2025-04-01') TO ('2025-07-01');
CREATE TABLE facts_p3 PARTITION OF facts_part FOR VALUES FROM ('2025-07-01') TO ('2025-10-01');

INSERT INTO facts_part
SELECT i,
	1 + (i % 20),
	date '2025-01-01' + (((i - 1) * 270 / 12000) || ' days')::interval,
	(i % 100) + 1,
	CASE WHEN i % 10 = 0 THEN NULL ELSE 'cat_' || (i % 6) END,
	concat_ws(' ',
		'common',
		CASE WHEN i % 2 = 0 THEN 'alpha' END,
		CASE WHEN i % 3 = 0 THEN 'beta' END,
		'item' || (i % 17)),
	repeat('p', 400)
FROM generate_series(1, 12000) i;

SET client_min_messages = warning;
CREATE INDEX facts_p1_bm25 ON facts_p1 USING sift (body);
CREATE INDEX facts_p2_bm25 ON facts_p2 USING sift (body);
CREATE INDEX facts_p3_bm25 ON facts_p3 USING sift (body);
CREATE INDEX facts_p1_col ON facts_p1 USING sift_col (event_date, dim_id, metrics, category);
CREATE INDEX facts_p2_col ON facts_p2 USING sift_col (event_date, dim_id, metrics, category);
CREATE INDEX facts_p3_col ON facts_p3 USING sift_col (event_date, dim_id, metrics, category);
RESET client_min_messages;
VACUUM ANALYZE facts_part;

-- Partitioned hybrid GROUP BY: uses Sift Hybrid Scan on partitions and matches seqscan oracle
SELECT plan_providers('SELECT dim_id, count(*), sum(metrics) FROM facts_part WHERE body @@> ''alpha'' AND event_date >= ''2025-04-01'' GROUP BY dim_id') AS part_provider;

CREATE TEMP TABLE part_hyb AS
SELECT dim_id, count(*) AS cnt, sum(metrics) AS total
FROM facts_part WHERE body @@> 'alpha' AND event_date >= '2025-04-01' GROUP BY dim_id;

SET sift.enable_scan = off;
CREATE TEMP TABLE part_ref AS
SELECT dim_id, count(*) AS cnt, sum(metrics) AS total
FROM facts_part WHERE body @@> 'alpha' AND event_date >= '2025-04-01' GROUP BY dim_id;
RESET sift.enable_scan;

SELECT count(*) AS part_diff FROM ((TABLE part_hyb EXCEPT ALL TABLE part_ref) UNION ALL (TABLE part_ref EXCEPT ALL TABLE part_hyb)) d;
DROP TABLE part_hyb, part_ref;

-- 2. Fact table + Join + Multi-@@> + Parallel execution + Single-chunk compact bitmap
CREATE TABLE facts (
	id int PRIMARY KEY,
	dim_id int NOT NULL,
	event_date date NOT NULL,
	metrics int NOT NULL,
	category text,
	body text NOT NULL,
	pad text NOT NULL
);
INSERT INTO facts
SELECT i,
	1 + (i % 20),
	date '2025-01-01' + (((i - 1) * 365 / 30000) || ' days')::interval,
	(i % 50) + 1,
	CASE WHEN i % 12 = 0 THEN NULL WHEN i % 12 = 1 THEN 'Cat_Upper' ELSE 'cat_' || (i % 6) END,
	concat_ws(' ',
		'common',
		CASE WHEN i % 2 = 0 THEN 'alpha' END,
		CASE WHEN i % 3 = 0 THEN 'beta' END,
		'doc' || (i % 19)),
	repeat('p', 400)
FROM generate_series(1, 30000) i;

SET client_min_messages = warning;
CREATE INDEX facts_bm25 ON facts USING sift (body);
CREATE INDEX facts_cat_kw ON facts USING sift (category) WITH (analyzer = keyword);
CREATE INDEX facts_col ON facts USING sift_col (event_date, dim_id, metrics, category);
RESET client_min_messages;
VACUUM ANALYZE facts;

-- Join hybrid query (facts JOIN dims): uses Sift Hybrid Scan on facts side
SELECT plan_providers('SELECT f.dim_id, d.region, f.metrics FROM facts f JOIN dims d ON f.dim_id = d.id WHERE f.body @@> ''alpha'' AND f.event_date >= ''2025-07-01''') AS join_provider;

CREATE TEMP TABLE join_hyb AS
SELECT d.region, count(*) AS cnt, sum(f.metrics) AS total
FROM facts f JOIN dims d ON f.dim_id = d.id
WHERE f.body @@> 'alpha' AND f.event_date >= '2025-07-01' GROUP BY d.region;

SET sift.enable_scan = off;
CREATE TEMP TABLE join_ref AS
SELECT d.region, count(*) AS cnt, sum(f.metrics) AS total
FROM facts f JOIN dims d ON f.dim_id = d.id
WHERE f.body @@> 'alpha' AND f.event_date >= '2025-07-01' GROUP BY d.region;
RESET sift.enable_scan;

SELECT count(*) AS join_diff FROM ((TABLE join_hyb EXCEPT ALL TABLE join_ref) UNION ALL (TABLE join_ref EXCEPT ALL TABLE join_hyb)) d;
DROP TABLE join_hyb, join_ref;

-- Multi-@@> hybrid query (two ANDed @@> clauses on same BM25 index + structured qual)
SELECT plan_providers('SELECT dim_id, count(*), sum(metrics) FROM facts WHERE body @@> ''alpha'' AND body @@> ''beta'' AND event_date >= ''2025-07-01'' GROUP BY dim_id') AS multi_provider;

CREATE TEMP TABLE multi_hyb AS
SELECT dim_id, count(*) AS cnt, sum(metrics) AS total
FROM facts WHERE body @@> 'alpha' AND body @@> 'beta' AND event_date >= '2025-07-01' GROUP BY dim_id;

SET sift.enable_scan = off;
CREATE TEMP TABLE multi_ref AS
SELECT dim_id, count(*) AS cnt, sum(metrics) AS total
FROM facts WHERE body @@> 'alpha' AND body @@> 'beta' AND event_date >= '2025-07-01' GROUP BY dim_id;
RESET sift.enable_scan;

SELECT count(*) AS multi_diff FROM ((TABLE multi_hyb EXCEPT ALL TABLE multi_ref) UNION ALL (TABLE multi_ref EXCEPT ALL TABLE multi_hyb)) d;
DROP TABLE multi_hyb, multi_ref;

-- Unbounded high-hit-count query under tight work_mem (2MB): compact page-mask bitmap runs in 1 batch (no 174K-chunk cliff!)
SET work_mem = '2MB';
SELECT plan_providers('SELECT dim_id, count(*), sum(metrics) FROM facts WHERE body @@> ''common'' AND event_date >= ''2025-02-01'' GROUP BY dim_id') AS high_hit_provider,
	   plan_batches('SELECT dim_id, count(*), sum(metrics) FROM facts WHERE body @@> ''common'' AND event_date >= ''2025-02-01'' GROUP BY dim_id') = 1 AS single_batch_no_cliff;
RESET work_mem;

-- Parallel Sift Hybrid Scan on facts JOIN dims
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
ALTER TABLE facts SET (parallel_workers = 2);

SELECT plan_providers('SELECT d.region, count(*) AS cnt, sum(f.metrics) AS total FROM facts f JOIN dims d ON f.dim_id = d.id WHERE f.body @@> ''alpha'' AND f.event_date >= ''2025-04-01'' GROUP BY d.region') AS par_join_provider;

-- Prove parallel workers actually launched on a Parallel Aware Sift Hybrid Scan (not silent serial fallback)
DO $$
DECLARE
	plan jsonb;
	w_launched int;
	par_hybrid bool;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) SELECT d.region, count(*) AS cnt, sum(f.metrics) AS total FROM facts f JOIN dims d ON f.dim_id = d.id WHERE f.body @@> ''alpha'' AND f.event_date >= ''2025-04-01'' GROUP BY d.region' INTO plan;
	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT
		max(COALESCE((n->>'Workers Launched')::int, 0)),
		bool_or(n->>'Custom Plan Provider' = 'Sift Hybrid Scan' AND COALESCE((n->>'Parallel Aware')::bool, false))
	INTO w_launched, par_hybrid
	FROM nodes;
	IF w_launched < 1 OR NOT par_hybrid THEN
		RAISE EXCEPTION 'expected Parallel Aware Sift Hybrid Scan with >= 1 worker launched, got workers=% par_hybrid=%', w_launched, par_hybrid;
	END IF;
END $$;

CREATE TEMP TABLE par_hyb AS
SELECT d.region, count(*) AS cnt, sum(f.metrics) AS total
FROM facts f JOIN dims d ON f.dim_id = d.id
WHERE f.body @@> 'alpha' AND f.event_date >= '2025-04-01' GROUP BY d.region;

SET max_parallel_workers_per_gather = 0;
SET sift.enable_scan = off;
CREATE TEMP TABLE par_ref AS
SELECT d.region, count(*) AS cnt, sum(f.metrics) AS total
FROM facts f JOIN dims d ON f.dim_id = d.id
WHERE f.body @@> 'alpha' AND f.event_date >= '2025-04-01' GROUP BY d.region;
RESET sift.enable_scan;
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
RESET min_parallel_index_scan_size;

SELECT count(*) AS par_join_diff FROM ((TABLE par_hyb EXCEPT ALL TABLE par_ref) UNION ALL (TABLE par_ref EXCEPT ALL TABLE par_hyb)) d;
DROP TABLE par_hyb, par_ref;

-- 3. sift.facets() on f2 doc-values (sift_col + sift_table), with NULLs, DML, and Format 2.0 parity
SELECT count(*) AS facets_col_diff FROM (
	(SELECT value, count FROM sift.facets('facts_bm25', 'facts_cat_kw', 'alpha', 20, true)
	 EXCEPT ALL
	 SELECT lower(category), count(*) FROM facts WHERE body @@> 'alpha' GROUP BY lower(category))
	UNION ALL
	(SELECT lower(category), count(*) FROM facts WHERE body @@> 'alpha' GROUP BY lower(category)
	 EXCEPT ALL
	 SELECT value, count FROM sift.facets('facts_bm25', 'facts_cat_kw', 'alpha', 20, true))
) d;

-- DML updates & deletes reflected identically in f2 facets vs Format 2.0 fallback
DELETE FROM facts WHERE id % 15 = 0;
UPDATE facts SET category = 'cat_updated' WHERE id % 25 = 0;

SELECT count(*) AS facets_dml_diff FROM (
	(SELECT value, count FROM sift.facets('facts_bm25', 'facts_cat_kw', 'alpha', 20, true)
	 EXCEPT ALL
	 SELECT lower(category), count(*) FROM facts WHERE body @@> 'alpha' GROUP BY lower(category))
	UNION ALL
	(SELECT lower(category), count(*) FROM facts WHERE body @@> 'alpha' GROUP BY lower(category)
	 EXCEPT ALL
	 SELECT value, count FROM sift.facets('facts_bm25', 'facts_cat_kw', 'alpha', 20, true))
) d;

-- Format 2.0 fallback produces identical facet counts; prove f2 fast path fired under 2.1 and fell back under 2.0
SELECT count(*) > 0 AS f21_facet_reset FROM sift._test_read_stats(true);
CREATE TEMP TABLE f21_facets AS SELECT value, count FROM sift.facets('facts_bm25', 'facts_cat_kw', 'alpha', 20, true);
SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facets') > 0 AS f21_used_f2_facets,
	   (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facet_fallbacks') = 0 AS f21_no_fallback;
SET sift.format_version = '2.0';
SELECT count(*) > 0 AS f20_facet_reset FROM sift._test_read_stats(true);
CREATE TEMP TABLE f20_facets AS SELECT value, count FROM sift.facets('facts_bm25', 'facts_cat_kw', 'alpha', 20, true);
SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facets') = 0 AS f20_skipped_f2_facets,
	   (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facet_fallbacks') > 0 AS f20_used_fallback;
SET sift.format_version = '2.1';
SELECT count(*) AS f21_vs_f20_facets_diff FROM ((TABLE f21_facets EXCEPT ALL TABLE f20_facets) UNION ALL (TABLE f20_facets EXCEPT ALL TABLE f21_facets)) d;
DROP TABLE f21_facets, f20_facets;

-- sift.facets() directly over sift_table f2 doc-values
CREATE TABLE facts_tbl (
	id int PRIMARY KEY,
	category text,
	body text NOT NULL
) USING sift_table;
INSERT INTO facts_tbl
SELECT i,
	CASE WHEN i % 8 = 0 THEN NULL ELSE 'grp_' || (i % 5) END,
	CASE WHEN i % 2 = 0 THEN 'alpha doc' ELSE 'beta doc' END
FROM generate_series(1, 2000) i;
SET client_min_messages = warning;
CREATE INDEX facts_tbl_bm25 ON facts_tbl USING sift (body);
CREATE INDEX facts_tbl_cat_kw ON facts_tbl USING sift (category) WITH (analyzer = keyword);
RESET client_min_messages;

SELECT count(*) > 0 AS tbl_facet_reset FROM sift._test_read_stats(true);
SELECT count(*) AS facets_tbl_diff FROM (
	(SELECT value, count FROM sift.facets('facts_tbl_bm25', 'facts_tbl_cat_kw', 'alpha', 20, true)
	 EXCEPT ALL
	 SELECT lower(category), count(*) FROM facts_tbl WHERE body @@> 'alpha' GROUP BY lower(category))
	UNION ALL
	(SELECT lower(category), count(*) FROM facts_tbl WHERE body @@> 'alpha' GROUP BY lower(category)
	 EXCEPT ALL
	 SELECT value, count FROM sift.facets('facts_tbl_bm25', 'facts_tbl_cat_kw', 'alpha', 20, true))
) d;
SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facets') > 0 AS tbl_used_f2_facets,
	   (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facet_fallbacks') = 0 AS tbl_no_fallback;

-- 4. Tight-work_mem multi-chunk sift.facets() over f2 doc-values with RLS enabled matches SQL GROUP BY
CREATE ROLE par_f21_reader;
GRANT USAGE ON SCHEMA sift TO par_f21_reader;
GRANT SELECT ON facts TO par_f21_reader;
ALTER TABLE facts ENABLE ROW LEVEL SECURITY;
CREATE POLICY par_f21_dim_even ON facts FOR SELECT TO par_f21_reader USING (dim_id % 2 = 0);

SELECT count(*) > 0 AS rls_facet_reset FROM sift._test_read_stats(true);
BEGIN;
SET LOCAL work_mem = '64kB';
SET LOCAL ROLE par_f21_reader;
SELECT count(*) AS facets_rls_chunked_diff FROM (
	(SELECT value, count FROM sift.facets('facts_bm25', 'facts_cat_kw', 'common', 20, true)
	 EXCEPT ALL
	 SELECT lower(category), count(*) FROM facts WHERE body @@> 'common' GROUP BY lower(category))
	UNION ALL
	(SELECT lower(category), count(*) FROM facts WHERE body @@> 'common' GROUP BY lower(category)
	 EXCEPT ALL
	 SELECT value, count FROM sift.facets('facts_bm25', 'facts_cat_kw', 'common', 20, true))
) d;
COMMIT;
SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facets') > 0 AS rls_used_f2_facets,
	   (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facet_fallbacks') = 0 AS rls_no_fallback;

DROP POLICY par_f21_dim_even ON facts;
ALTER TABLE facts DISABLE ROW LEVEL SECURITY;
REVOKE SELECT ON facts FROM par_f21_reader;
REVOKE USAGE ON SCHEMA sift FROM par_f21_reader;
DROP ROLE par_f21_reader;

-- 5. Quarantining facts_col causes sift.facets() to fall back to healthy keyword index with exact GROUP BY parity
SET sift.on_corruption = quarantine;
DO $$
BEGIN
	PERFORM sift._test_raise_extending('facts_col', 'index', false);
EXCEPTION WHEN OTHERS THEN
	NULL;
END $$;
SELECT index FROM sift.quarantine WHERE index = 'facts_col'::regclass;
SELECT count(*) > 0 AS quar_facet_reset FROM sift._test_read_stats(true);
SELECT count(*) AS facets_quar_diff FROM (
	(SELECT value, count FROM sift.facets('facts_bm25', 'facts_cat_kw', 'alpha', 20, true)
	 EXCEPT ALL
	 SELECT lower(category), count(*) FROM facts WHERE body @@> 'alpha' GROUP BY lower(category))
	UNION ALL
	(SELECT lower(category), count(*) FROM facts WHERE body @@> 'alpha' GROUP BY lower(category)
	 EXCEPT ALL
	 SELECT value, count FROM sift.facets('facts_bm25', 'facts_cat_kw', 'alpha', 20, true))
) d;
SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facets') = 0 AS quar_skipped_f2_facets,
	   (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facet_fallbacks') > 0 AS quar_used_fallback;
RESET sift.on_corruption;

-- 6. Format 1 sift_col index on an RLS-enabled table is skipped cleanly by f2_facet (no RLS error) with exact GROUP BY parity
CREATE TABLE facts_f1 (
	id int PRIMARY KEY,
	dim_id int NOT NULL,
	category text,
	body text NOT NULL
);
INSERT INTO facts_f1
SELECT i, 1 + (i % 10), CASE WHEN i % 7 = 0 THEN NULL ELSE 'f1cat_' || (i % 4) END,
	CASE WHEN i % 2 = 0 THEN 'alpha common' ELSE 'beta common' END
FROM generate_series(1, 500) i;
SET client_min_messages = warning;
SET sift.test_create_format1 = on;
CREATE INDEX facts_f1_col ON facts_f1 USING sift_col (dim_id, category);
SET sift.test_create_format1 = off;
CREATE INDEX facts_f1_bm25 ON facts_f1 USING sift (body);
CREATE INDEX facts_f1_cat_kw ON facts_f1 USING sift (category) WITH (analyzer = keyword);
RESET client_min_messages;
CREATE ROLE par_f21_f1_reader;
GRANT USAGE ON SCHEMA sift TO par_f21_f1_reader;
GRANT SELECT ON facts_f1 TO par_f21_f1_reader;
ALTER TABLE facts_f1 ENABLE ROW LEVEL SECURITY;
CREATE POLICY par_f21_f1_even ON facts_f1 FOR SELECT TO par_f21_f1_reader USING (dim_id % 2 = 0);
SELECT count(*) > 0 AS f1_rls_facet_reset FROM sift._test_read_stats(true);
BEGIN;
SET LOCAL ROLE par_f21_f1_reader;
SELECT count(*) AS facets_f1_rls_diff FROM (
	(SELECT value, count FROM sift.facets('facts_f1_bm25', 'facts_f1_cat_kw', 'common', 20, true)
	 EXCEPT ALL
	 SELECT lower(category), count(*) FROM facts_f1 WHERE body @@> 'common' GROUP BY lower(category))
	UNION ALL
	(SELECT lower(category), count(*) FROM facts_f1 WHERE body @@> 'common' GROUP BY lower(category)
	 EXCEPT ALL
	 SELECT value, count FROM sift.facets('facts_f1_bm25', 'facts_f1_cat_kw', 'common', 20, true))
) d;
COMMIT;
SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facets') = 0 AS f1_rls_skipped_f2_facets,
	   (SELECT value FROM sift._test_read_stats() WHERE key = 'f2_facet_fallbacks') > 0 AS f1_rls_used_fallback;
DROP POLICY par_f21_f1_even ON facts_f1;
ALTER TABLE facts_f1 DISABLE ROW LEVEL SECURITY;
REVOKE SELECT ON facts_f1 FROM par_f21_f1_reader;
REVOKE USAGE ON SCHEMA sift FROM par_f21_f1_reader;
DROP ROLE par_f21_f1_reader;
DROP TABLE facts_f1;

DROP FUNCTION plan_providers(text), plan_batches(text);
DROP TABLE facts_tbl, facts, facts_part, dims;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
