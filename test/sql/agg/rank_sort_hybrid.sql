-- Target regression test for Sift Sort hybrid acceleration:
-- RK_DIRECT scalar keys, 128-bit LSD radix sort, per-key RK_RANKED -> RK_RAW demotion,
-- Phase 2 tie-group tail sort, <1024-row native sort, BumpContext, and EXPLAIN stats.
SET client_min_messages = warning;

BEGIN;

CREATE TEMP TABLE facts_a (
	id      int4 NOT NULL,
	item_id int4,
	dt      date NOT NULL,
	d1      text,
	d2      text,
	d3      text,
	meta    jsonb,
	val     numeric(10, 2)
);
CREATE TEMP TABLE facts_b (LIKE facts_a INCLUDING ALL);

-- 12,000 rows per arm = 24,000 rows (> RANK_SAMPLE=4096); d1/d2/d3 have 11*13*7=1001 combinations
INSERT INTO facts_a (id, item_id, dt, d1, d2, d3, meta, val)
SELECT
	g,
	CASE WHEN g % 97 = 0 THEN NULL ELSE g END,
	DATE '2025-01-01' + (g % 90),
	'grp_' || lpad((g % 11)::text, 2, '0'),
	'dim_' || lpad((g % 13)::text, 2, '0'),
	'sub_' || lpad((g % 7)::text, 2, '0'),
	jsonb_build_object(
		'bucket', (g % 6),
		'tag',    't' || (g % 7),
		'ver',    CASE WHEN g % 2 = 0 THEN 1.0 ELSE 1.00 END,
		'flags',  jsonb_build_array(g % 3, (g % 5) = 0)
	),
	(g % 100)::numeric / 10.0
FROM generate_series(1, 12000) AS g;

INSERT INTO facts_b (id, item_id, dt, d1, d2, d3, meta, val)
SELECT
	g + 12000,
	CASE WHEN g % 101 = 0 THEN NULL ELSE (g + 6000) END,
	DATE '2025-01-01' + (g % 90),
	'grp_' || lpad((g % 11)::text, 2, '0'),
	'dim_' || lpad((g % 13)::text, 2, '0'),
	'sub_' || lpad((g % 7)::text, 2, '0'),
	jsonb_build_object(
		'bucket', (g % 6),
		'tag',    't' || (g % 7),
		'ver',    1.0,
		'flags',  jsonb_build_array(g % 3, (g % 5) = 0)
	),
	(g % 100)::numeric / 10.0
FROM generate_series(1, 12000) AS g;

CREATE INDEX facts_a_col_idx ON facts_a USING sift_col (id, item_id, dt, d1, d2, d3, meta, val)
	WITH (paths = 'meta.bucket int4, meta.tag text');
CREATE INDEX facts_b_col_idx ON facts_b USING sift_col (id, item_id, dt, d1, d2, d3, meta, val)
	WITH (paths = 'meta.bucket int4, meta.tag text');
ANALYZE facts_a, facts_b;

SET LOCAL work_mem = '64MB';
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL enable_seqscan = off;

