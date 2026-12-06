-- Wide numeric keys and correlated-WHERE underestimated cells with non-spillable generic aggregates
-- across all 4 flavors (F2/F1 sift_col and sift_table): never hits ERROR 54000, matches PostgreSQL.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET enable_seqscan = off;
SET sift.agg_force = on;

DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;

CREATE TEMP TABLE tw_src AS
SELECT g AS id,
       (g % 4) AS c1,
       (g % 4) AS c2,
       (g % 4) AS c3,
       (rpad('1', 2000, '9') || '.' || lpad(g::text, 6, '0'))::numeric AS knum,
       (g * 1.1)::numeric AS vn
FROM generate_series(1, 8000) g;

CREATE TABLE tw_f2t (id int PRIMARY KEY, c1 int, c2 int, c3 int, knum numeric, vn numeric) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE tw_f2c (id int PRIMARY KEY, c1 int, c2 int, c3 int, knum numeric, vn numeric) WITH (autovacuum_enabled = false);
SET sift.test_create_format1 = on;
CREATE TABLE tw_f1t (id int PRIMARY KEY, c1 int, c2 int, c3 int, knum numeric, vn numeric) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE tw_f1c (id int PRIMARY KEY, c1 int, c2 int, c3 int, knum numeric, vn numeric) WITH (autovacuum_enabled = false);
RESET sift.test_create_format1;

INSERT INTO tw_f2t SELECT * FROM tw_src;
INSERT INTO tw_f2c SELECT * FROM tw_src;
INSERT INTO tw_f1t SELECT * FROM tw_src;
INSERT INTO tw_f1c SELECT * FROM tw_src;
DROP TABLE tw_src;

CREATE INDEX tw_f2c_ix ON tw_f2c USING sift_col (id, c1, c2, c3, knum, vn);
SET sift.test_create_format1 = on;
CREATE INDEX tw_f1c_ix ON tw_f1c USING sift_col (id, c1, c2, c3, knum, vn);
RESET sift.test_create_format1;

VACUUM (FREEZE, ANALYZE) tw_f2t, tw_f2c, tw_f1t, tw_f1c;

