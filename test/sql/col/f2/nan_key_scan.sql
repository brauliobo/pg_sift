-- A numeric NaN is a NULL of its leaf that sorts with the NULLs of the key, above every number as PostgreSQL orders it: the scans of a sift_col index (plain, bitmap, aggregate) by
-- every key_order and of a sift_table answer the comparisons of a numeric, float8 and float4 column with NaN, the infinities and numbers as the heap does, after rows with NaN and NULL
-- land in a part of their own and after the parts are compacted. Only the predicates whose answer differs from the heap's are listed.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;
SET sift.test_limits = 'f2_granule_rows=2048';

CREATE FUNCTION nk_load(t text, first bool) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	IF first THEN
		EXECUTE format('INSERT INTO %I SELECT i %% 3, i / 10.0, i / 10.0, i / 10.0, i FROM generate_series(1, 6000) i', t);
	ELSE
		EXECUTE format($q$INSERT INTO %I SELECT i %% 3, x, CASE WHEN i %% 11 = 0 THEN (-1) ^ i * 'Infinity'::float8 ELSE x END, CASE WHEN i %% 11 = 0 THEN (-1) ^ i * 'Infinity'::float4 ELSE x END, -i
		FROM generate_series(1, 3000) i, LATERAL (SELECT CASE WHEN i %% 3 = 0 THEN 'NaN'::numeric WHEN i %% 7 = 0 THEN NULL ELSE 1100 + i / 10.0 END AS x) s$q$, t);
	END IF;
END $$;

CREATE TABLE nk_heap (k int, x numeric(12, 2), f8 float8, f4 float4, v int);
SELECT nk_load('nk_heap', true), nk_load('nk_heap', false);

CREATE TABLE nk_cases (tbl text, key_order text);
INSERT INTO nk_cases VALUES ('nk_none', NULL), ('nk_asc', 'x'), ('nk_desc', 'x DESC'), ('nk_first', 'x NULLS FIRST'), ('nk_desc_last', 'x DESC NULLS LAST'), ('nk_pair', 'k, x');
DO $$
DECLARE c record;
BEGIN
	FOR c IN SELECT * FROM nk_cases LOOP
		EXECUTE format('CREATE TABLE %I (k int, x numeric(12, 2), f8 float8, f4 float4, v int) WITH (autovacuum_enabled = false)', c.tbl);
		PERFORM nk_load(c.tbl, true);
		EXECUTE format('CREATE INDEX ON %I USING sift_col (k sift.col_int4_ops, x, f8, f4, v sift.col_int4_ops)%s', c.tbl,
			CASE WHEN c.key_order IS NULL THEN '' ELSE format(' WITH (key_order = %L)', c.key_order) END);
		PERFORM nk_load(c.tbl, false);
	END LOOP;
END $$;
VACUUM (FREEZE) nk_none, nk_asc, nk_desc, nk_first, nk_desc_last, nk_pair;

CREATE TABLE nk_table (k int, x numeric(12, 2), f8 float8, f4 float4, v int) USING sift_table;
SELECT sift.table_set_option('nk_table', 'key_order', 'x') IS NOT NULL AS keyed;
SELECT nk_load('nk_table', true), nk_load('nk_table', false);
SELECT sift.table_maintain('nk_table') IS NOT NULL AS maintained;

CREATE TABLE nk_preds (p text);
INSERT INTO nk_preds SELECT replace(p, 'c', c) FROM unnest(ARRAY['x', 'f8', 'f4']) c, unnest(ARRAY[
	'c = ''NaN''', 'c <> ''NaN''', 'c > 1200', 'c >= 1200', 'c < 1200', 'c <= 1200', 'c BETWEEN 1200 AND ''NaN''', 'c BETWEEN 1 AND 50', 'c IS NOT NULL', 'c IS NULL',
	'c IN (''NaN'', 5)', 'c IN (5, 1200.5)', 'c > ''NaN''', 'c >= ''NaN''', 'c < ''NaN''', 'c <= ''NaN''', 'c > 1200 AND c < 1300', 'c >= 1200 AND c <> ''NaN''',
	'c > -1 AND c IS NOT NULL', 'k = 1 AND c > 1200', 'k = 2 AND c = ''NaN''', 'k IN (0, 2) AND c >= 1300']) p;
