-- Format 2.5 SEC_DYN_JSONB on sift_col (RELKIND_INDEX):
-- 1. Builds zones-only SEC_DYN_JSONB for map-shredded JSONB columns (`doc.*`) on sift_col.
-- 2. Prunes granules via zone/bloom skip on `(doc ->> 'dyn_k')::int` equality/range,
--    absent keys (complete-key part), and `doc ->> 'dyn_s' = 'const'` string equality.
-- 3. Respects col_delta patches on the JSONB column without falsely pruning patched granules,
--    while continuing to prune granules patched only on unrelated columns.
-- 4. Maintains backward compatibility with Format 2.0 sift_col parts lacking SEC_DYN_JSONB.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
\set VERBOSITY terse
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION check_col_dyn(label text, q text, max_scanned int, min_zone_pruned int, min_skip_pruned int)
RETURNS TABLE(case_name text, uses_sift bool, scanned_ok bool, zone_ok bool, skip_ok bool, diff_rows bigint)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	n_scanned bigint;
	n_zone bigint;
	n_skip bigint;
BEGIN
	case_name := label;
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT
		bool_or(COALESCE(n->>'Custom Plan Provider', '') ~ '^Sift '),
		COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Scanned')::bigint, (n->'Granules'->>'Scanned')::bigint, 0)), 0),
		COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Pruned By Zone Map')::bigint, (n->'Granules'->>'Pruned By Zone Map')::bigint, 0)), 0),
		COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Pruned By Skip Index')::bigint, (n->'Granules'->>'Pruned By Skip Index')::bigint, 0)), 0)
	INTO uses_sift, n_scanned, n_zone, n_skip
	FROM nodes;

	scanned_ok := (max_scanned < 0) OR (n_scanned <= max_scanned);
	zone_ok := n_zone >= min_zone_pruned;
	skip_ok := n_skip >= min_skip_pruned;

	EXECUTE 'CREATE TEMP TABLE _cd_on AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _cd_off AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	SELECT count(*) INTO diff_rows FROM (
		(SELECT * FROM _cd_on EXCEPT ALL SELECT * FROM _cd_off)
		UNION ALL
		(SELECT * FROM _cd_off EXCEPT ALL SELECT * FROM _cd_on)
	) d;
	DROP TABLE _cd_on, _cd_off;
	RETURN NEXT;
END $$;

-- 1. Integer map (`doc.* int4` via auto paths) with 16 granules of 256 rows
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE f25_dyn_int (
	id int NOT NULL,
	val double precision NOT NULL,
	doc jsonb NOT NULL
);

INSERT INTO f25_dyn_int
SELECT
	g,
	(g % 100)::float8,
	CASE
		WHEN g <= 20 THEN jsonb_build_object('dyn_k', 99999)
		ELSE jsonb_build_object('k_' || (g % 80), g % 50)
	END
FROM generate_series(1, 4096) g;

CREATE INDEX f25_dyn_int_idx ON f25_dyn_int USING sift_col (id, val, doc)
WITH (key_order = 'id');
VACUUM ANALYZE f25_dyn_int;
RESET sift.test_limits;

SELECT count(*) >= 1 AS has_parts,
       bool_and((fmt21_flags & 2) = 2) AS all_parts_have_dyn_jsonb
FROM sift._test_f2_part_versions('f25_dyn_int_idx');

SELECT count(*) AS check_errors FROM sift.check('f25_dyn_int_idx', true);

SELECT * FROM check_col_dyn(
	'int_map_eq',
	$q$SELECT count(*) AS n, round(avg(val)::numeric, 6) AS avg_v FROM f25_dyn_int WHERE (doc ->> 'dyn_k')::int = 99999$q$,
	1, 14, 0
);
SELECT * FROM check_col_dyn(
	'int_map_range',
	$q$SELECT count(*) AS n FROM f25_dyn_int WHERE (doc ->> 'dyn_k')::int >= 99999$q$,
	1, 14, 0
);
SELECT * FROM check_col_dyn(
	'int_map_absent_key',
	$q$SELECT count(*) AS n FROM f25_dyn_int WHERE (doc ->> 'no_such_key')::int = 1$q$,
	0, 15, 0
);

-- 2. col_delta safety: patching doc in a pruned granule prevents false pruning;
--    patching an unrelated column (val) keeps pruning active.
UPDATE f25_dyn_int SET doc = jsonb_build_object('dyn_k', 99999) WHERE id = 3000;
UPDATE f25_dyn_int SET val = 777.0 WHERE id = 2000;

SELECT * FROM check_col_dyn(
	'int_map_after_col_delta',
	$q$SELECT count(*) AS n, round(avg(val)::numeric, 6) AS avg_v FROM f25_dyn_int WHERE (doc ->> 'dyn_k')::int = 99999$q$,
	2, 13, 0
);

-- 3. Text map (`doc.* text`) with string equality bloom skip pruning
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE f25_dyn_txt (
	id int NOT NULL,
	doc jsonb NOT NULL
);

INSERT INTO f25_dyn_txt
SELECT
	g,
	CASE
		WHEN g <= 10 THEN jsonb_build_object('dyn_s', 'needle')
		ELSE jsonb_build_object('dyn_s', 'hay_' || (g % 32))
	END
FROM generate_series(1, 4096) g;

CREATE INDEX f25_dyn_txt_idx ON f25_dyn_txt USING sift_col (id, doc)
WITH (key_order = 'id', paths = 'doc.* text');
VACUUM ANALYZE f25_dyn_txt;
RESET sift.test_limits;

SELECT * FROM check_col_dyn(
	'txt_map_bloom_eq',
	$q$SELECT count(*) AS n FROM f25_dyn_txt WHERE doc ->> 'dyn_s' = 'needle'$q$,
	1, 0, 14
);
SELECT count(*) AS txt_check_errors FROM sift.check('f25_dyn_txt_idx', true);

-- 4. Backward compatibility: Format 2.0 sift_col index without SEC_DYN_JSONB
SET sift.format_version = '2.0';
SET sift.test_limits = 'f2_granule_rows=256';
CREATE TABLE f25_dyn_compat20 (
	id int NOT NULL,
	val double precision NOT NULL,
	doc jsonb NOT NULL
);

INSERT INTO f25_dyn_compat20
SELECT
	g,
	(g % 100)::float8,
	CASE
		WHEN g <= 20 THEN jsonb_build_object('dyn_k', 99999)
		ELSE jsonb_build_object('k_' || (g % 80), g % 50)
	END
FROM generate_series(1, 2048) g;

CREATE INDEX f25_dyn_compat20_idx ON f25_dyn_compat20 USING sift_col (id, val, doc)
WITH (key_order = 'id');
VACUUM ANALYZE f25_dyn_compat20;
RESET sift.test_limits;
RESET sift.format_version;

SELECT count(*) >= 1 AS compat20_parts,
       bool_and(fmt21_flags = 0) AS compat20_no_dyn_jsonb
FROM sift._test_f2_part_versions('f25_dyn_compat20_idx');

SELECT * FROM check_col_dyn(
	'compat20_int_map_eq',
	$q$SELECT count(*) AS n, round(avg(val)::numeric, 6) AS avg_v FROM f25_dyn_compat20 WHERE (doc ->> 'dyn_k')::int = 99999$q$,
	-1, 0, 0
);
SELECT count(*) AS compat20_check_errors FROM sift.check('f25_dyn_compat20_idx', true);

DROP TABLE f25_dyn_int, f25_dyn_txt, f25_dyn_compat20;
DROP FUNCTION check_col_dyn(text, text, int, int, int);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
