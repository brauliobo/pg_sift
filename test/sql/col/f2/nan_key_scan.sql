-- A numeric NaN is a NULL of its leaf that sorts with the NULLs of the key, above every number as PostgreSQL orders it: the scans of a sift_col index (plain, bitmap, aggregate) by
-- every key_order, the lead column or a later one of a composite key, and of a sift_table answer the comparisons of a numeric, numeric(24, 2), float8 and float4 column with NaN, the
-- infinities and numbers as the heap does, with NaN rows under every k, after rows with NaN and NULL land in a part of their own, after a part of NaN rows alone and after the parts
-- are compacted. Only the predicates whose answer differs from the heap's are listed.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;
SET sift.test_limits = 'f2_granule_rows=2048';

CREATE FUNCTION nk_load(t text, part int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	IF part = 1 THEN
		EXECUTE format('INSERT INTO %I SELECT i %% 3, i / 10.0, i / 10.0, i / 10.0, i / 10.0, i FROM generate_series(1, 6000) i', t);
	ELSIF part = 2 THEN
		EXECUTE format($q$INSERT INTO %I SELECT i %% 3, x, CASE WHEN i %% 11 = 0 THEN (-1) ^ i * 'Infinity'::float8 ELSE x END, CASE WHEN i %% 11 = 0 THEN (-1) ^ i * 'Infinity'::float4 ELSE x END, x, -i
		FROM generate_series(1, 3000) i, LATERAL (SELECT CASE WHEN i %% 5 = 0 THEN 'NaN'::numeric WHEN i %% 7 = 0 THEN NULL ELSE 1100 + i / 10.0 END AS x) s$q$, t);
	ELSE
		EXECUTE format($q$INSERT INTO %I SELECT i %% 3, 'NaN', 'NaN', 'NaN', 'NaN', -100000 - i FROM generate_series(1, 30) i$q$, t);
	END IF;
END $$;

CREATE TABLE nk_heap (k int, x numeric(12, 2), f8 float8, f4 float4, w numeric(24, 2), v int);
SELECT nk_load('nk_heap', 1), nk_load('nk_heap', 2), nk_load('nk_heap', 3);

-- the second load is promoted to a part of its own, the NaN rows of the third stay in the write buffer until VACUUM makes them a part of NaN rows alone
CREATE TABLE nk_cases (tbl text, key_order text);
INSERT INTO nk_cases VALUES ('nk_none', NULL), ('nk_asc', 'x'), ('nk_desc', 'x DESC'), ('nk_first', 'x NULLS FIRST'), ('nk_desc_last', 'x DESC NULLS LAST'),
	('nk_pair', 'k, x'), ('nk_pair_first', 'k, x NULLS FIRST'), ('nk_pair_desc', 'k, x DESC'), ('nk_pair_desc_last', 'k, x DESC NULLS LAST');
DO $$
DECLARE c record;
BEGIN
	FOR c IN SELECT * FROM nk_cases LOOP
		EXECUTE format('CREATE TABLE %I (k int, x numeric(12, 2), f8 float8, f4 float4, w numeric(24, 2), v int) WITH (autovacuum_enabled = false)', c.tbl);
		PERFORM nk_load(c.tbl, 1);
		EXECUTE format('CREATE INDEX %I ON %I USING sift_col (k sift.col_int4_ops, x, f8, f4, w, v sift.col_int4_ops)%s', c.tbl || '_col', c.tbl,
			CASE WHEN c.key_order IS NULL THEN '' ELSE format(' WITH (key_order = %L)', c.key_order) END);
		PERFORM nk_load(c.tbl, 2);
		PERFORM sift.promote((c.tbl || '_col')::regclass);
		PERFORM nk_load(c.tbl, 3);
	END LOOP;
END $$;
VACUUM (FREEZE) nk_none, nk_asc, nk_desc, nk_first, nk_desc_last, nk_pair, nk_pair_first, nk_pair_desc, nk_pair_desc_last;

CREATE TABLE nk_tables (tbl text, key_order text);
INSERT INTO nk_tables VALUES ('nk_table', 'x'), ('nk_table_pair', 'k, x');
DO $$
DECLARE c record;
BEGIN
	FOR c IN SELECT * FROM nk_tables LOOP
		EXECUTE format('CREATE TABLE %I (k int, x numeric(12, 2), f8 float8, f4 float4, w numeric(24, 2), v int) USING sift_table', c.tbl);
		PERFORM sift.table_set_option(c.tbl::regclass, 'key_order', c.key_order);
		PERFORM nk_load(c.tbl, 1);
		PERFORM nk_load(c.tbl, 2);
		PERFORM sift.promote(c.tbl::regclass);
		PERFORM nk_load(c.tbl, 3);
		PERFORM sift.promote(c.tbl::regclass);
		PERFORM sift.maintain(c.tbl::regclass);
	END LOOP;
END $$;

CREATE TABLE nk_preds (p text);
INSERT INTO nk_preds SELECT replace(p, 'c', c) FROM unnest(ARRAY['x', 'f8', 'f4', 'w']) c, unnest(ARRAY[
	'c = ''NaN''', 'c <> ''NaN''', 'c > 1200', 'c >= 1200', 'c < 1200', 'c <= 1200', 'c BETWEEN 1200 AND ''NaN''', 'c BETWEEN 1 AND 50', 'c IS NOT NULL', 'c IS NULL',
	'c IN (''NaN'', 5)', 'c IN (5, 1200.5)', 'c > ''NaN''', 'c >= ''NaN''', 'c < ''NaN''', 'c <= ''NaN''', 'c > 1200 AND c < 1300', 'c >= 1200 AND c <> ''NaN''',
	'c > -1 AND c IS NOT NULL', 'c > 92233720368547758.07', 'k = 0 AND c > 1200', 'k = 1 AND c >= 1200', 'k = 1 AND c > 92233720368547758.07', 'k = 2 AND c = ''NaN''',
	'k = 1 AND c IS NOT NULL', 'k IN (0, 2) AND c >= 1300', 'k IN (1, 2) AND c > 1200 AND c IS NOT NULL']) p;
INSERT INTO nk_preds SELECT replace(p, 'c', c) FROM unnest(ARRAY['f8', 'f4']) c, unnest(ARRAY[
	'c = ''Infinity''', 'c = ''-Infinity''', 'c > ''Infinity''', 'c >= ''Infinity''', 'c < ''-Infinity''', 'c <= ''-Infinity''', 'c > ''-Infinity''',
	'c < ''Infinity''', 'c BETWEEN ''-Infinity'' AND ''Infinity''', 'c IN (''Infinity'', ''NaN'')', 'c > 1e30', 'c < -1e30']) p;
INSERT INTO nk_preds SELECT replace(p, 'c', c) FROM unnest(ARRAY['x', 'f8', 'w']) c, unnest(ARRAY[
	'(k, c) > (1, 1200)', '(k, c) >= (1, 1200)', '(k, c) < (2, 1200)', '(k, c) <= (2, 1200)', '(k, c) > (1, ''NaN'')', '(k, c) >= (1, ''NaN'')',
	'(k, c) < (1, ''NaN'')', '(k, c) <= (1, ''NaN'')', '(k, c) > (1, 92233720368547758.07)', '(k, c) < (2, -1)']) p;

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
		EXECUTE format('CREATE TEMP TABLE nk_on AS SELECT k, x, f8, f4, w, v FROM %I WHERE %s', tbl, p);
		EXECUTE format('CREATE TEMP TABLE nk_off AS SELECT k, x, f8, f4, w, v FROM nk_heap WHERE %s', p);
	END IF;
	SELECT count(*) INTO n FROM ((TABLE nk_on EXCEPT ALL TABLE nk_off) UNION ALL (TABLE nk_off EXCEPT ALL TABLE nk_on)) d;
	DROP TABLE nk_on, nk_off;
	RETURN n;
END $$;

CREATE TEMP TABLE nk_runs AS
SELECT c.tbl, m.mode, p.p, nk_diff(c.tbl, p.p, m.mode) AS diff
FROM (SELECT tbl, false AS heap_table FROM nk_cases UNION ALL SELECT tbl, true FROM nk_tables) c, nk_preds p, unnest(ARRAY['index', 'bitmap', 'agg', 'seq']) m(mode)
WHERE m.mode IN ('seq', 'agg') = c.heap_table OR m.mode = 'agg';
SELECT count(*) AS checks, count(*) FILTER (WHERE diff <> 0) AS wrong FROM nk_runs;
SELECT tbl, mode, p, diff FROM nk_runs WHERE diff <> 0 ORDER BY 1, 2, 3;

-- the arms of a UNION ALL on one composite index in one pass, the lead keys of the arms joined into one key set, each arm's NaN rows counted
CREATE FUNCTION nk_arms(tbl text) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT 1 AS a, count(*) AS n, sum(v) AS s FROM %1$I WHERE k = 0 AND x > 1200 UNION ALL SELECT 2, count(*), sum(v) FROM %1$I WHERE k = 2 AND x >= 1300
		UNION ALL SELECT 3, count(*), sum(v) FROM %1$I WHERE k = 1 AND x IS NOT NULL', tbl) $$;
CREATE FUNCTION nk_arms_diff(tbl text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE format('SELECT count(*) FROM (((%1$s) EXCEPT ALL (%2$s)) UNION ALL ((%2$s) EXCEPT ALL (%1$s))) d', nk_arms(tbl), nk_arms('nk_heap')) INTO n;
	RETURN n;
END $$;
SET enable_seqscan = off;
SELECT tbl, sift_helpers.agg_arms_in_one_pass(nk_arms(tbl)) AS arms_shared, nk_arms_diff(tbl) AS diff FROM nk_cases WHERE key_order LIKE 'k, x%' ORDER BY 1;
RESET enable_seqscan;

-- compacted: the parts of the NaN rows are merged with the first one
SELECT count(*) AS compacted FROM nk_cases c, LATERAL sift._test_f2_compact((c.tbl || '_col')::regclass, 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::int8[] FROM sift._test_f2_parts((c.tbl || '_col')::regclass, 1, NULL)), false, false) x;
SELECT count(*) AS check_errors FROM nk_cases c, LATERAL sift.check((c.tbl || '_col')::regclass, true) e;
CREATE TEMP TABLE nk_compacted AS SELECT c.tbl, p.p, nk_diff(c.tbl, p.p, 'index') AS diff FROM nk_cases c, nk_preds p;
SELECT count(*) AS checks, count(*) FILTER (WHERE diff <> 0) AS wrong FROM nk_compacted;
SELECT tbl, p, diff FROM nk_compacted WHERE diff <> 0 ORDER BY 1, 2;

DROP TABLE nk_none, nk_asc, nk_desc, nk_first, nk_desc_last, nk_pair, nk_pair_first, nk_pair_desc, nk_pair_desc_last, nk_table, nk_table_pair,
	nk_heap, nk_cases, nk_tables, nk_preds;
DROP FUNCTION nk_load(text, int), nk_diff(text, text, text), nk_arms(text), nk_arms_diff(text);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