DO $$
DECLARE
	q_shape_a text := $q$
		SELECT d1, d2, d3, meta,
			   COUNT(DISTINCT item_id) AS n_items,
			   round(SUM(val), 4) AS sum_val
		FROM (
			SELECT d1, d2, d3,
				   jsonb_build_object('bucket', b, 'tag', t, 'ver', CASE WHEN c % 2 = 0 THEN 1.0 ELSE 1.00 END) AS meta,
				   item_id, val
			FROM (
				SELECT d1, d2, d3, (meta->>'bucket')::int AS b, meta->>'tag' AS t, item_id, count(*) AS c, sum(val) AS val
				FROM facts_a
				GROUP BY d1, d2, d3, (meta->>'bucket')::int, meta->>'tag', item_id
			) s1
			UNION ALL
			SELECT d1, d2, d3,
				   jsonb_build_object('bucket', b, 'tag', t, 'ver', 1.0) AS meta,
				   item_id, val
			FROM (
				SELECT d1, d2, d3, (meta->>'bucket')::int AS b, meta->>'tag' AS t, item_id, count(*) AS c, sum(val) AS val
				FROM facts_b
				GROUP BY d1, d2, d3, (meta->>'bucket')::int, meta->>'tag', item_id
			) s2
		) u
		GROUP BY d1, d2, d3, meta
		ORDER BY n_items DESC, d1 NULLS FIRST, d2 DESC NULLS LAST, d3, meta
	$q$;
	q_shape_b text := $q$
		SELECT dt, meta, d1, d2, d3,
			   ROW_NUMBER() OVER (PARTITION BY dt, meta ORDER BY d1, d2, d3 DESC) AS rn
		FROM (
			SELECT dt, jsonb_set(meta, '{seq}', to_jsonb(id)) AS meta, d1, d2, d3
			FROM facts_a
			WHERE dt >= DATE '2025-01-01'
			UNION ALL
			SELECT dt, jsonb_set(meta, '{seq}', to_jsonb(id)) AS meta, d1, d2, d3
			FROM facts_b
			WHERE dt >= DATE '2025-01-01'
		) u
		WHERE EXISTS (SELECT 1 FROM (SELECT d1, count(*) FROM facts_a GROUP BY d1) s)
		ORDER BY dt, d1, d2, d3 DESC, meta
	$q$;
	plan_txt  text;
	h_on      text;
	h_off     text;
