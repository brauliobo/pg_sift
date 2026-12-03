-- Priority 2 Batch 2: Mixed Format 2.0 + 2.1 in-place upgrade + parallel hybrid BM25 + f2 OLAP + sift.facets()
-- Builds a docs table with Format 2.0 BM25 + 2.0 f2 parts, upgrades in-place to 2.1 so new flushes emit
-- Format 2.1 (64-bit BM25/FST + 2.1 f2 + SEC_DYN_JSONB) in the SAME relation, and verifies parallel hybrid
-- @@> + f2 OLAP + sift.facets() (Workers Launched >= 1, Sift Hybrid Scan, 0 EXCEPT ALL diff vs PG SeqScan)
-- both BEFORE and AFTER VACUUM + compaction.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION check_par_hybrid(label text, q text)
RETURNS TABLE(case_name text, uses_hybrid bool, workers_ok bool, diff_rows bigint)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	w_launched int;
BEGIN
	case_name := label;
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT
		bool_or(COALESCE(n->>'Custom Plan Provider', '') ~ '^Sift Hybrid'),
		COALESCE(max((n->>'Workers Launched')::int), 0)
	INTO uses_hybrid, w_launched
	FROM nodes;
	workers_ok := w_launched >= 1;

	EXECUTE 'CREATE TEMP TABLE _hyb_on AS ' || q;
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _hyb_off AS ' || q;
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	PERFORM set_config('max_parallel_workers_per_gather', '2', true);

	SELECT count(*) INTO diff_rows FROM (
		(SELECT * FROM _hyb_on EXCEPT ALL SELECT * FROM _hyb_off)
		UNION ALL
		(SELECT * FROM _hyb_off EXCEPT ALL SELECT * FROM _hyb_on)
	) d;
	DROP TABLE _hyb_on, _hyb_off;
	RETURN NEXT;
END $$;

-- ============================================================================
-- 1. Build Format 2.0 docs (sift_col + BM25) and docs_tbl (sift_table + BM25)
-- ============================================================================
SET sift.format_version = '2.0';

CREATE TABLE docs (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	category text,
	event_date date NOT NULL,
	metric int NOT NULL,
	dims jsonb NOT NULL,
	body text NOT NULL,
	pad text NOT NULL
);

INSERT INTO docs
SELECT i,
	1 + (i % 30),
	CASE WHEN i % 10 = 0 THEN NULL ELSE 'cat_' || (i % 6) END,
	date '2025-01-01' + (i % 180),
	(i * 11) % 500,
	jsonb_build_object('tier', i % 5, 'flag', (i % 3 = 0), 'k20_' || (i % 20), i),
	concat_ws(' ',
		'common',
		CASE WHEN i % 2 = 0 THEN 'alpha' END,
		CASE WHEN i % 3 = 0 THEN 'beta' END,
		'tok' || (i % 23)),
	repeat('p', 320)
FROM generate_series(1, 12000) i;

CREATE INDEX docs_bm25 ON docs USING sift (body);
CREATE INDEX docs_cat_kw ON docs USING sift (category) WITH (analyzer = keyword);
CREATE INDEX docs_col ON docs USING sift_col (event_date, entity_id, metric, category, dims);
VACUUM ANALYZE docs;

-- Also build a Format 2.0 sift_table with JSONB + BM25 to test mixed 2.0 + 2.1 SEC_DYN_JSONB in same relation
CREATE TABLE docs_tbl (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	category text,
	event_date date NOT NULL,
	metric int NOT NULL,
	dims jsonb NOT NULL,
	body text NOT NULL
) USING sift_table;

INSERT INTO docs_tbl
SELECT id, entity_id, category, event_date, metric, dims, body
FROM docs WHERE id <= 6000;
SELECT sift.promote('docs_tbl') >= 0 AS tbl_f20_promoted;
CREATE INDEX docs_tbl_bm25 ON docs_tbl USING sift (body);
CREATE INDEX docs_tbl_cat_kw ON docs_tbl USING sift (category) WITH (analyzer = keyword);
VACUUM ANALYZE docs_tbl;

SELECT bool_and(hdr_version = 1 AND NOT desc_f21) AS col_starts_20
FROM sift._test_f2_part_versions('docs_col');
SELECT bool_and(hdr_version = 1 AND NOT desc_f21) AS tbl_starts_20
FROM sift._test_f2_part_versions('docs_tbl');