INSERT INTO nk_preds SELECT replace(p, 'c', c) FROM unnest(ARRAY['f8', 'f4']) c, unnest(ARRAY[
	'c = ''Infinity''', 'c = ''-Infinity''', 'c > ''Infinity''', 'c >= ''Infinity''', 'c < ''-Infinity''', 'c <= ''-Infinity''', 'c > ''-Infinity''',
	'c < ''Infinity''', 'c BETWEEN ''-Infinity'' AND ''Infinity''', 'c IN (''Infinity'', ''NaN'')', 'c > 1e30', 'c < -1e30']) p;

-- the rows of the predicate through the plan the mode leaves to the planner and through the heap twin, compared as multisets: the rows one has and the other has not
CREATE FUNCTION nk_diff(tbl text, p text, mode text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	PERFORM set_config('enable_seqscan', (mode = 'seq')::text, true), set_config('enable_indexscan', (mode = 'index')::text, true),
		set_config('enable_indexonlyscan', (mode = 'index')::text, true), set_config('enable_bitmapscan', (mode = 'bitmap')::text, true),
		set_config('sift.enable_agg', (mode = 'agg')::text, true);
	IF mode = 'agg' THEN
		EXECUTE format('CREATE TEMP TABLE nk_on AS SELECT count(*) AS n, sum(v) AS s FROM %I WHERE %s', tbl, p);
		EXECUTE format('CREATE TEMP TABLE nk_off AS SELECT count(*) AS n, sum(v) AS s FROM nk_heap WHERE %s', p);
	ELSE
		EXECUTE format('CREATE TEMP TABLE nk_on AS SELECT k, x, f8, f4, v FROM %I WHERE %s', tbl, p);
		EXECUTE format('CREATE TEMP TABLE nk_off AS SELECT k, x, f8, f4, v FROM nk_heap WHERE %s', p);
	END IF;
	SELECT count(*) INTO n FROM ((TABLE nk_on EXCEPT ALL TABLE nk_off) UNION ALL (TABLE nk_off EXCEPT ALL TABLE nk_on)) d;
	DROP TABLE nk_on, nk_off;
	RETURN n;
END $$;

CREATE TEMP TABLE nk_runs AS
SELECT c.tbl, m.mode, p.p, nk_diff(c.tbl, p.p, m.mode) AS diff
FROM (SELECT tbl FROM nk_cases UNION ALL VALUES ('nk_table')) c, nk_preds p, unnest(ARRAY['index', 'bitmap', 'agg', 'seq']) m(mode)
WHERE c.tbl <> 'nk_table' OR m.mode IN ('seq', 'agg');
SELECT count(*) AS checks, count(*) FILTER (WHERE diff <> 0) AS wrong FROM nk_runs;
SELECT tbl, mode, p, diff FROM nk_runs WHERE diff <> 0 ORDER BY 1, 2, 3;

-- compacted: the part of the NaN rows is merged with the first one
SELECT count(*) AS compacted FROM nk_cases c, LATERAL sift._test_f2_compact((SELECT indexrelid FROM pg_index WHERE indrelid = c.tbl::regclass), 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts((SELECT indexrelid FROM pg_index WHERE indrelid = c.tbl::regclass), 1, NULL)), false, false) x;
SELECT count(*) AS check_errors FROM nk_cases c, LATERAL sift.check((SELECT indexrelid FROM pg_index WHERE indrelid = c.tbl::regclass), true) e;
CREATE TEMP TABLE nk_compacted AS SELECT c.tbl, p.p, nk_diff(c.tbl, p.p, 'index') AS diff FROM nk_cases c, nk_preds p;
SELECT count(*) AS checks, count(*) FILTER (WHERE diff <> 0) AS wrong FROM nk_compacted;
SELECT tbl, p, diff FROM nk_compacted WHERE diff <> 0 ORDER BY 1, 2;

DROP TABLE nk_none, nk_asc, nk_desc, nk_first, nk_desc_last, nk_pair, nk_table, nk_heap, nk_cases, nk_preds;
DROP FUNCTION nk_load(text, bool), nk_diff(text, text, text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