BEGIN
	-- 1) Shape A: (text, text, text, jsonb, int4) + <1024-row outer Sift Sort
	SET LOCAL sift.enable_agg = on;
	plan_txt := '';
	FOR h_on IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q_shape_a LOOP
		plan_txt := plan_txt || h_on || E'\n';
	END LOOP;

	IF plan_txt NOT LIKE '%Custom Scan (Sift Sort)%' THEN
		RAISE EXCEPTION 'Shape A did not use Custom Scan (Sift Sort):%', E'\n' || plan_txt;
	END IF;
	IF plan_txt LIKE '%Sort Fallback: distinct values%' THEN
		RAISE EXCEPTION 'Shape A fell back on distinct values:%', E'\n' || plan_txt;
	END IF;
	IF plan_txt LIKE '%Sort Fallback: rows%' THEN
		RAISE EXCEPTION 'Shape A outer sort fell back on rows:%', E'\n' || plan_txt;
	END IF;
	IF plan_txt NOT LIKE '%Sort Method: Value ranks%' THEN
		RAISE EXCEPTION 'Shape A did not run native Value ranks sort:%', E'\n' || plan_txt;
	END IF;

	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_shape_a || ') r' INTO h_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_shape_a || ') r' INTO h_off;
	IF h_on IS DISTINCT FROM h_off THEN
		RAISE EXCEPTION 'Shape A output mismatch: sift=% pg=%', h_on, h_off;
	END IF;

	-- 2) Shape B: (date, jsonb[high-card], text, text, text DESC)
	SET LOCAL sift.enable_agg = on;
	plan_txt := '';
	FOR h_on IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q_shape_b LOOP
		plan_txt := plan_txt || h_on || E'\n';
	END LOOP;
	IF plan_txt NOT LIKE '%Custom Scan (Sift Sort)%' THEN
		RAISE EXCEPTION 'Shape B did not use Custom Scan (Sift Sort):%', E'\n' || plan_txt;
	END IF;
	IF plan_txt LIKE '%Sort Fallback: distinct values%' THEN
		RAISE EXCEPTION 'Shape B fell back on distinct values:%', E'\n' || plan_txt;
	END IF;
	IF plan_txt NOT LIKE '%Sort Method: Value ranks (prefix)%' THEN
		RAISE EXCEPTION 'Shape B did not run hybrid Value ranks (prefix) sort:%', E'\n' || plan_txt;
	END IF;

	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_shape_b || ') r' INTO h_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_shape_b || ') r' INTO h_off;
	IF h_on IS DISTINCT FROM h_off THEN
		RAISE EXCEPTION 'Shape B output mismatch: sift=% pg=%', h_on, h_off;
	END IF;

	-- 3) Edge cases: INT32/INT64/OID bounds, NULLs, DESC, NULLS FIRST/LAST, jsonb 1.0 == 1.00, >128-bit prefix + tail sort
	CREATE TEMP TABLE edge_items ON COMMIT DROP AS
	SELECT
		g,
		CASE g % 6
			WHEN 0 THEN NULL
			WHEN 1 THEN -2147483648
			WHEN 2 THEN -1
			WHEN 3 THEN 0
			WHEN 4 THEN 1
			ELSE 2147483647
		END AS k_i32,
		CASE g % 6
			WHEN 0 THEN NULL::int8
			WHEN 1 THEN '-9223372036854775808'::int8
			WHEN 2 THEN -1::int8
			WHEN 3 THEN 0::int8
			WHEN 4 THEN 1::int8
			ELSE '9223372036854775807'::int8
		END AS k_i64,
		CASE g % 5
			WHEN 0 THEN NULL::oid
			WHEN 1 THEN 0::oid
			WHEN 2 THEN 1::oid
			WHEN 3 THEN 65536::oid
			ELSE 4294967295::oid
		END AS k_oid,
		CASE WHEN g % 11 = 0 THEN NULL ELSE 'c' || (g % 5) END AS k_txt,
		CASE WHEN g % 13 = 0 THEN NULL
			 ELSE jsonb_build_object('n', CASE WHEN g % 2 = 0 THEN 1.0 ELSE 1.00 END, 'k', g % 4)
		END AS k_jb,
		CASE WHEN g % 17 = 0 THEN NULL ELSE 'hi_' || g END AS k_hi
	FROM generate_series(1, 3000) AS g;
	CREATE INDEX edge_items_col_idx ON edge_items USING sift_col (g, k_i32, k_i64, k_oid, k_txt, k_jb, k_hi);
	ANALYZE edge_items;

	-- 3a) INT32/INT64/OID extremes + jsonb 1.0==1.00
	SET LOCAL sift.enable_agg = on;
	SELECT md5(string_agg(r::text, E'\n')) INTO h_on
	FROM (
		SELECT k_txt, k_jb, k_i32, k_i64, k_oid, COUNT(DISTINCT g) AS c
		FROM (SELECT g, k_i32, k_i64, k_oid, k_txt, k_jb FROM edge_items UNION ALL SELECT g, k_i32, k_i64, k_oid, k_txt, k_jb FROM edge_items) u
		WHERE EXISTS (SELECT 1 FROM (SELECT k_i32, count(*) FROM edge_items GROUP BY k_i32) s)
		GROUP BY k_txt, k_jb, k_i32, k_i64, k_oid
		ORDER BY k_txt DESC NULLS LAST, k_jb ASC NULLS FIRST, k_i32 DESC NULLS FIRST, k_i64 ASC NULLS LAST, k_oid DESC NULLS LAST
	) r;

	SET LOCAL sift.enable_agg = off;
	SELECT md5(string_agg(r::text, E'\n')) INTO h_off
	FROM (
		SELECT k_txt, k_jb, k_i32, k_i64, k_oid, COUNT(DISTINCT g) AS c
		FROM (SELECT g, k_i32, k_i64, k_oid, k_txt, k_jb FROM edge_items UNION ALL SELECT g, k_i32, k_i64, k_oid, k_txt, k_jb FROM edge_items) u
		WHERE EXISTS (SELECT 1 FROM (SELECT k_i32, count(*) FROM edge_items GROUP BY k_i32) s)
		GROUP BY k_txt, k_jb, k_i32, k_i64, k_oid
		ORDER BY k_txt DESC NULLS LAST, k_jb ASC NULLS FIRST, k_i32 DESC NULLS FIRST, k_i64 ASC NULLS LAST, k_oid DESC NULLS LAST
	) r;
	IF h_on IS DISTINCT FROM h_off THEN
		RAISE EXCEPTION 'Edge-case output mismatch: sift=% pg=%', h_on, h_off;
	END IF;

	-- 3b) >128-bit prefix (three 65-bit int64+null columns) + demoted RK_RAW tail + trailing RK_RANKED
	SET LOCAL sift.enable_agg = on;
	plan_txt := '';
	FOR h_on IN EXPLAIN (ANALYZE, COSTS OFF)
		SELECT k_i64, k_i32, k_hi, k_txt, COUNT(DISTINCT g) AS c
		FROM (SELECT g, k_i64, k_i32, k_hi, k_txt FROM edge_items UNION ALL SELECT g, k_i64, k_i32, k_hi, k_txt FROM edge_items) u
		WHERE EXISTS (SELECT 1 FROM (SELECT k_i32, count(*) FROM edge_items GROUP BY k_i32) s)
		GROUP BY k_i64, k_i32, k_hi, k_txt
		ORDER BY k_i64, (CASE WHEN k_i64 = '-9223372036854775808'::int8 THEN 0::int8 ELSE -k_i64 END) NULLS FIRST, k_i64 DESC NULLS LAST, k_hi, k_txt DESC
	LOOP
		plan_txt := plan_txt || h_on || E'\n';
	END LOOP;
	IF plan_txt NOT LIKE '%Sort Method: Value ranks (prefix)%' THEN
		RAISE EXCEPTION 'Hybrid prefix+tail sort did not report Value ranks (prefix):%', E'\n' || plan_txt;
	END IF;

	SET LOCAL sift.enable_agg = on;
	SELECT md5(string_agg(r::text, E'\n')) INTO h_on
	FROM (
		SELECT k_i64, k_i32, k_hi, k_txt, COUNT(DISTINCT g) AS c
		FROM (SELECT g, k_i64, k_i32, k_hi, k_txt FROM edge_items UNION ALL SELECT g, k_i64, k_i32, k_hi, k_txt FROM edge_items) u
		WHERE EXISTS (SELECT 1 FROM (SELECT k_i32, count(*) FROM edge_items GROUP BY k_i32) s)
		GROUP BY k_i64, k_i32, k_hi, k_txt
		ORDER BY k_i64, (CASE WHEN k_i64 = '-9223372036854775808'::int8 THEN 0::int8 ELSE -k_i64 END) NULLS FIRST, k_i64 DESC NULLS LAST, k_hi, k_txt DESC
	) r;
	SET LOCAL sift.enable_agg = off;
	SELECT md5(string_agg(r::text, E'\n')) INTO h_off
	FROM (
		SELECT k_i64, k_i32, k_hi, k_txt, COUNT(DISTINCT g) AS c
		FROM (SELECT g, k_i64, k_i32, k_hi, k_txt FROM edge_items UNION ALL SELECT g, k_i64, k_i32, k_hi, k_txt FROM edge_items) u
		WHERE EXISTS (SELECT 1 FROM (SELECT k_i32, count(*) FROM edge_items GROUP BY k_i32) s)
		GROUP BY k_i64, k_i32, k_hi, k_txt
		ORDER BY k_i64, (CASE WHEN k_i64 = '-9223372036854775808'::int8 THEN 0::int8 ELSE -k_i64 END) NULLS FIRST, k_i64 DESC NULLS LAST, k_hi, k_txt DESC
	) r;
	IF h_on IS DISTINCT FROM h_off THEN
		RAISE EXCEPTION 'Hybrid >128-bit prefix+tail mismatch: sift=% pg=%', h_on, h_off;
	END IF;

	-- 4) Fallback EXPLAIN stats on tight work_mem + parity
	SET LOCAL work_mem = '64kB';
	SET LOCAL sift.enable_agg = on;
	plan_txt := '';
	FOR h_on IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q_shape_a LOOP
		plan_txt := plan_txt || h_on || E'\n';
	END LOOP;
	IF plan_txt NOT LIKE '%Sort Method: PostgreSQL sort%' OR
	   plan_txt NOT LIKE '%Sort Fallback: memory%' OR
	   plan_txt NOT LIKE '%Sort Algorithm:%' OR
	   plan_txt NOT LIKE '%Sort Space Type:%' OR
	   plan_txt NOT LIKE '%Sort Space Used:%' THEN
		RAISE EXCEPTION 'Tight work_mem fallback did not report tuplesort stats:%', E'\n' || plan_txt;
	END IF;

	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_shape_a || ') r' INTO h_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_shape_a || ') r' INTO h_off;
	IF h_on IS DISTINCT FROM h_off THEN
		RAISE EXCEPTION 'Tight work_mem spill output mismatch: sift=% pg=%', h_on, h_off;
	END IF;