-- ============================================================================
-- 2. Upgrade in-place to Format 2.1 and append new 2.1 flushes into SAME relations
-- ============================================================================
SET sift.format_version = '2.1';
SELECT sift._test_bm25_upgrade_format('docs_bm25') AS bm25_upgraded,
       sift._test_bm25_upgrade_format('docs_cat_kw') AS kw_upgraded,
       sift._test_bm25_upgrade_format('docs_tbl_bm25') AS tbl_bm25_upgraded,
       sift._test_bm25_upgrade_format('docs_tbl_cat_kw') AS tbl_kw_upgraded,
       sift._test_f2_upgrade_format('docs_col', 1, 0) AS col_upgraded,
       sift._test_f2_upgrade_format('docs_tbl', 1, 0) AS tbl_upgraded;

-- Append 12,000 more rows under Format 2.1 (with messy dynamic JSONB keys + mixed types)
INSERT INTO docs
SELECT i,
	1 + (i % 30),
	CASE WHEN i % 10 = 0 THEN NULL ELSE 'cat_' || (i % 6) END,
	date '2025-07-01' + (i % 180),
	(i * 13) % 500,
	jsonb_build_object(
		'tier', CASE WHEN i % 40 = 0 THEN to_jsonb('mixed_' || i) ELSE to_jsonb(i % 5) END,
		'score', i * 10,
		'dyn_' || (i % 150), 'v' || (i % 19)
	),
	concat_ws(' ',
		'common',
		CASE WHEN i % 2 = 0 THEN 'alpha' END,
		CASE WHEN i % 3 = 0 THEN 'beta' END,
		'gamma',
		'tok' || (i % 23)),
	repeat('q', 320)
FROM generate_series(12001, 24000) i;
SELECT sift.promote('docs_col') >= 0 AS col_f21_promoted;
SELECT sift.promote('docs_bm25') >= 0 AS bm25_f21_promoted;
VACUUM ANALYZE docs;

INSERT INTO docs_tbl
SELECT id, entity_id, category, event_date, metric, dims, body
FROM docs WHERE id BETWEEN 12001 AND 18000;
SELECT sift.promote('docs_tbl') >= 0 AS tbl_f21_promoted;
SELECT sift.promote('docs_tbl_bm25') >= 0 AS tbl_bm25_f21_promoted;
VACUUM ANALYZE docs_tbl;

-- Verify mixed 2.0 + 2.1 parts coexist in the SAME relation, and docs_tbl 2.1 part carries SEC_DYN_JSONB
SELECT count(*) FILTER (WHERE hdr_version = 1 AND NOT desc_f21) > 0 AS col_has_20,
       count(*) FILTER (WHERE hdr_version = 2 AND desc_f21) > 0 AS col_has_21
FROM sift._test_f2_part_versions('docs_col');

SELECT count(*) FILTER (WHERE hdr_version = 1 AND NOT desc_f21) > 0 AS tbl_has_20,
       count(*) FILTER (WHERE hdr_version = 2 AND (fmt21_flags & 2) = 2 AND desc_f21) > 0 AS tbl_has_21_dyn
FROM sift._test_f2_part_versions('docs_tbl');

-- ============================================================================
-- 3. Parallel hybrid @@> + f2 OLAP + sift.facets() BEFORE compaction (mixed 2.0 + 2.1)
-- ============================================================================
ALTER TABLE docs SET (parallel_workers = 2);
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

SELECT * FROM check_par_hybrid(
	'mixed_par_hybrid_alpha',
	$q$SELECT entity_id, count(*) AS cnt, sum(metric) AS total
	   FROM docs
	   WHERE body @@> 'alpha' AND event_date >= date '2025-03-01'
	   GROUP BY entity_id$q$
);

SELECT * FROM check_par_hybrid(
	'mixed_par_hybrid_multi_term',
	$q$SELECT category, count(*) AS cnt, sum(metric) AS total
	   FROM docs
	   WHERE body @@> 'alpha' AND body @@> 'beta' AND event_date >= date '2025-05-01'
	   GROUP BY category$q$
);

SELECT count(*) AS mixed_col_facets_diff FROM (
	(SELECT value, count FROM sift.facets('docs_bm25', 'docs_cat_kw', 'alpha', 20, true)
	 EXCEPT ALL
	 SELECT lower(category), count(*) FROM docs WHERE body @@> 'alpha' GROUP BY lower(category))
	UNION ALL
	(SELECT lower(category), count(*) FROM docs WHERE body @@> 'alpha' GROUP BY lower(category)
	 EXCEPT ALL
	 SELECT value, count FROM sift.facets('docs_bm25', 'docs_cat_kw', 'alpha', 20, true))
) d;

