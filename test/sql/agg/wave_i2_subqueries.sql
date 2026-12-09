-- Wave I2: <> ALL anti-join / hashed SubPlan 3VL, correlated scalar count(*) subqueries,
-- ROLLUP / DISTINCT / COUNT(DISTINCT) over UNION ALL, LEFT JOIN LATERAL (jsonb_each LEFT JOIN map_rules),
-- LEFT JOIN dims ... LEFT JOIN LATERAL unnest(d.categories), scalar lateral aggregates,
-- prefix-index unordered LIMIT 1 (key_order and Sort Projection), and two_level with >= 2 outer dims.
CREATE EXTENSION IF NOT EXISTS pg_sift_helpers;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '64MB';

CREATE FUNCTION check_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff bigint;
	saved text := current_setting('sift.enable_agg');
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('CREATE TEMP TABLE r_on AS %s', q);
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('CREATE TEMP TABLE r_off AS %s', q);
	PERFORM set_config('sift.enable_agg', saved, true);
	SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) d;
	DROP TABLE r_on, r_off;
	RETURN diff = 0;
END $$;

CREATE FUNCTION plan_has(q text, pat text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l LIKE '%' || pat || '%' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;

-- Shared fixtures
CREATE TABLE fact_st (id int PRIMARY KEY, did int, k int, k_nn int NOT NULL, k2 int, v int, doc jsonb) USING sift_table;
INSERT INTO fact_st
SELECT i, i % 100,
       CASE WHEN i % 25 = 0 THEN NULL ELSE i % 50 END,
       i % 50,
       i % 4,
       i,
       CASE WHEN i % 10 = 0 THEN NULL
            WHEN i % 10 = 1 THEN '{}'::jsonb
            WHEN i % 10 = 2 THEN jsonb_build_object('a', NULL, 'c', '3')
            ELSE jsonb_build_object('a', (i % 5)::text, 'b', (i % 3)::text) END
FROM generate_series(1, 50000) i;
VACUUM (FREEZE, ANALYZE) fact_st;

CREATE TABLE fact_col (id int, k int, v int);
INSERT INTO fact_col SELECT i, CASE WHEN i % 25 = 0 THEN NULL ELSE i % 50 END, i FROM generate_series(1, 50000) i;
CREATE INDEX fact_col_ix ON fact_col USING sift_col (id, k, v);
VACUUM (FREEZE, ANALYZE) fact_col;

CREATE TABLE dim_all (id int PRIMARY KEY, k int, k_nn int NOT NULL, cats text[]);
INSERT INTO dim_all VALUES
	(0, 10, 10, NULL),
	(1, 20, 20, '{}'::text[]),
	(2, 30, 30, ARRAY['cat_a', 'cat_b']),
	(3, NULL, 99, ARRAY['cat_c', NULL]);
INSERT INTO dim_all SELECT i, i % 60, i % 60, CASE WHEN i % 4 = 0 THEN NULL WHEN i % 4 = 1 THEN '{}'::text[] ELSE ARRAY['x' || (i % 3), 'y'] END FROM generate_series(4, 89) i;
VACUUM ANALYZE dim_all;

CREATE TABLE empty_dim (id int, k int NOT NULL);
VACUUM ANALYZE empty_dim;

-- 1. <> ALL anti-join (non-null correlated) & uncorrelated hashed SubPlan (exact 3VL)
SET sift.agg_force = on;
SELECT check_parity($$SELECT count(*) c1, count(k) c2 FROM fact_col WHERE k <> ALL (SELECT k FROM dim_all WHERE id < 5)$$) AS p1_uncorr_with_null,
       plan_has($$SELECT count(*) FROM fact_col WHERE k <> ALL (SELECT k FROM dim_all WHERE id < 5)$$, 'Pushed Filter: (NOT (ANY') AS plan1_uncorr,
       check_parity($$SELECT count(*) c1 FROM fact_col WHERE k <> ALL (SELECT k FROM empty_dim)$$) AS p1_uncorr_empty,
       check_parity($$SELECT count(*) c1 FROM fact_col WHERE k <> ALL (SELECT k FROM dim_all WHERE k IS NOT NULL)$$) AS p1_uncorr_nonnull,
       check_parity($$SELECT count(*) c1 FROM fact_st WHERE k_nn <> ALL (SELECT d.k_nn FROM dim_all d WHERE d.id = fact_st.id)$$) AS p1_corr_anti,
       plan_has($$SELECT count(*) FROM fact_st WHERE k_nn <> ALL (SELECT d.k_nn FROM dim_all d WHERE d.id = fact_st.id)$$, 'Lookup Joins: d (anti)') AS plan1_anti,
       check_parity($$SELECT count(*) c1 FROM fact_st WHERE k <> ALL (SELECT d.k FROM dim_all d WHERE d.id = fact_st.id)$$) AS p1_corr_nullable_3vl,
       check_parity($$SELECT id, (k <> ALL (SELECT k FROM dim_all WHERE k IS NOT NULL)) AS flag FROM fact_col WHERE id <= 30$$) AS p1_select_3vl;

-- 1b. PG18 NOT NULL ... NOT VALID on outer and inner columns containing NULLs
CREATE TABLE nv_fact (id int PRIMARY KEY, k int) USING sift_table;
INSERT INTO nv_fact VALUES (1, 10), (2, 20), (3, NULL);
CREATE TABLE nv_dim (id int PRIMARY KEY, k int);
INSERT INTO nv_dim VALUES (1, 10), (2, NULL);
DO $$ BEGIN
  IF current_setting('server_version_num')::int >= 180000 THEN
    EXECUTE 'ALTER TABLE nv_fact ADD CONSTRAINT nv_fact_k_nn NOT NULL k NOT VALID';
    EXECUTE 'ALTER TABLE nv_dim ADD CONSTRAINT nv_dim_k_nn NOT NULL k NOT VALID';
  END IF;
END $$;
VACUUM ANALYZE nv_fact, nv_dim;
SELECT check_parity($$SELECT count(*) c1 FROM nv_fact f WHERE f.k <> ALL (SELECT d.k FROM nv_dim d WHERE d.id = f.id)$$) AS p1_not_valid_nn,
       NOT plan_has($$SELECT count(*) FROM nv_fact f WHERE f.k <> ALL (SELECT d.k FROM nv_dim d WHERE d.id = f.id)$$, 'Lookup Joins: d (anti)') AS p1_not_valid_no_anti;

-- 2. Correlated scalar count(*) subqueries (0 on empty, HAVING, WHERE, SELECT)
SELECT check_parity($$SELECT count(*) c1 FROM fact_col f WHERE (SELECT count(*) FROM dim_all d WHERE d.k = f.k) = 0$$) AS p2_where_count_zero,
       plan_has($$SELECT count(*) FROM fact_col f WHERE (SELECT count(*) FROM dim_all d WHERE d.k = f.k) = 0$$, 'Sift Aggregate') AS plan2_where,
       check_parity($$SELECT f.k, count(*) c1 FROM fact_col f GROUP BY f.k HAVING sum((SELECT count(*) FROM dim_all d WHERE d.k = f.k)) > 0$$) AS p2_having_count,
       plan_has($$SELECT f.k, count(*) FROM fact_col f GROUP BY f.k HAVING sum((SELECT count(*) FROM dim_all d WHERE d.k = f.k)) > 0$$, 'Sift Aggregate') AS plan2_having,
       check_parity($$SELECT f.k, count(*) c1, sum((SELECT count(d.k) FROM dim_all d WHERE d.id = f.did)) s1 FROM fact_st f GROUP BY f.k$$) AS p2_select_agg_count,
       check_parity($$SELECT f.id, (SELECT count(*) FROM dim_all d WHERE d.k = f.k) c1 FROM fact_col f WHERE f.id <= 100$$) AS p2_flat_select;

-- 3. ROLLUP / DISTINCT / COUNT(DISTINCT) over UNION ALL
CREATE TABLE arm1 (id int PRIMARY KEY, k int, grp text, v int) USING sift_table;
INSERT INTO arm1 SELECT i, CASE WHEN i % 100 = 0 THEN NULL ELSE i % 20 END, 'A', i FROM generate_series(1, 50000) i;
CREATE TABLE arm2 (id int PRIMARY KEY, k int, grp text, v int) USING sift_table;
INSERT INTO arm2 SELECT i, i % 20, CASE WHEN i % 50 = 0 THEN NULL ELSE 'B' END, i FROM generate_series(1, 50000) i;
VACUUM (FREEZE, ANALYZE) arm1, arm2;

SELECT check_parity($$SELECT k, grp, GROUPING(k, grp) g, count(*) c1, sum(v) s1, avg(v) a1 FROM (SELECT k, grp, v FROM arm1 UNION ALL SELECT k, grp, v FROM arm2) u GROUP BY ROLLUP(k, grp)$$) AS p3_rollup,
       plan_has($$SELECT k, grp, GROUPING(k, grp), count(*), sum(v), avg(v) FROM (SELECT k, grp, v FROM arm1 UNION ALL SELECT k, grp, v FROM arm2) u GROUP BY ROLLUP(k, grp)$$, 'Sift Aggregate') AS plan3_rollup,
       check_parity($$SELECT DISTINCT k, grp FROM (SELECT k, grp FROM arm1 UNION ALL SELECT k, grp FROM arm2) u$$) AS p3_distinct,
       plan_has($$SELECT DISTINCT k, grp FROM (SELECT k, grp FROM arm1 UNION ALL SELECT k, grp FROM arm2) u$$, 'Sift Aggregate') AS plan3_distinct,
       check_parity($$SELECT grp, count(DISTINCT k) cd1, sum(DISTINCT k) sd1, count(*) c1, sum(v) s1 FROM (SELECT k, grp, v FROM arm1 UNION ALL SELECT k, grp, v FROM arm2) u GROUP BY grp$$) AS p3_count_dist,
       plan_has($$SELECT grp, count(DISTINCT k), sum(DISTINCT k), count(*), sum(v) FROM (SELECT k, grp, v FROM arm1 UNION ALL SELECT k, grp, v FROM arm2) u GROUP BY grp$$, 'Sift Aggregate') AS plan3_count_dist,
       check_parity($$SELECT count(DISTINCT k) cd1, sum(DISTINCT k) sd1 FROM (SELECT k FROM arm1 WHERE id < 0 UNION ALL SELECT k FROM arm2 WHERE id < 0) u$$) AS p3_empty_dist,
       check_parity($$SELECT count(*) c1, count(k) c2, sum(v) s1 FROM (SELECT k, v FROM arm1 WHERE id < 0 UNION ALL SELECT k, v FROM arm2 WHERE id < 0) u$$) AS p3_empty_count;

-- 4. LEFT JOIN LATERAL (jsonb_each(...) LEFT JOIN map_rules ...)
CREATE TABLE map_rules (key text, grp text);
INSERT INTO map_rules VALUES ('a', 'alpha1'), ('a', 'alpha2'), ('c', 'gamma');
VACUUM ANALYZE map_rules;

SELECT check_parity($$SELECT mr.g, count(*) c1 FROM fact_st f LEFT JOIN LATERAL (SELECT e.key, COALESCE(mr.grp, 'unmapped') AS g FROM jsonb_each_text(f.doc) e LEFT JOIN map_rules mr ON mr.key = e.key) mr ON true GROUP BY 1$$) AS p4_left_lat_coalesce,
       plan_has($$SELECT mr.g, count(*) FROM fact_st f LEFT JOIN LATERAL (SELECT e.key, COALESCE(mr.grp, 'unmapped') AS g FROM jsonb_each_text(f.doc) e LEFT JOIN map_rules mr ON mr.key = e.key) mr ON true GROUP BY 1$$, 'Expansion: Left lateral jsonb_each_text') AS plan4_left_lat,
       check_parity($$SELECT f.k2, mr.grp, count(*) c1 FROM fact_st f LEFT JOIN LATERAL (SELECT e.key, mr.grp FROM jsonb_each(f.doc) e LEFT JOIN map_rules mr ON mr.key = e.key) mr ON true GROUP BY 1, 2$$) AS p4_left_each,
       check_parity($$SELECT f.k2, count(*) c1 FROM fact_st f LEFT JOIN LATERAL (SELECT e.key, COALESCE(mr.grp, 'unmapped') AS g FROM jsonb_each_text(f.doc) e LEFT JOIN map_rules mr ON mr.key = e.key) mr ON true WHERE EXISTS (SELECT 1 FROM map_rules mr2 WHERE mr2.grp = mr.g) GROUP BY 1$$) AS p4_left_lat_exists;

-- 5. LEFT JOIN dims ... LEFT JOIN LATERAL unnest(d.categories)
SELECT check_parity($$SELECT u.cat, count(*) c1, count(d.id) c2 FROM fact_st f LEFT JOIN dim_all d ON d.id = f.did LEFT JOIN LATERAL unnest(d.cats) u(cat) ON true GROUP BY 1$$) AS p5_left_dim_unnest,
       plan_has($$SELECT u.cat, count(*), count(d.id) FROM fact_st f LEFT JOIN dim_all d ON d.id = f.did LEFT JOIN LATERAL unnest(d.cats) u(cat) ON true GROUP BY 1$$, 'Lookup Joins: d (left), u (function) (left)') AS plan5_left_dim_unnest,
       check_parity($$SELECT COALESCE(u.cat, 'none') c0, count(*) c1 FROM fact_st f LEFT JOIN dim_all d ON d.id = f.did LEFT JOIN LATERAL unnest(d.cats) u(cat) ON true GROUP BY 1$$) AS p5_left_dim_coalesce;

-- 6. Scalar lateral aggregates LEFT JOIN LATERAL (SELECT agg(...) FROM ... WHERE ...)
SELECT check_parity($$SELECT f.k, count(*) c1, sum(lat.cnt) s1, sum(lat.tot) s2, min(lat.mn) m1, max(lat.mx) m2, round(avg(lat.av)::numeric, 6) a1 FROM fact_st f LEFT JOIN LATERAL (SELECT count(*) cnt, sum(id) tot, min(id) mn, max(id) mx, avg(id) av FROM dim_all d WHERE d.id = f.did) lat ON true GROUP BY f.k$$) AS p6_scalar_lat,
       plan_has($$SELECT f.k, count(*), sum(lat.cnt), sum(lat.tot), min(lat.mn), max(lat.mx), round(avg(lat.av)::numeric, 6) FROM fact_st f LEFT JOIN LATERAL (SELECT count(*) cnt, sum(id) tot, min(id) mn, max(id) mx, avg(id) av FROM dim_all d WHERE d.id = f.did) lat ON true GROUP BY f.k$$, 'Sift Aggregate') AS plan6_scalar_lat,
       check_parity($$SELECT f.k, count(*) c1, sum(lat.cnt) s1 FROM fact_st f LEFT JOIN LATERAL (SELECT count(*) cnt FROM dim_all d WHERE d.k = f.k HAVING count(*) > 1) lat ON true GROUP BY f.k$$) AS p6_left_having,
       check_parity($$SELECT f.k, count(*) c1, sum(lat.cnt) s1 FROM fact_st f INNER JOIN LATERAL (SELECT count(*) cnt FROM dim_all d WHERE d.k = f.k HAVING count(*) > 1) lat ON true GROUP BY f.k$$) AS p6_inner_having,
       check_parity($$SELECT f.k, count(*) c1, sum(lat.c_null) sn1, sum(lat.n_null) sn2, count(lat.c_null) cn1, count(lat.n_null) cn2 FROM fact_st f LEFT JOIN LATERAL (SELECT CASE WHEN count(*) = 1 THEN NULL ELSE 42 END AS c_null, NULLIF(count(*), 1) AS n_null FROM dim_all d WHERE d.id = f.did) lat ON true GROUP BY f.k$$) AS p6_null_preserved,
       check_parity($$SELECT f.k, count(*) c1, count(o.id) co1 FROM fact_st f LEFT JOIN LATERAL (SELECT count(*) cnt FROM dim_all d WHERE d.id = f.did) lat ON true JOIN dim_all o ON o.id = lat.cnt GROUP BY f.k$$) AS p6_enclosing_join,
       check_parity($$SELECT f.k, count(*) c1 FROM fact_st f LEFT JOIN LATERAL (SELECT count(*) cnt FROM dim_all d WHERE d.id = f.did) lat ON true WHERE EXISTS (SELECT 1 FROM dim_all o WHERE o.id = lat.cnt) GROUP BY f.k$$) AS p6_enclosing_exists;
RESET sift.agg_force;

-- 7. Prefix-index unordered LIMIT 1 (key_order pruned Seq Scan & Sort Projection Scan + MVCC)
CREATE TABLE tbl_ko (id int, k int, v int) USING sift_table;
INSERT INTO tbl_ko SELECT i, i, i FROM generate_series(1, 50000) i;
SELECT sift.table_set_option('tbl_ko', 'key_order', 'k, id');
VACUUM FULL tbl_ko;
ANALYZE tbl_ko;

CREATE TABLE tbl_proj (id int, k int, v int) USING sift_table;
INSERT INTO tbl_proj SELECT i, i, i FROM generate_series(1, 50000) i;
VACUUM (FREEZE, ANALYZE) tbl_proj;
CREATE INDEX tbl_proj_p_k ON tbl_proj USING sift_proj (k, id) WITH (include = 'all');

SELECT (SELECT k FROM tbl_ko WHERE k = 49995 LIMIT 1) AS ko_val,
       (SELECT k FROM tbl_proj WHERE k = 49995 LIMIT 1) AS proj_val,
       plan_has($$SELECT id, v FROM tbl_proj WHERE k = 49995 LIMIT 1$$, 'Custom Scan (Sift Projection Scan)') AS plan7_proj_ulim;

BEGIN;
DELETE FROM tbl_proj WHERE k = 49995;
SELECT k, v FROM tbl_proj WHERE k BETWEEN 49994 AND 49996 LIMIT 1;
ROLLBACK;
SELECT k, v FROM tbl_proj WHERE k = 49995 LIMIT 1;

-- 8. two_level with >= 2 outer dims (INNER star, LEFT multi-dim + snowflake + ROLLUP, combined preserved spine LEFT JOIN arms, parallel)
SET sift.test_create_format1 = on;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE ev2 (id int PRIMARY KEY, k1 int, k2 int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO ev2
SELECT i,
       CASE WHEN i % 7 = 0 THEN NULL ELSE i % 5 END,
       CASE WHEN i % 9 = 0 THEN NULL ELSE i % 4 END,
       jsonb_build_object('parts', (SELECT jsonb_agg(jsonb_build_object('cat', 'c' || ((i + j) % 3), 'score', (i * j) % 10)) FROM generate_series(1, 1 + i % 3) j))
FROM generate_series(1, 400) i;
CREATE INDEX ev2_ix ON ev2 USING sift_col (id, k1, k2, doc) WITH (paths = 'doc.parts[]{cat text, score float8}');

CREATE TABLE td1 (id int, label1 text, d2_id int);
INSERT INTO td1 VALUES (0, 'L0', 0), (1, 'L1a', 1), (1, 'L1b', 2), (2, 'L2', NULL), (99, 'L_unused', 99);
CREATE TABLE td2 (id int, label2 text, weight int);
INSERT INTO td2 VALUES (0, 'W0', 10), (1, 'W1', 20), (2, 'W2a', 30), (2, 'W2b', 40), (88, 'W_unused', 88);
CREATE TABLE td3 (id int, tag text);
INSERT INTO td3 VALUES (0, 'T0'), (1, 'T1');
VACUUM (FREEZE, ANALYZE) ev2, td1, td2, td3;

SET sift.agg_force = on;
SELECT check_parity($$WITH arms AS (SELECT e.id, e.k1, e.k2, o.cat, avg(o.score) sc, count(*) n FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2, o.cat UNION ALL SELECT e.id, e.k1, e.k2, NULL::text, avg(o.score), count(*) FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2) SELECT td1.label1, td2.label2, m.cat, count(*) c1, count(DISTINCT m.id) cd1, sum(m.n) sn1 FROM arms m JOIN td1 ON td1.id = m.k1 JOIN td2 ON td2.id = m.k2 GROUP BY td1.label1, td2.label2, m.cat$$) AS p8_star2,
       plan_has($$WITH arms AS (SELECT e.id, e.k1, e.k2, o.cat, avg(o.score) sc, count(*) n FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2, o.cat UNION ALL SELECT e.id, e.k1, e.k2, NULL::text, avg(o.score), count(*) FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2) SELECT td1.label1, td2.label2, m.cat, count(*), count(DISTINCT m.id), sum(m.n) FROM arms m JOIN td1 ON td1.id = m.k1 JOIN td2 ON td2.id = m.k2 GROUP BY td1.label1, td2.label2, m.cat$$, 'Custom Scan (Sift Two-Level Aggregate)') AS plan8_star2,
       check_parity($$WITH arms AS (SELECT e.id, e.k1, e.k2, o.cat, avg(o.score) sc, count(*) n FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2, o.cat UNION ALL SELECT e.id, e.k1, e.k2, NULL::text, avg(o.score), count(*) FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2) SELECT td1.label1, COALESCE(td2.label2, 'none') l2, td3.tag, GROUPING(td1.label1, td3.tag) g, count(*) c1, sum(m.n) sn1 FROM arms m LEFT JOIN td1 ON td1.id = m.k1 LEFT JOIN td2 ON td2.id = td1.d2_id AND td2.weight > 15 LEFT JOIN td3 ON td3.id = m.k2 GROUP BY ROLLUP(td1.label1, COALESCE(td2.label2, 'none'), td3.tag)$$) AS p8_3dim_left,
       check_parity($$WITH arms AS (SELECT e.id, e.k1, e.k2, o.cat, avg(o.score) sc, count(*) n FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2, o.cat UNION ALL SELECT e.id, e.k1, e.k2, NULL::text, avg(o.score), count(*) FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2) SELECT td1.label1, td2.label2, m.cat, count(*) c1, sum(m.n) sn1 FROM (td1 LEFT JOIN td2 ON td2.id = td1.d2_id) LEFT JOIN arms m ON m.k1 = td1.id AND m.k2 = td2.id GROUP BY td1.label1, td2.label2, m.cat$$) AS p8_spine_left2,
       check_parity($$WITH arms AS (SELECT e.id, e.k1, e.k2, o.cat, avg(o.score) sc, count(*) n FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2, o.cat UNION ALL SELECT e.id, e.k1, e.k2, NULL::text, avg(o.score), count(*) FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2) SELECT td1.label1, COALESCE(td2.label2, 'none') l2, td3.tag, count(*) c1, sum(m.n) sn1 FROM arms m LEFT JOIN td1 ON td1.id = m.k1 LEFT JOIN td2 ON td2.id = td1.d2_id LEFT JOIN td3 ON td3.tag = ('T' || m.k2) GROUP BY 1, 2, 3$$) AS p8_text_key_left;

SET max_parallel_workers_per_gather = 2;
SET debug_parallel_query = on;
SELECT check_parity($$WITH arms AS (SELECT e.id, e.k1, e.k2, o.cat, avg(o.score) sc, count(*) n FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2, o.cat UNION ALL SELECT e.id, e.k1, e.k2, NULL::text, avg(o.score), count(*) FROM ev2 e CROSS JOIN LATERAL jsonb_to_recordset(e.doc['parts']) o(cat text, score float8) GROUP BY e.id, e.k1, e.k2) SELECT td1.label1, td2.label2, m.cat, count(*) c1, sum(m.n) sn1 FROM arms m LEFT JOIN td1 ON td1.id = m.k1 LEFT JOIN td2 ON td2.id = m.k2 GROUP BY td1.label1, td2.label2, m.cat$$) AS p8_parallel_ok;
RESET debug_parallel_query;
RESET max_parallel_workers_per_gather;
RESET sift.agg_force;

DROP FUNCTION check_parity(text), plan_has(text, text);
DROP TABLE fact_st, fact_col, dim_all, empty_dim, nv_fact, nv_dim, arm1, arm2, map_rules, tbl_ko, tbl_proj, ev2, td1, td2, td3 CASCADE;
DROP EXTENSION pg_sift_helpers;