END $$;

-- 5) <1024-row (0, 1, 420 rows) inputs through Sift Sort (forced generic plan so planner picks Sift Sort; NO Sort Fallback: rows)
SET LOCAL sift.enable_agg = on;
SET LOCAL work_mem = '64MB';
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_indexscan = off;
SET LOCAL plan_cache_mode = force_generic_plan;
PREPARE p_empty_one (int) AS
	SELECT dt, d1, d2, COUNT(*) AS n_items
	FROM facts_a
	WHERE id <= $1
	GROUP BY dt, d1, d2
	ORDER BY n_items, dt, d1, d2 DESC;

SELECT count(*) AS zero_rows FROM (SELECT dt, d1, d2, COUNT(*) FROM facts_a WHERE id <= 0 GROUP BY 1, 2, 3 ORDER BY 4, 1, 2, 3 DESC) z;
EXECUTE p_empty_one(0);
EXECUTE p_empty_one(1);
DO $$
DECLARE
	l        text;
	plan_txt text;
	n        int;
BEGIN
	FOREACH n IN ARRAY ARRAY[0, 1, 420] LOOP
		plan_txt := '';
		FOR l IN EXECUTE format('EXPLAIN (ANALYZE, COSTS OFF) EXECUTE p_empty_one(%s)', n) LOOP
			plan_txt := plan_txt || l || E'\n';
		END LOOP;
		IF plan_txt NOT LIKE '%Custom Scan (Sift Sort)%' THEN
			RAISE EXCEPTION 'p_empty_one(%) did not use Custom Scan (Sift Sort):%', n, E'\n' || plan_txt;
		END IF;
		IF plan_txt LIKE '%Sort Fallback: rows%' THEN
			RAISE EXCEPTION 'p_empty_one(%) fell back on rows:%', n, E'\n' || plan_txt;
		END IF;
		IF plan_txt NOT LIKE '%Sort Method: Value ranks%' THEN
			RAISE EXCEPTION 'p_empty_one(%) did not run native Value ranks:%', n, E'\n' || plan_txt;
		END IF;
	END LOOP;
