-- Ad-hoc Layer A OLAP without rollups on both sift_col and sift_table (Format 2.0):
--   (a) IN (5000+ ints) O(1) hash, NOT IN with NULLs (3VL), and vexpr CASE WHEN ... = ANY(...)
--   (b) Vectorized vexpr UTF-8 ILIKE / NOT ILIKE and POSIX regex (~, ~*, !~, !~*) in Top-N and Aggregate
--   (c) Mixed-type JSONB in 2 of 13 granules without blocking clean-granule pruning
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.test_create_format1 = off;
SET sift.agg_force = on;

-- Helper: verify exact differential parity vs PG SeqScan, Custom Scan pushdown, zero residual PG Filter, and pruned granules.
CREATE FUNCTION olap_check(q text, want_topn bool DEFAULT false,
	OUT same bool, OUT pushed bool, OUT no_filter bool, OUT pruned bigint)
LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	a text;
	b text;
	prov text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, E''\n'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, E''\n'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO b;
	same := a IS NOT DISTINCT FROM b;
	prov := coalesce(jsonb_path_query_first(p, '$.**."Custom Plan Provider"') #>> '{}', 'none');
	pushed := CASE
		WHEN want_topn THEN prov IN ('Sift Top-N', 'Sift Ordered Scan')
		ELSE prov ~ '^Sift '
	END;
	no_filter := NOT jsonb_path_exists(p, '$.**."Filter"');
	pruned := coalesce((jsonb_path_query_first(p, '$.**."Granules Pruned"') #>> '{}')::bigint, 0)
		+ coalesce((jsonb_path_query_first(p, '$.**."Pruned By Zone Map"') #>> '{}')::bigint, 0)
		+ coalesce((jsonb_path_query_first(p, '$.**."Pruned By Skip Index"') #>> '{}')::bigint, 0)
		+ coalesce((jsonb_path_query_first(p, '$.**."Pruned By Dictionary"') #>> '{}')::bigint, 0);
END $$;

-- Parallel helper: verify Gather (Workers Launched >= 1), Sift Custom Scan, zero residual PG Filter, pruned granules, and 0 EXCEPT ALL diff vs PG SeqScan.
CREATE FUNCTION olap_par_check(q text,
	OUT gather_ok bool, OUT pushed bool, OUT no_filter bool, OUT pruned bigint, OUT diff bigint)
LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	a text[];
	b text[];
	prov text;
BEGIN
	SET LOCAL max_parallel_workers_per_gather = 2;
	SET LOCAL parallel_setup_cost = 0;
	SET LOCAL parallel_tuple_cost = 0;
	SET LOCAL min_parallel_table_scan_size = 0;
	SET LOCAL min_parallel_index_scan_size = 0;
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q || ') r' INTO a;
	SET LOCAL max_parallel_workers_per_gather = 0;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q || ') r' INTO b;
	gather_ok := jsonb_path_exists(p, '$.**."Node Type" ? (@ == "Gather")')
		AND coalesce((jsonb_path_query_first(p, '$.**."Workers Launched"') #>> '{}')::int, 0) >= 1;
	prov := coalesce(jsonb_path_query_first(p, '$.**."Custom Plan Provider"') #>> '{}', 'none');
	pushed := prov ~ '^Sift ';
	no_filter := NOT jsonb_path_exists(p, '$.**."Filter"');
	pruned := coalesce((jsonb_path_query_first(p, '$.**."Granules Pruned"') #>> '{}')::bigint, 0)
		+ coalesce((jsonb_path_query_first(p, '$.**."Pruned By Zone Map"') #>> '{}')::bigint, 0)
		+ coalesce((jsonb_path_query_first(p, '$.**."Pruned By Skip Index"') #>> '{}')::bigint, 0)
		+ coalesce((jsonb_path_query_first(p, '$.**."Pruned By Dictionary"') #>> '{}')::bigint, 0);
	SELECT count(*) INTO diff FROM (
		(SELECT unnest(a) EXCEPT ALL SELECT unnest(b))
		UNION ALL
		(SELECT unnest(b) EXCEPT ALL SELECT unnest(a))
	) d;
END $$;

-- ============================================================================
-- Part (a) & (b): IN (5000+ ints) and vectorized vexpr UTF-8 ILIKE / regex
-- ============================================================================
CREATE TABLE facts (
	id int NOT NULL,
	entity_id int,
	label text,
	metric int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	i,
	CASE WHEN i % 250 = 0 THEN NULL ELSE 1 + ((i * 37) % 12000) END,
	CASE
		WHEN i % 200 = 0 THEN NULL
		WHEN i % 19 = 0 THEN 'Café_item_' || (i % 50)
		WHEN i % 23 = 0 THEN 'CAFÉ_UPPER_' || (i % 50)
		WHEN i % 29 = 0 THEN 'prefix_über_' || (i % 40)
		WHEN i % 31 = 0 THEN 'prefix_ÜBER_' || (i % 40)
		WHEN i % 37 = 0 THEN 'tag_ALPHA_1_' || (i % 30)
		WHEN i % 41 = 0 THEN 'tag_alpha_1_' || (i % 30)
		WHEN i % 43 = 0 THEN 'zz_aXb_mid_c_' || (i % 20)
		ELSE 'Row_' || (i % 100) || '_val_' || (i % 17)
	END,
	(i * 13) % 1000
FROM generate_series(1, 20000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, label, metric);
VACUUM (FREEZE, ANALYZE) facts;

CREATE TABLE facts_tbl (
	id int NOT NULL,
	entity_id int,
	label text,
	metric int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts_tbl SELECT * FROM facts;
VACUUM (FREEZE, ANALYZE) facts_tbl;

-- Build reusable 6,000-element and 5,000-element integer arrays (plus a NULL-element variant for 3VL)
SELECT
	(SELECT array_agg(x)::int[] FROM generate_series(1, 6000) x)::text AS arr6000,
	(SELECT array_agg(x)::int[] FROM generate_series(1, 5000) x)::text AS arr5000,
	(SELECT (array_agg(x) || ARRAY[NULL::int])::int[] FROM generate_series(1, 5000) x)::text AS arr5000_null
\gset

CREATE TEMP TABLE olap_cases (n serial, tag text, want_topn bool, tmpl text);
INSERT INTO olap_cases (tag, want_topn, tmpl) VALUES
	-- (a) 5000+ int IN hash, NOT IN with NULLs (3VL), and vexpr CASE WHEN ... = ANY(...)
	('in_6000_agg',
		false, format('SELECT count(*), sum(metric) FROM @T WHERE entity_id = ANY (%L::int[])', :'arr6000')),
	('not_in_5000_col_nulls',
		false, format('SELECT count(*), sum(metric) FROM @T WHERE NOT (entity_id = ANY (%L::int[]))', :'arr5000')),
	('not_in_5000_arr_null_3vl',
		false, format('SELECT count(*), sum(metric) FROM @T WHERE NOT (entity_id = ANY (%L::int[]))', :'arr5000_null')),
	('vexpr_case_in_5000_agg',
		false, format('SELECT CASE WHEN entity_id = ANY (%L::int[]) THEN 1 ELSE 0 END AS hit, count(*), sum(metric) FROM @T GROUP BY 1', :'arr5000')),
	('vexpr_case_in_5000_topn',
		true,  format('SELECT id FROM @T WHERE CASE WHEN entity_id = ANY (%L::int[]) THEN metric > 900 ELSE metric < 10 END ORDER BY id LIMIT 20', :'arr5000')),

	-- (b) Vectorized vexpr UTF-8 ILIKE / NOT ILIKE in Aggregate and Top-N
	('ilike_cafe_agg',       false, $q$SELECT count(*), sum(metric) FROM @T WHERE label ILIKE 'Café%'$q$),
	('ilike_cafe_topn',      true,  $q$SELECT id FROM @T WHERE label ILIKE 'Café%' ORDER BY id LIMIT 20$q$),
	('ilike_uber_agg',       false, $q$SELECT count(*), sum(metric) FROM @T WHERE label ILIKE '%über%'$q$),
	('ilike_uber_topn',      true,  $q$SELECT id FROM @T WHERE label ILIKE '%über%' ORDER BY id LIMIT 20$q$),
	('not_ilike_uber_agg',   false, $q$SELECT count(*), sum(metric) FROM @T WHERE label NOT ILIKE '%über%'$q$),
	('not_ilike_uber_topn',  true,  $q$SELECT id FROM @T WHERE label NOT ILIKE '%über%' ORDER BY id LIMIT 20$q$),
	('ilike_alpha1_agg',     false, $q$SELECT count(*), sum(metric) FROM @T WHERE label ILIKE '%ALPHA_1%'$q$),
	('ilike_alpha1_topn',    true,  $q$SELECT id FROM @T WHERE label ILIKE '%ALPHA_1%' ORDER BY id LIMIT 20$q$),
	('ilike_complex_agg',    false, $q$SELECT count(*), sum(metric) FROM @T WHERE label ILIKE '%a_b%c%'$q$),
	('ilike_complex_topn',   true,  $q$SELECT id FROM @T WHERE label ILIKE '%a_b%c%' ORDER BY id LIMIT 20$q$),

	-- (b) Vectorized vexpr POSIX regex (~, ~*, !~, !~*) in Aggregate and Top-N + NULL pattern 3VL
	('regex_cs_utf8_agg',    false, $q$SELECT count(*), sum(metric) FROM @T WHERE label ~ '^Café_item_[0-9]+$'$q$),
	('regex_cs_utf8_topn',   true,  $q$SELECT id FROM @T WHERE label ~ '^Café_item_[0-9]+$' ORDER BY id LIMIT 20$q$),
	('regex_ci_utf8_agg',    false, $q$SELECT count(*), sum(metric) FROM @T WHERE label ~* 'über|alpha_1'$q$),
	('regex_ci_utf8_topn',   true,  $q$SELECT id FROM @T WHERE label ~* 'über|alpha_1' ORDER BY id LIMIT 20$q$),
	('regex_ncs_topn',       true,  $q$SELECT id FROM @T WHERE label !~ '^Row_' ORDER BY id LIMIT 20$q$),
	('regex_nci_agg',        false, $q$SELECT count(*), sum(metric) FROM @T WHERE label !~* 'row_|café'$q$),
	('regex_nci_topn',       true,  $q$SELECT id FROM @T WHERE label !~* 'row_|café' ORDER BY id LIMIT 20$q$),
	-- A literal NULL pattern folds to a one-time filter before pushdown.
	('ilike_null_pat_agg',   false, $q$SELECT count(*) FROM @T WHERE label ILIKE NULL::text$q$),
	('regex_null_pat_agg',   false, $q$SELECT count(*) FROM @T WHERE label ~ NULL::text$q$),
	('regex_nci_null_pat',   false, $q$SELECT count(*) FROM @T WHERE label !~* NULL::text$q$);

SELECT
	s.store,
	c.n,
	c.tag,
	r.same,
	r.pushed,
	r.no_filter
FROM (VALUES ('sift_col', 'facts'), ('sift_table', 'facts_tbl')) s(store, tbl)
CROSS JOIN olap_cases c
CROSS JOIN LATERAL olap_check(replace(c.tmpl, '@T', s.tbl), c.want_topn) r
ORDER BY s.store, c.n;

-- Invalid regex error parity on both sift_col and sift_table (enable_agg = on vs off)
CREATE FUNCTION regex_err_parity(tbl text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	e_on text := 'ok';
	e_off text := 'ok';
BEGIN
	SET LOCAL sift.enable_agg = on;
	BEGIN
		EXECUTE format('SELECT count(*) FROM %I WHERE label ~ ''[unclosed''', tbl);
	EXCEPTION WHEN invalid_regular_expression THEN
		e_on := SQLSTATE;
	END;
	SET LOCAL sift.enable_agg = off;
	BEGIN
		EXECUTE format('SELECT count(*) FROM %I WHERE label ~ ''[unclosed''', tbl);
	EXCEPTION WHEN invalid_regular_expression THEN
		e_off := SQLSTATE;
	END;
	RETURN e_on = '2201B' AND e_on = e_off;
END $$;

SELECT s.store, regex_err_parity(s.tbl) AS invalid_regex_parity
FROM (VALUES ('sift_col', 'facts'), ('sift_table', 'facts_tbl')) s(store, tbl)
ORDER BY s.store;

-- Parallel Gather execution of IN (6000 ints), UTF-8 ILIKE, and UTF-8 regex (~*) on both sift_col and sift_table
CREATE TEMP TABLE olap_par_cases (n serial, tag text, tmpl text);
INSERT INTO olap_par_cases (tag, tmpl) VALUES
	('par_in_6000_agg', format('SELECT count(*), sum(metric) FROM @T WHERE entity_id = ANY (%L::int[])', :'arr6000')),
	('par_ilike_uber',  $q$SELECT count(*), sum(metric) FROM @T WHERE label ILIKE '%über%'$q$),
	('par_regex_ci',    $q$SELECT count(*), sum(metric) FROM @T WHERE label ~* 'über|alpha_1'$q$);

SELECT
	s.store,
	c.n,
	c.tag,
	r.gather_ok,
	r.pushed,
	r.no_filter,
	r.diff = 0 AS except_all_clean
FROM (VALUES ('sift_col', 'facts'), ('sift_table', 'facts_tbl')) s(store, tbl)
CROSS JOIN olap_par_cases c
CROSS JOIN LATERAL olap_par_check(replace(c.tmpl, '@T', s.tbl)) r
ORDER BY s.store, c.n;

DROP TABLE olap_par_cases, olap_cases, facts, facts_tbl;

-- ============================================================================
-- Part (c): Messy mixed-type JSONB in only 2 of 13 granules without blocking
-- clean-granule pruning on either metrics.score or metrics.tier.
-- ============================================================================
CREATE TABLE json_facts (
	id int NOT NULL,
	note text NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- 13 granules of 8,192 rows = 106,496 rows:
--   granules 0..9 and 12: clean float8 score in [g*1000, g*1000+500] and clean text tier 't00'..'t12'
--   granules 10..11 ONLY: mixed-type score ("bad", [1,2], true) and non-object 42
INSERT INTO json_facts
SELECT
	i,
	'n_' || ((i * 7919) % 50000),
	CASE
		WHEN ((i - 1) / 8192) IN (10, 11) AND i % 11 = 0 THEN jsonb_build_object('score', 'bad', 'tier', 't' || lpad(((i - 1) / 8192)::text, 2, '0'))
		WHEN ((i - 1) / 8192) IN (10, 11) AND i % 11 = 1 THEN jsonb_build_object('score', '[1,2]'::jsonb, 'tier', 't' || lpad(((i - 1) / 8192)::text, 2, '0'))
		WHEN ((i - 1) / 8192) IN (10, 11) AND i % 11 = 2 THEN jsonb_build_object('score', true, 'tier', 't' || lpad(((i - 1) / 8192)::text, 2, '0'))
		WHEN ((i - 1) / 8192) IN (10, 11) AND i % 11 = 3 THEN '42'::jsonb
		ELSE jsonb_build_object('score', (((i - 1) / 8192) * 1000.0) + ((i * 7919) % 500) + ((i % 7) * 0.125), 'tier', 't' || lpad(((i - 1) / 8192)::text, 2, '0'))
	END
-- 13 granules x 8192 rows required to test clean vs dirty per-granule JSONB pruning
FROM generate_series(1, 106496) i;

CREATE INDEX json_facts_col ON json_facts USING sift_col (id, note, metrics)
	WITH (paths = 'metrics.score float8, metrics.tier text');
VACUUM (FREEZE, ANALYZE) json_facts;

CREATE TABLE json_facts_tbl (
	id int NOT NULL,
	note text NOT NULL,
	metrics jsonb NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('json_facts_tbl', 'metrics', 'metrics.score float8, metrics.tier text');
INSERT INTO json_facts_tbl SELECT * FROM json_facts;
VACUUM (FREEZE, ANALYZE) json_facts_tbl;

CREATE TEMP TABLE json_cases (n serial, tag text, want_topn bool, want_prune bool, tmpl text);
INSERT INTO json_cases (tag, want_topn, want_prune, tmpl) VALUES
	('score_gt_agg',
		false, false, $q$SELECT count(*), sum((metrics->>'score')::float8) FROM @T WHERE jsonb_typeof(metrics->'score') = 'number' AND (metrics->>'score')::float8 > 11500$q$),
	('score_gt_topn',
		true,  false, $q$SELECT id FROM @T WHERE jsonb_typeof(metrics->'score') = 'number' AND (metrics->>'score')::float8 > 11500 ORDER BY id LIMIT 20$q$),
	('tier_eq_agg',
		false, true, $q$SELECT count(*), sum(id) FROM @T WHERE metrics->>'tier' = 't03'$q$),
	('tier_eq_topn',
		true,  NULL, $q$SELECT id FROM @T WHERE metrics->>'tier' = 't03' ORDER BY id LIMIT 20$q$);

SELECT
	s.store,
	c.n,
	c.tag,
	r.same,
	r.pushed,
	r.no_filter,
	coalesce((r.pruned > 0) = c.want_prune, true) AS granules_pruned_ok
FROM (VALUES ('sift_col', 'json_facts'), ('sift_table', 'json_facts_tbl')) s(store, tbl)
CROSS JOIN json_cases c
CROSS JOIN LATERAL olap_check(replace(c.tmpl, '@T', s.tbl), c.want_topn) r
ORDER BY s.store, c.n;

-- The text comparison can prune in parallel on mixed-type JSONB. The potentially raising float cast runs as a row filter.
CREATE TEMP TABLE json_par_cases (n serial, tag text, want_prune bool, tmpl text);
INSERT INTO json_par_cases (tag, want_prune, tmpl) VALUES
	('par_score_gt_agg', false, $q$SELECT count(*), sum((metrics->>'score')::float8) FROM @T WHERE jsonb_typeof(metrics->'score') = 'number' AND (metrics->>'score')::float8 > 11500$q$),
	('par_tier_eq_agg',  true,  $q$SELECT count(*), sum(id) FROM @T WHERE metrics->>'tier' = 't03'$q$);

SELECT
	s.store,
	c.n,
	c.tag,
	r.gather_ok,
	r.pushed,
	r.no_filter,
	(r.pruned > 0) = c.want_prune AS granules_pruned_ok,
	r.diff = 0 AS except_all_clean
FROM (VALUES ('sift_col', 'json_facts'), ('sift_table', 'json_facts_tbl')) s(store, tbl)
CROSS JOIN json_par_cases c
CROSS JOIN LATERAL olap_par_check(replace(c.tmpl, '@T', s.tbl)) r
ORDER BY s.store, c.n;

DROP TABLE json_par_cases, json_cases, json_facts, json_facts_tbl;
DROP FUNCTION regex_err_parity(text), olap_check(text, bool), olap_par_check(text);