CREATE FUNCTION pg_temp.tw_sig(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE sig text;
BEGIN
	EXECUTE format('SELECT count(*) || '':'' || coalesce(sum(knum)::text, ''0'') || '':'' || coalesce(sum(v)::text, ''0'') FROM (%s) r(knum, v)', q) INTO sig;
	RETURN sig;
END $$;

CREATE FUNCTION pg_temp.tw_check(tbl text, q text, want_two bool, want_sig text)
RETURNS TABLE (flavor text, two_level bool, nrows bigint, same bool) LANGUAGE plpgsql AS $$
DECLARE
	sql text := format(q, tbl);
	seq bool := tbl LIKE '%t';
	j jsonb;
	got_sig text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	IF seq THEN SET LOCAL enable_seqscan = on; ELSE SET LOCAL enable_seqscan = off; END IF;
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || sql INTO j;
	two_level := EXISTS (SELECT FROM jsonb_path_query(j, 'strict $.**."Custom Plan Provider"') p WHERE p #>> '{}' = 'Sift Two-Level Aggregate');
	IF want_two IS NOT NULL AND two_level IS DISTINCT FROM want_two THEN
		RAISE EXCEPTION '%: expected two_level=%, got % for %', tbl, want_two, two_level, sql;
	END IF;
	got_sig := pg_temp.tw_sig(sql);
	flavor := tbl;
	nrows := split_part(got_sig, ':', 1)::bigint;
	same := got_sig = want_sig;
	RETURN NEXT;
END $$;

-- 1. Default work_mem = '4MB' freshly ANALYZEd wide numeric repro (never hits ERROR 54000)
SET work_mem = '4MB';
WITH qs(tag, q, want_two) AS (
	VALUES
	('wide_rollup', 'SELECT knum, avg(an) FROM (SELECT id, knum, avg(vn) an FROM %I GROUP BY id, knum) s GROUP BY ROLLUP(knum)', false),
	('wide_distinct', 'SELECT knum, sum(DISTINCT an) FROM (SELECT id, knum, avg(vn) an FROM %I GROUP BY id, knum) s GROUP BY knum', false),
	('single_wide_rollup', 'SELECT knum, avg(vn) FROM %I GROUP BY ROLLUP(knum)', false),
	('single_wide_distinct', 'SELECT knum, sum(DISTINCT vn) FROM %I GROUP BY knum', false)
),
wants AS (
	SELECT tag, q, want_two,
	       (SELECT pg_temp.tw_sig(format(q, 'tw_f2c'))
	        FROM (SELECT set_config('sift.enable_agg', 'off', true), set_config('enable_seqscan', 'on', true)) _) AS want_sig
	FROM qs
)
SELECT w.tag, c.*
FROM wants w,
     unnest(ARRAY['tw_f2c', 'tw_f1c', 'tw_f2t', 'tw_f1t']) t,
     LATERAL pg_temp.tw_check(t, w.q, w.want_two, w.want_sig) c
ORDER BY w.tag, c.flavor;

-- 2. Correlated WHERE underestimates cells so two_gen_fits admits Sift Two-Level Aggregate:
--    runtime group_freeze + AggRows spills generic keys cleanly (never hits ERROR 54000)
SET work_mem = '512kB';
SET hash_mem_multiplier = 1;
WITH qs(tag, q, want_two) AS (
	VALUES
	('corr_rollup', 'SELECT knum, avg(an) FROM (SELECT id, knum, avg(vn) an FROM %I WHERE c1 = 0 AND c2 = 0 AND c3 = 0 GROUP BY id, knum) s GROUP BY ROLLUP(knum)', true),
	('corr_distinct', 'SELECT knum, sum(DISTINCT an) FROM (SELECT id, knum, avg(vn) an FROM %I WHERE c1 = 0 AND c2 = 0 AND c3 = 0 GROUP BY id, knum) s GROUP BY knum', true)
),
wants AS (
	SELECT tag, q, want_two,
	       (SELECT pg_temp.tw_sig(format(q, 'tw_f2c'))
	        FROM (SELECT set_config('sift.enable_agg', 'off', true), set_config('enable_seqscan', 'on', true)) _) AS want_sig
	FROM qs
)
SELECT w.tag, c.*
FROM wants w,
     unnest(ARRAY['tw_f2c', 'tw_f1c', 'tw_f2t', 'tw_f1t']) t,
     LATERAL pg_temp.tw_check(t, w.q, w.want_two, w.want_sig) c
ORDER BY w.tag, c.flavor;

-- 3. Un-ANALYZEd table at tight work_mem: never hits ERROR 54000
CREATE TABLE tw_unan (id int PRIMARY KEY, c1 int, c2 int, c3 int, knum numeric, vn numeric) WITH (autovacuum_enabled = false);
INSERT INTO tw_unan SELECT id, c1, c2, c3, knum, vn FROM tw_f2c WHERE id <= 1000;
CREATE INDEX tw_unan_ix ON tw_unan USING sift_col (id, c1, c2, c3, knum, vn);
SET work_mem = '64kB';
WITH qs(tag, q) AS (
	VALUES
	('unan_rollup', 'SELECT knum, avg(an) FROM (SELECT id, knum, avg(vn) an FROM %I GROUP BY id, knum) s GROUP BY ROLLUP(knum)'),
	('unan_distinct', 'SELECT knum, sum(DISTINCT an) FROM (SELECT id, knum, avg(vn) an FROM %I GROUP BY id, knum) s GROUP BY knum')
),
wants AS (
	SELECT tag, q,
	       (SELECT pg_temp.tw_sig(format(q, 'tw_unan'))
	        FROM (SELECT set_config('sift.enable_agg', 'off', true), set_config('enable_seqscan', 'on', true)) _) AS want_sig
	FROM qs
)
SELECT w.tag, c.*
FROM wants w,
     LATERAL pg_temp.tw_check('tw_unan', w.q, NULL, w.want_sig) c
ORDER BY w.tag;

-- 4. Frozen multi-set generic-key spill where set[1] has ht.count == 0 when set[0] freezes
CREATE TABLE tw_mset (id int NOT NULL, k1 numeric, k2 numeric, vn numeric) WITH (autovacuum_enabled = false);
INSERT INTO tw_mset
SELECT g,
       (rpad('1', 2000, '9') || '.' || lpad(g::text, 6, '0'))::numeric,
       CASE WHEN g > 1500 THEN (rpad('2', 2000, '8') || '.' || lpad(g::text, 6, '0'))::numeric END,
       g * 1.5
FROM generate_series(1, 2000) g;
CREATE INDEX tw_mset_ix ON tw_mset USING sift_col (id, k1, k2, vn);
VACUUM (FREEZE, ANALYZE) tw_mset;
SET work_mem = '64kB';
CREATE FUNCTION pg_temp.mset_sig(q text, agg_on bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', agg_on::text, true);
	IF agg_on THEN SET LOCAL enable_seqscan = off; ELSE SET LOCAL enable_seqscan = on; END IF;
	EXECUTE format('SELECT count(*) || '':'' || coalesce(sum(cnt), 0) || '':'' || coalesce(sum(sv), 0) FROM (%s) r(k1, k2, cnt, sv)', q) INTO r;
	RETURN r;
END $$;

SELECT tag,
       pg_temp.mset_sig(q, true) = pg_temp.mset_sig(q, false) AS same,
       pg_temp.mset_sig(q, true) AS sig
FROM (VALUES
	('mset_disjoint_sets', 'SELECT k1, k2, count(*), sum(vn) FROM tw_mset GROUP BY GROUPING SETS ((k1), (k2), ())'),
	('mset_folded_rollup', 'SELECT k1, k2, count(*), avg(vn) FROM tw_mset GROUP BY GROUPING SETS ((k1, k2), (k2), ())')
) t(tag, q) ORDER BY tag;

-- 5. Frozen multi-set non-generic-key spill where set[1] has ht.count == 0 when set[0] freezes
CREATE TABLE tw_mset_txt (id int NOT NULL, t1 text, t2 text, v int) WITH (autovacuum_enabled = false);
INSERT INTO tw_mset_txt SELECT g, 'k' || (g % 20), NULL, g % 5 FROM generate_series(1, 100) g;
CREATE INDEX tw_mset_txt_ix ON tw_mset_txt USING sift_col (id, t1, t2, v);
VACUUM (FREEZE, ANALYZE) tw_mset_txt;
INSERT INTO tw_mset_txt
SELECT g,
       rpad('a', 1500, 'a') || lpad(g::text, 6, '0'),
       CASE WHEN g > 2500 THEN rpad('b', 1500, 'b') || lpad(g::text, 6, '0') END,
       g % 10
FROM generate_series(101, 3600) g;
RESET hash_mem_multiplier;
SELECT 'mset_txt_mode' AS tag,
       pg_temp.mset_sig(q, true) = pg_temp.mset_sig(q, false) AS same,
       pg_temp.mset_sig(q, true) AS sig
FROM (VALUES
	('SELECT t1, t2, count(*), mode() WITHIN GROUP (ORDER BY v) FROM tw_mset_txt GROUP BY GROUPING SETS ((t1), (t2), ())')
) t(q);
RESET work_mem;

DROP TABLE tw_mset_txt, tw_mset, tw_unan, tw_f2t, tw_f2c, tw_f1t, tw_f1c;
RESET ALL;