END $$;
DEALLOCATE p_empty_one;
RESET plan_cache_mode;

-- 6) Rescan + mark/restore with dynamic demotion (k_hi demoted on pass 1, re-initialized on pass 2)
SET LOCAL enable_material = off;
SET LOCAL enable_memoize = off;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_mergejoin = off;
SELECT g, (
	SELECT count(*) || ':' || md5(string_agg(s.d1 || ':' || s.d2 || ':' || s.c, ','))
	FROM (
		SELECT d1, d2, COUNT(DISTINCT item_id) AS c
		FROM facts_a
		WHERE id > g * 1000
		GROUP BY d1, d2
		ORDER BY d1, d2, c
	) s
) AS rescan_sig
FROM generate_series(1, 2) g
ORDER BY g;

-- 6b) Merge join (mark/restore) + rescan on hybrid RK_DIRECT + RK_RAW + RK_RANKED sort
SET LOCAL enable_nestloop = off;
SET LOCAL enable_mergejoin = on;
DO $$
DECLARE
	h_on  text;
	h_off text;
	q_mj  text := $q$
		SELECT g, (
			SELECT count(*) || ':' || md5(string_agg(x.k || ':' || y.n, ','))
			FROM (
				SELECT d1, d2, (meta->>'bucket')::int AS b, d1 || '_' || id AS k, count(*) AS n
				FROM facts_a
				WHERE EXISTS (SELECT 1 FROM (SELECT d1, count(*) FROM facts_a GROUP BY d1) s)
				GROUP BY d1, d2, (meta->>'bucket')::int, id
				ORDER BY d1, k, d2
			) x
			JOIN (
				SELECT d1, d2, (meta->>'bucket')::int AS b, d1 || '_' || (id - g * 100) AS k, count(*) AS n
				FROM facts_b
				WHERE id > 12000 + g * 100
				GROUP BY d1, d2, (meta->>'bucket')::int, id
				ORDER BY d1, k, d2
			) y ON x.d1 = y.d1 AND x.k = y.k
		) AS sig
		FROM generate_series(1, 2) g
		ORDER BY g
	$q$;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_mj || ') r' INTO h_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_mj || ') r' INTO h_off;
	IF h_on IS DISTINCT FROM h_off THEN
		RAISE EXCEPTION 'Merge join mark/restore hybrid mismatch: sift=% pg=%', h_on, h_off;
	END IF;