SELECT count(*) AS mixed_tbl_facets_diff FROM (
	(SELECT value, count FROM sift.facets('docs_tbl_bm25', 'docs_tbl_cat_kw', 'alpha', 20, true)
	 EXCEPT ALL
	 SELECT lower(category), count(*) FROM docs_tbl WHERE body @@> 'alpha' GROUP BY lower(category))
	UNION ALL
	(SELECT lower(category), count(*) FROM docs_tbl WHERE body @@> 'alpha' GROUP BY lower(category)
	 EXCEPT ALL
	 SELECT value, count FROM sift.facets('docs_tbl_bm25', 'docs_tbl_cat_kw', 'alpha', 20, true))
) d;

-- ============================================================================
-- 4. DML + VACUUM + compaction (2.0 + 2.1 -> pure 2.1), then re-verify parallel hybrid & facets
-- ============================================================================
DELETE FROM docs WHERE id % 23 = 0;
UPDATE docs SET metric = metric + 7, category = 'cat_upd' WHERE id % 31 = 0;
DELETE FROM docs_tbl WHERE id % 19 = 0;
UPDATE docs_tbl SET metric = metric + 5, category = 'cat_upd' WHERE id % 29 = 0;

VACUUM (FREEZE, ANALYZE) docs, docs_tbl;
SELECT sift.merge('docs_col', true) >= 0 AS col_merged,
       sift.merge('docs_bm25', true) >= 0 AS bm25_merged,
       sift.promote('docs_tbl') >= 0 AS tbl_promoted,
       sift.merge('docs_tbl', true) >= 0 AS tbl_merged,
       sift.merge('docs_tbl_bm25', true) >= 0 AS tbl_bm25_merged;

SELECT bool_and(hdr_version = 2 AND desc_f21) AS col_post_merge_all_21
FROM sift._test_f2_part_versions('docs_col');
SELECT bool_and(hdr_version = 2 AND desc_f21) AS tbl_post_merge_all_21
FROM sift._test_f2_part_versions('docs_tbl');

SELECT * FROM check_par_hybrid(
	'compacted_par_hybrid_alpha',
	$q$SELECT entity_id, count(*) AS cnt, sum(metric) AS total
	   FROM docs
	   WHERE body @@> 'alpha' AND event_date >= date '2025-03-01'
	   GROUP BY entity_id$q$
);

SELECT * FROM check_par_hybrid(
	'compacted_par_hybrid_gamma',
	$q$SELECT category, count(*) AS cnt, sum(metric) AS total
	   FROM docs
	   WHERE body @@> 'gamma' AND metric >= 100
	   GROUP BY category$q$
);

SELECT count(*) AS compacted_col_facets_diff FROM (
	(SELECT value, count FROM sift.facets('docs_bm25', 'docs_cat_kw', 'alpha', 20, true)
	 EXCEPT ALL
	 SELECT lower(category), count(*) FROM docs WHERE body @@> 'alpha' GROUP BY lower(category))
	UNION ALL
	(SELECT lower(category), count(*) FROM docs WHERE body @@> 'alpha' GROUP BY lower(category)
	 EXCEPT ALL
	 SELECT value, count FROM sift.facets('docs_bm25', 'docs_cat_kw', 'alpha', 20, true))
) d;

SELECT count(*) AS compacted_tbl_facets_diff FROM (
	(SELECT value, count FROM sift.facets('docs_tbl_bm25', 'docs_tbl_cat_kw', 'alpha', 20, true)
	 EXCEPT ALL
	 SELECT lower(category), count(*) FROM docs_tbl WHERE body @@> 'alpha' GROUP BY lower(category))
	UNION ALL
	(SELECT lower(category), count(*) FROM docs_tbl WHERE body @@> 'alpha' GROUP BY lower(category)
	 EXCEPT ALL
	 SELECT value, count FROM sift.facets('docs_tbl_bm25', 'docs_tbl_cat_kw', 'alpha', 20, true))
) d;

SELECT count(*) AS col_check_errs FROM sift.check('docs_col', true);
SELECT count(*) AS bm25_check_errs FROM sift.check('docs_bm25');
SELECT count(*) AS tbl_check_errs FROM sift.check('docs_tbl');

RESET min_parallel_index_scan_size;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;
DROP TABLE docs_tbl, docs CASCADE;
DROP FUNCTION check_par_hybrid(text, text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