END $$;

-- 7) Non-deterministic ICU collation in RK_RAW tail-sort position
CREATE COLLATION nd_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TEMP TABLE nd_tbl (id int4, k_grp int4, k_hi text COLLATE nd_ci, k_tail text) ON COMMIT DROP;
INSERT INTO nd_tbl
SELECT g, g % 10, (ARRAY['a', 'A', 'b', 'B', 'e', 'é'])[1 + (g % 6)] || '_' || g, 't_' || (g % 5)
FROM generate_series(1, 5000) g;
CREATE INDEX nd_tbl_idx ON nd_tbl USING sift_col (id, k_grp, k_hi, k_tail);
ANALYZE nd_tbl;

DO $$
DECLARE
	h_on  text;
	h_off text;
	q_nd  text := $q$
		SELECT k_grp, lower(k_hi) AS lo_hi, k_tail
		FROM (
			SELECT k_grp, k_hi, k_tail, COUNT(DISTINCT id) AS c
			FROM nd_tbl
			WHERE EXISTS (SELECT 1 FROM (SELECT k_grp, count(*) FROM nd_tbl GROUP BY k_grp) x)
			GROUP BY k_grp, k_hi, k_tail
			ORDER BY k_grp, k_hi, k_tail DESC
		) s
	$q$;
	plan_txt text := '';
	l        text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q_nd LOOP
		plan_txt := plan_txt || l || E'\n';
	END LOOP;
	IF plan_txt NOT LIKE '%Custom Scan (Sift Sort)%' THEN
		RAISE EXCEPTION 'Nondeterministic ICU query did not use Custom Scan (Sift Sort):%', E'\n' || plan_txt;
	END IF;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_nd || ') r' INTO h_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_nd || ') r' INTO h_off;
	IF h_on IS DISTINCT FROM h_off THEN
		RAISE EXCEPTION 'Nondeterministic ICU tail-sort mismatch: sift=% pg=%', h_on, h_off;
	END IF;
END $$;

-- 8) Wide EXTENDED and EXTERNAL varlena tie-group sort under tight work_mem (bounded detoast, exact PG parity)
CREATE TEMP TABLE wide_tie (id int4, k_grp int4, k_wide text) ON COMMIT DROP;
INSERT INTO wide_tie
SELECT g, g % 2,
       CASE WHEN g <= 4096 THEN lpad((g % 2500)::text, 5, '0')
            ELSE repeat('x', 16000) || lpad(((g * 17) % 12000)::text, 5, '0') END
FROM generate_series(1, 12000) g;
SET LOCAL maintenance_work_mem = '256MB';
CREATE INDEX wide_tie_idx ON wide_tie USING sift_col (id, k_grp, k_wide);
RESET maintenance_work_mem;
ANALYZE wide_tie;

CREATE TEMP TABLE wide_ext (id int4, k_grp int4, k_ext text) ON COMMIT DROP;
ALTER TABLE wide_ext ALTER COLUMN k_ext SET STORAGE EXTERNAL;
INSERT INTO wide_ext
SELECT g, g % 2,
       CASE WHEN g <= 4096 THEN lpad((g % 2500)::text, 5, '0')
            ELSE repeat(chr(65 + (g % 26)), 3000) || '_' || lpad(g::text, 5, '0') END
FROM generate_series(1, 5000) g;
CREATE INDEX wide_ext_idx ON wide_ext USING sift_col (id, k_grp, k_ext);
ANALYZE wide_ext;

DO $$
DECLARE
	h_on     text;
	h_off    text;
	plan_txt text;
	l        text;
	q_ext    text := $q$
		SELECT k_grp, md5(k_wide) AS w_md5
		FROM (
			SELECT k_grp, k_wide
			FROM wide_tie
			WHERE EXISTS (SELECT 1 FROM (SELECT k_grp, count(*) FROM wide_tie GROUP BY k_grp) s)
			ORDER BY k_grp, k_wide
		) r
	$q$;
	q_toast  text := $q$
		SELECT k_grp, md5(k_ext) AS e_md5
		FROM (
			SELECT k_grp, k_ext
			FROM wide_ext
			WHERE EXISTS (SELECT 1 FROM (SELECT k_grp, count(*) FROM wide_ext GROUP BY k_grp) s)
			ORDER BY k_grp, k_ext
		) r
	$q$;
BEGIN
	SET LOCAL work_mem = '4MB';
	SET LOCAL sift.enable_agg = on;
	plan_txt := '';
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q_ext LOOP
		plan_txt := plan_txt || l || E'\n';
	END LOOP;
	IF plan_txt NOT LIKE '%Custom Scan (Sift Sort)%' OR
	   plan_txt NOT LIKE '%Sort Method: Value ranks (prefix)%' THEN
		RAISE EXCEPTION 'wide_tie did not run hybrid Value ranks (prefix) sort:%', E'\n' || plan_txt;
	END IF;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_ext || ') r' INTO h_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_ext || ') r' INTO h_off;
	IF h_on IS DISTINCT FROM h_off THEN
		RAISE EXCEPTION 'wide_tie output mismatch: sift=% pg=%', h_on, h_off;
	END IF;

	SET LOCAL work_mem = '512kB';
	SET LOCAL sift.enable_agg = on;
	plan_txt := '';
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q_toast LOOP
		plan_txt := plan_txt || l || E'\n';
	END LOOP;
	IF plan_txt NOT LIKE '%Custom Scan (Sift Sort)%' OR
	   plan_txt NOT LIKE '%Sort Method: Value ranks (prefix)%' THEN
		RAISE EXCEPTION 'wide_ext did not run hybrid Value ranks (prefix) sort:%', E'\n' || plan_txt;
	END IF;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_toast || ') r' INTO h_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(string_agg(r::text, E''\n'')) FROM (' || q_toast || ') r' INTO h_off;
	IF h_on IS DISTINCT FROM h_off THEN
		RAISE EXCEPTION 'wide_ext output mismatch: sift=% pg=%', h_on, h_off;
	END IF;
END $$;

ROLLBACK;

-- 9) statement_timeout cancels promptly during large tie-group sort
\set VERBOSITY sqlstate
BEGIN;
CREATE TEMP TABLE timeout_tie (id int4, k_grp int4, k_wide text) ON COMMIT DROP;
INSERT INTO timeout_tie
SELECT g, 1,
       CASE WHEN g <= 4096 THEN lpad((g % 2500)::text, 5, '0')
            ELSE repeat('x', 16000) || lpad(((g::bigint * 7919) % 12000)::text, 5, '0') END
FROM generate_series(1, 12000) g;
SET LOCAL maintenance_work_mem = '256MB';
CREATE INDEX timeout_tie_idx ON timeout_tie USING sift_col (id, k_grp, k_wide);
RESET maintenance_work_mem;
ANALYZE timeout_tie;
SET LOCAL work_mem = '4MB';
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.enable_agg = on;
SET LOCAL statement_timeout = '20ms';
SELECT count(*) FROM (
	SELECT k_grp, k_wide
	FROM timeout_tie
	WHERE EXISTS (SELECT 1 FROM (SELECT k_grp, count(*) FROM timeout_tie GROUP BY k_grp) s)
	ORDER BY k_grp, k_wide
) q;
ROLLBACK;
\set VERBOSITY default
