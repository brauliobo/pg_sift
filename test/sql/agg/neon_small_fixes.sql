-- Regression tests for Neon small fact fixes across F2 and F1 (sift_table and sift_col):
-- 1. Correlated EXISTS referencing a main dimension (sh->semi && sh->sub_qual == NULL) beside raising ON/probe.
-- 2. Non-lateral INNER JOIN commuting with CROSS JOIN LATERAL (post_lateral_rels).
-- 3. DOMAIN columns on sift_table (pushed quals, GROUP BY, float8 domain bits, SeqScan pruning).
-- 4. TABLESAMPLE on parent in invert_of (EXISTS / NOT EXISTS).
-- 5. PK stripping (pk_strip) parity across F2 + F1 (indcheckxmin tested in isolation/agg/pk_strip_checkxmin).
-- requires: build col
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
CREATE SCHEMA neon_fixes;
SET search_path = neon_fixes, public;
\ir test/common/sql/agg/base.sql

CREATE FUNCTION check_q(name text, q text) RETURNS TABLE (label text, scan bool, same bool, outcome text) LANGUAGE sql AS $$
  SELECT name, runs_in_scan(q), outcome(q, false) = outcome(q, true), left(outcome(q, true), 80)
$$;

-- Setup domains for Finding 3
CREATE DOMAIN pos_i4 AS int4 CHECK (VALUE > 0);
CREATE DOMAIN dom_i8 AS int8;
CREATE DOMAIN dom_dt AS date;
CREATE DOMAIN dom_f8 AS float8;
CREATE DOMAIN dom_txt AS text;
CREATE DOMAIN dom_num AS numeric(10, 2);

-- Setup tables across all 4 flavors: F2 sift_table, F1 sift_table, F2 sift_col, F1 sift_col
CREATE TABLE dim_e (id int PRIMARY KEY, kind text, score float8);
INSERT INTO dim_e SELECT g, 'k' || (g % 3), g % 9 + 1 FROM generate_series(1, 20) g;
CREATE TABLE dim_k (kind text PRIMARY KEY, name text);
INSERT INTO dim_k VALUES ('x', 'X'), ('y', 'Y'), ('z', 'Z');

CREATE TABLE fact_t2 (
  id int PRIMARY KEY, dim_id int NOT NULL REFERENCES dim_e(id), i4 int4, di4 pos_i4, di8 dom_i8,
  dd dom_dt, df8 dom_f8, dt dom_txt, dn dom_num, metrics jsonb, items jsonb, tags int[]
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO fact_t2
SELECT i, 1 + i % 20, i % 11, 1 + i % 5, (1 + i % 6)::dom_i8,
  (date '2026-01-01' + i % 5)::dom_dt, (CASE WHEN i % 2 = 0 THEN -2.5 ELSE 3.5 END)::dom_f8,
  ('t' || i % 4)::dom_txt, ((1 + i % 4) * 1.25)::dom_num,
  jsonb_build_object('x', i % 7),
  CASE WHEN i % 10 = 0 THEN '[]'::jsonb ELSE '[{"kind":"x"}]'::jsonb END,
  CASE WHEN i % 10 = 0 THEN '{}'::int[] ELSE ARRAY[1, 2] END
FROM generate_series(1, 300) i;
INSERT INTO fact_t2 VALUES
  (91001, 5, 1, 1, 1, '2026-01-01', -2.5, 't1', 1.25, '{"x": "bad"}', '[]', '{}'),
  (91002, 5, 1, 1, 1, '2026-01-01', 3.5, 't1', 1.25, '{"x": "bad"}', '[{"kind":"k0"}]', '{1}'),
  (91003, 5, 1, 1, 1, '2026-01-01', 3.5, 't1', 1.25, '{"x": 1}', '7', '{}');

SET sift.test_create_format1 = on;
CREATE TABLE fact_t1 (LIKE fact_t2 INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SET sift.test_create_format1 = off;
INSERT INTO fact_t1 SELECT * FROM fact_t2;

CREATE TABLE fact_c2 (LIKE fact_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO fact_c2 SELECT * FROM fact_t2;
CREATE INDEX fact_c2_col ON fact_c2 USING sift_col (id, dim_id, i4, di4, di8, dd, df8, dt, dn, metrics, items, tags)
  WITH (paths = 'metrics.* float8, items[]{kind text}');

CREATE TABLE fact_c1 (LIKE fact_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO fact_c1 SELECT * FROM fact_t2;
SET sift.test_create_format1 = on;
CREATE INDEX fact_c1_col ON fact_c1 USING sift_col (id, dim_id, i4, di4, di8, dd, df8, dt, dn, metrics, items, tags)
  WITH (paths = 'metrics.* float8, items[]{kind text}');
SET sift.test_create_format1 = off;

VACUUM (FREEZE, ANALYZE) dim_e, dim_k, fact_t2, fact_t1, fact_c2, fact_c1;

-- Findings 1 & 2 across all 4 flavors
SELECT c.* FROM unnest(ARRAY['fact_t2', 'fact_t1', 'fact_c2', 'fact_c1']) t, (VALUES
 ('F1 EXISTS main LEFT JOIN ON div-by-zero',
  $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dim_e d ON d.id = f.dim_id AND d.score < 100 / (f.id - 91001)
    WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = d.kind) AND (f.id < 10 OR f.id = 91001) GROUP BY 1$q$),
 ('F1 EXISTS main LEFT JOIN ON cast raises',
  $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dim_e d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8
    WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = d.kind) AND (f.id < 10 OR f.id = 91001) GROUP BY 1$q$),
 ('F1 EXISTS main LEFT JOIN ON div-by-zero vs scalar 22023',
  $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dim_e d ON d.id = f.dim_id AND d.score < 100 / (f.id - 91003)
    WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = d.kind) AND (f.id < 10 OR f.id = 91003) GROUP BY 1$q$),
 ('F2 LATERAL + non-lateral INNER JOIN on elem div-by-zero',
  $q$SELECT d.kind, count(*) FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x
    JOIN dim_e d ON d.kind = x ->> 'kind' AND (d.id < 0 OR d.score < 100 / (f.id - 91001))
    WHERE f.id < 10 OR f.id = 91001 GROUP BY 1$q$),
 ('F2 LATERAL + INNER JOIN + chained LEFT JOIN ON div-by-zero',
  $q$SELECT d2.kind, count(*) FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x
    JOIN dim_k d1 ON d1.kind = x ->> 'kind'
    LEFT JOIN dim_e d2 ON d2.id = f.dim_id AND d2.kind <> d1.kind AND d2.score < 100 / (f.id - 91001)
    WHERE f.id < 10 OR f.id = 91001 GROUP BY 1$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;

-- Finding 3: DOMAIN pushed quals on sift_table (F2 + F1) and sift_col (F2 + F1)
SELECT c.* FROM unnest(ARRAY['fact_t2', 'fact_t1', 'fact_c2', 'fact_c1']) t, (VALUES
 ('F3 domain int4 >= 2 GROUP BY',
  $q$SELECT di4, sum(i4) FROM %s WHERE di4 >= 2 GROUP BY di4$q$),
 ('F3 domain int8 IN GROUP BY',
  $q$SELECT di8, sum(i4) FROM %s WHERE di8 IN (2, 4) GROUP BY di8$q$),
 ('F3 domain date >= GROUP BY',
  $q$SELECT dd, sum(i4) FROM %s WHERE dd >= date '2026-01-03' GROUP BY dd$q$),
 ('F3 domain float8 < -1.0 GROUP BY',
  $q$SELECT df8, sum(i4) FROM %s WHERE df8 < -1.0 GROUP BY df8$q$),
 ('F3 domain text = GROUP BY',
  $q$SELECT dt, sum(i4) FROM %s WHERE dt = 't2' GROUP BY dt$q$),
 ('F3 domain numeric >= GROUP BY',
  $q$SELECT dn, sum(i4) FROM %s WHERE dn >= 2.00 GROUP BY dn$q$),
 ('F3 domain float8 < -1.0 SeqScan count',
  $q$SELECT count(*) FROM %s WHERE df8 < -1.0$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;

-- Finding 4: TABLESAMPLE on parent in invert_of across F2 + F1 (sift_table + sift_col)
CREATE TABLE inv_child (id int PRIMARY KEY, pid int, v int) WITH (autovacuum_enabled = false);
INSERT INTO inv_child SELECT i, 1 + (i % 150), i % 5 FROM generate_series(1, 600) i;
CREATE INDEX inv_child_col ON inv_child USING sift_col (id, pid, v);
ANALYZE inv_child;

CREATE FUNCTION has_sample_and_distinct(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; has_dist bool := false;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF l ~ 'count\(DISTINCT' THEN has_dist := true; END IF;
  END LOOP;
  RETURN has_dist;
END $$;

SELECT t, v.name,
  has_sample_and_distinct(format(v.q, t)) AS inverted,
  runq(format(v.q, t), true) = runq(format(v.q, t), false) AS same
FROM unnest(ARRAY['fact_t2', 'fact_t1', 'fact_c2', 'fact_c1']) t, (VALUES
 ('NOT EXISTS SYSTEM(50) REPEATABLE(1)',
  $q$SELECT count(*) FROM %s p TABLESAMPLE SYSTEM(50) REPEATABLE(1) WHERE NOT EXISTS (SELECT 1 FROM inv_child c WHERE c.pid = p.id)$q$),
 ('EXISTS SYSTEM(50) REPEATABLE(1)',
  $q$SELECT count(*) FROM %s p TABLESAMPLE SYSTEM(50) REPEATABLE(1) WHERE EXISTS (SELECT 1 FROM inv_child c WHERE c.pid = p.id)$q$),
 ('NOT EXISTS BERNOULLI(50) REPEATABLE(1)',
  $q$SELECT count(*) FROM %s p TABLESAMPLE BERNOULLI(50) REPEATABLE(1) WHERE NOT EXISTS (SELECT 1 FROM inv_child c WHERE c.pid = p.id)$q$)) v(name, q);

-- Finding 5: pk_strip basic parity across all 4 flavors (indcheckxmin tested in isolation/agg/pk_strip_checkxmin)
SELECT c.label, c.same FROM unnest(ARRAY['fact_t2', 'fact_t1', 'fact_c2', 'fact_c1']) t,
  check_q(t || ': F5 pk_strip valid PK', format($q$SELECT count(*) FROM %s f JOIN dim_e d ON d.id = f.dim_id$q$, t)) c;

-- Finding 6: DOMAIN <> qual pushdown, generic aggregate Slot TupleDesc, DOMAIN over uuid on F1 sift_table, DOMAIN over jsonb on F1 sift_col
CREATE DOMAIN dom_uuid AS uuid;
CREATE DOMAIN dom_jsonb AS jsonb;
CREATE DOMAIN dom_name AS name;

CREATE TABLE dom_t2 (
  id int PRIMARY KEY, d pos_i4, di8 dom_i8, dd dom_dt, dt dom_txt, dn dom_num, du dom_uuid, dj dom_jsonb, dname dom_name, dt_raw date
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO dom_t2
SELECT i, (1 + i % 10)::pos_i4, (1 + i % 6)::dom_i8, (date '2026-01-01' + i % 5)::dom_dt,
  ('t' || i % 4)::dom_txt, ((1 + i % 4) * 1.25)::dom_num,
  CASE WHEN i = 5000 THEN NULL ELSE md5(i::text)::uuid::dom_uuid END,
  CASE WHEN i = 5000 THEN NULL ELSE jsonb_build_object('a', i % 3) END,
  ('nm_' || i)::dom_name, date '2026-01-01' + i % 5
FROM generate_series(1, 5000) i;

SET sift.test_create_format1 = on;
CREATE TABLE dom_t1 (LIKE dom_t2 INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SET sift.test_create_format1 = off;
INSERT INTO dom_t1 SELECT * FROM dom_t2;

CREATE TABLE dom_c2 (LIKE dom_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO dom_c2 SELECT * FROM dom_t2;
CREATE INDEX dom_c2_col ON dom_c2 USING sift_col (id, d, di8, dd, dt, dn, du, dj, dname, dt_raw);

CREATE TABLE dom_c1 (LIKE dom_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO dom_c1 SELECT * FROM dom_t2;
SET sift.test_create_format1 = on;
CREATE INDEX dom_c1_col ON dom_c1 USING sift_col (id, d, di8, dd, dt, dn, du, dj, dname, dt_raw);
SET sift.test_create_format1 = off;

VACUUM (FREEZE, ANALYZE) dom_t2, dom_t1, dom_c2, dom_c1;

SELECT c.* FROM unnest(ARRAY['dom_t2', 'dom_t1', 'dom_c2', 'dom_c1']) t, (VALUES
 ('F6 <> pos_i4 count',
  $q$SELECT count(*) FROM %s WHERE d <> 5$q$),
 ('F6 <> pos_i4 cross-type int8',
  $q$SELECT count(*) FROM %s WHERE d <> 5::int8$q$),
 ('F6 <> dom_i8 cross-type int4',
  $q$SELECT count(*) FROM %s WHERE di8 <> 3$q$),
 ('F6 <> dom_dt',
  $q$SELECT count(*) FROM %s WHERE dd <> date '2026-01-03'$q$),
 ('F6 <> dom_txt',
  $q$SELECT count(*) FROM %s WHERE dt <> 't2'$q$),
 ('F6 <> dom_num',
  $q$SELECT count(*) FROM %s WHERE dn <> 2.50$q$),
 ('F6 <> dom_uuid',
  $q$SELECT count(*) FROM %s WHERE du <> 'c4ca4238-a0b9-2382-0dcc-509a6f75849b'::uuid$q$),
 ('F6 dom_uuid IS NULL',
  $q$SELECT count(*) FROM %s WHERE du IS NULL$q$),
 ('F6 dom_jsonb IS NULL',
  $q$SELECT count(*) FROM %s WHERE dj IS NULL$q$),
 ('F6 dom_jsonb GROUP BY',
  $q$SELECT dj, count(*) FROM %s GROUP BY dj$q$),
 ('F6 jsonb_agg(row_to_json) over domains',
  $q$SELECT jsonb_array_length(jsonb_agg(row_to_json(t))) FROM (SELECT id, d, di8, dd, dn, du, dj FROM %s WHERE d = 5 AND id <= 50) t$q$),
 ('F6 json_agg(row_to_json) empty filter',
  $q$SELECT json_agg(row_to_json(t)) FROM (SELECT id, d FROM %s WHERE d = 42) t$q$),
 ('F6 array_agg(ROW) over domain',
  $q$SELECT array_length(array_agg(ROW(id, d) ORDER BY id), 1) FROM %s WHERE d = 5$q$),
 ('F6 jsonb_agg(dom_jsonb)',
  $q$SELECT jsonb_array_length(jsonb_agg(dj ORDER BY id)) FROM %s WHERE id <= 10$q$),
 ('F7 = ANY(pos_i4[])',
  $q$SELECT count(*) FROM %s WHERE d = ANY(ARRAY[2, 5]::pos_i4[])$q$),
 ('F7 = ANY(dom_num[])',
  $q$SELECT count(*) FROM %s WHERE dn = ANY(ARRAY[1.25, 2.50]::dom_num[])$q$),
 ('F7 dom_name = name and array_agg',
  $q$SELECT count(*), array_length(array_agg(dname), 1) FROM %s WHERE dname = 'nm_42'::name$q$),
 ('F7 dom_dt = ANY(timestamp[])',
  $q$SELECT count(*) FROM %s WHERE dd = ANY(ARRAY[timestamp '2026-01-01', timestamp '2026-01-03'])$q$),
 ('F7 date = ANY(timestamp[])',
  $q$SELECT count(*) FROM %s WHERE dt_raw = ANY(ARRAY[timestamp '2026-01-01', timestamp '2026-01-03'])$q$),
 ('F7 dom_dt = ANY(timestamptz[])',
  $q$SELECT count(*) FROM %s WHERE dd = ANY(ARRAY[timestamptz '2026-01-01', timestamptz '2026-01-03'])$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;

-- Direct sift_col index scan (agg off) on domain ANY arrays
SET sift.enable_agg = off;
SET enable_seqscan = off;
SELECT t,
  (SELECT count(*) FROM dom_c2 WHERE t = 'dom_c2' AND d = ANY(ARRAY[2, 5]::pos_i4[])) +
  (SELECT count(*) FROM dom_c1 WHERE t = 'dom_c1' AND d = ANY(ARRAY[2, 5]::pos_i4[])) AS cnt_i4,
  (SELECT count(*) FROM dom_c2 WHERE t = 'dom_c2' AND dn = ANY(ARRAY[1.25, 2.50]::dom_num[])) +
  (SELECT count(*) FROM dom_c1 WHERE t = 'dom_c1' AND dn = ANY(ARRAY[1.25, 2.50]::dom_num[])) AS cnt_num
FROM unnest(ARRAY['dom_c2', 'dom_c1']) t;
RESET enable_seqscan;
RESET sift.enable_agg;

-- Finding 7: GROUPING SETS + jsonb_agg(row_to_json(subquery)) (with workers enabled so serial_why deparses) and work_mem='64kB' array_agg(ROW(...)) spill
SET max_parallel_workers_per_gather = 2;
SELECT c.* FROM unnest(ARRAY['dom_t2', 'dom_t1', 'dom_c2', 'dom_c1']) t, (VALUES
 ('F7 GROUPING SETS jsonb_agg(row_to_json(subquery))',
  $q$SELECT d, jsonb_array_length(jsonb_agg(row_to_json(s))) FROM (SELECT id, d FROM %s WHERE id <= 30) s GROUP BY GROUPING SETS ((d), ())$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;
RESET max_parallel_workers_per_gather;

SET work_mem = '64kB';
SET hash_mem_multiplier = 1;
SELECT c.* FROM unnest(ARRAY['dom_t2', 'dom_t1', 'dom_c2', 'dom_c1']) t, (VALUES
 ('F7 64kB array_agg(ROW(id, d)) GROUP BY d',
  $q$SELECT d, array_length(array_agg(ROW(id, d)), 1) FROM %s GROUP BY d$q$),
 ('F7 64kB array_agg(ROW(id, d, dname)) GROUP BY id % 50',
  $q$SELECT id %% 50 AS k, array_length(array_agg(ROW(id, d, dname)), 1) FROM %s GROUP BY id %% 50$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;
RESET hash_mem_multiplier;
RESET work_mem;

-- Parallel generic aggregate over domain expression across all 4 flavors
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT t, runq(format($q$SELECT bit_or(d + 1) FROM %s$q$, t), true) = runq(format($q$SELECT bit_or(d + 1) FROM %s$q$, t), false) AS par_same
FROM unnest(ARRAY['dom_t2', 'dom_t1', 'dom_c2', 'dom_c1']) t;
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;

-- Finding 8: unary prefix OpExpr in join ON must not segfault in key_op_joinable()
SELECT c.label, c.same FROM unnest(ARRAY['fact_t2', 'fact_t1', 'fact_c2', 'fact_c1']) t,
  check_q(t || ': F6 unary prefix op in join ON',
          format($q$SELECT count(*) FROM %s f LEFT JOIN dim_e d ON f.dim_id = d.id AND (?- lseg(point(f.dim_id, 0), point(d.id, 0)))$q$, t)) c;

-- Finding 9 (Wave I2 #2): subsequent LATERAL RTE_SUBQUERY referencing inlined jsonb_each_text mapping across all 4 flavors
CREATE TABLE lat_rules (k text, fk int);
INSERT INTO lat_rules VALUES ('x', 1), ('x', 2), ('x', 99);
VACUUM ANALYZE lat_rules;

SET sift.agg_force = on;
SELECT c.* FROM unnest(ARRAY['fact_t2', 'fact_t1', 'fact_c2', 'fact_c1']) t, (VALUES
 ('F9 lateral mr + l2 referencing mr.fk',
  $q$SELECT f.i4, l2.kind, count(*) FROM %s f
     LEFT JOIN LATERAL (SELECT e.key, m.fk FROM jsonb_each_text(f.metrics) e LEFT JOIN lat_rules m ON m.k = e.key) mr ON true
     LEFT JOIN LATERAL (SELECT d.kind FROM dim_e d WHERE d.id = mr.fk) l2 ON true
     WHERE f.id <= 40 GROUP BY 1, 2$q$),
 ('F9 lateral mr + l2 with CTE',
  $q$WITH cte AS (SELECT id, kind FROM dim_e WHERE id <= 10)
     SELECT f.i4, l2.kind, count(*) FROM %s f
     LEFT JOIN LATERAL (SELECT e.key, m.fk FROM jsonb_each_text(f.metrics) e LEFT JOIN lat_rules m ON m.k = e.key) mr ON true
     LEFT JOIN LATERAL (SELECT d.kind FROM cte d WHERE d.id = mr.fk LIMIT 1) l2 ON true
     WHERE f.id <= 40 GROUP BY 1, 2$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;
RESET sift.agg_force;

-- Finding 10 (Fix 3 + Fix 4b): FULL/RIGHT JOIN with NULL dim join keys + LATERAL jsonb_array_elements across F2 & F1 (including empty-fact, multipass, and Distinct Row Key gate)
CREATE TABLE dim_nulls (id int, tag text);
INSERT INTO dim_nulls VALUES (NULL, 'null_a'), (NULL, 'null_b'), (5, 'k5'), (9999, 'unmatched_9999');
CREATE TABLE dim_nulls_big (id int, tag text, pad text);
INSERT INTO dim_nulls_big VALUES (NULL, 'null_big1', repeat('p', 256)), (NULL, 'null_big2', repeat('q', 256)), (5, 'k5', 'ok');
INSERT INTO dim_nulls_big SELECT 1000 + g, 'pad_' || g, repeat('z', 256) FROM generate_series(1, 350) g;
VACUUM ANALYZE dim_nulls, dim_nulls_big;

CREATE TABLE rj_t2 (id int PRIMARY KEY, dim_id int, items jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO rj_t2 SELECT i, CASE WHEN i % 15 = 0 THEN NULL ELSE 1 + i % 10 END,
  CASE WHEN i % 5 = 0 THEN '[]'::jsonb WHEN i % 7 = 0 THEN NULL ELSE '[{"k":"a"},{"k":"b"}]'::jsonb END
FROM generate_series(1, 100) i;
SET sift.test_create_format1 = on;
CREATE TABLE rj_t1 (LIKE rj_t2 INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SET sift.test_create_format1 = off;
INSERT INTO rj_t1 SELECT * FROM rj_t2;
CREATE TABLE rj_c2 (LIKE rj_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO rj_c2 SELECT * FROM rj_t2;
CREATE INDEX rj_c2_col ON rj_c2 USING sift_col (id, dim_id, items) WITH (paths = 'items[]{k text}');
CREATE TABLE rj_c1 (LIKE rj_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO rj_c1 SELECT * FROM rj_t2;
SET sift.test_create_format1 = on;
CREATE INDEX rj_c1_col ON rj_c1 USING sift_col (id, dim_id, items) WITH (paths = 'items[]{k text}');
SET sift.test_create_format1 = off;

VACUUM (FREEZE, ANALYZE) rj_t2, rj_t1, rj_c2, rj_c1;

SET sift.agg_force = on;
SELECT c.* FROM unnest(ARRAY['rj_t2', 'rj_t1', 'rj_c2', 'rj_c1']) t, (VALUES
 ('F10 RIGHT JOIN NULL dim + LATERAL elements',
  $q$SELECT d.tag, count(*), count(f.id), count(x ->> 'k') FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x RIGHT JOIN dim_nulls d ON d.id = f.dim_id GROUP BY d.tag$q$),
 ('F10 FULL JOIN NULL dim + LATERAL elements',
  $q$SELECT d.tag, count(*), count(f.id), count(x ->> 'k') FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x FULL JOIN dim_nulls d ON d.id = f.dim_id GROUP BY d.tag$q$),
 ('F10 FULL JOIN NULL dim + count(DISTINCT f.id)',
  $q$SELECT d.tag, count(DISTINCT f.id) FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x FULL JOIN dim_nulls d ON d.id = f.dim_id GROUP BY d.tag$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;

-- Empty-fact (0 live rows with non-empty stats so planner picks Sift Aggregate)
BEGIN;
DELETE FROM rj_t2; DELETE FROM rj_t1; DELETE FROM rj_c2; DELETE FROM rj_c1;
SELECT c.* FROM unnest(ARRAY['rj_t2', 'rj_t1', 'rj_c2', 'rj_c1']) t, (VALUES
 ('F10 empty-fact RIGHT JOIN NULL dim + LATERAL',
  $q$SELECT d.tag, count(*), count(f.id), count(x ->> 'k') FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x RIGHT JOIN dim_nulls d ON d.id = f.dim_id GROUP BY d.tag$q$),
 ('F10 empty-fact FULL JOIN NULL dim + LATERAL',
  $q$SELECT d.tag, count(*), count(f.id), count(x ->> 'k') FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x FULL JOIN dim_nulls d ON d.id = f.dim_id GROUP BY d.tag$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;
ROLLBACK;

SET work_mem = '64kB';
SELECT c.label, c.scan, c.same FROM unnest(ARRAY['rj_t2', 'rj_t1', 'rj_c2', 'rj_c1']) t, (VALUES
 ('F10 multipass FULL JOIN NULL dim + LATERAL',
  $q$SELECT d.tag, count(*), count(f.id) FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x FULL JOIN dim_nulls_big d ON d.id = f.dim_id GROUP BY d.tag$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;
RESET work_mem;

-- Fix 4b: EXPLAIN (ANALYZE, VERBOSE) must omit Distinct Row Key when streams_nulls forces SAGG_COUNT_DISTINCT
CREATE FUNCTION has_distinct_row_key(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; found bool := false;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  PERFORM set_config(s, 'false', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, SUMMARY OFF, TIMING OFF) ' || q LOOP
    IF l LIKE '%Distinct Row Key:%' THEN found := true; END IF;
  END LOOP;
  RETURN found;
END $$;
SELECT t, has_distinct_row_key(format($q$SELECT d.tag, count(DISTINCT f.id) FROM %s f RIGHT JOIN dim_nulls d ON d.id = f.dim_id GROUP BY d.tag$q$, t)) AS distinct_row_key_shown
FROM unnest(ARRAY['rj_t2', 'rj_t1', 'rj_c2', 'rj_c1']) t;

-- Finding 11 (Fix 4a): INT64_MIN / INT64_MAX dim keys in star join (must not overflow float-to-uint64 in sift_star_dense_est)
CREATE TABLE dim_extreme (id bigint, tag text);
INSERT INTO dim_extreme VALUES (-9223372036854775808, 'min'), (9223372036854775807, 'max'), (2, 'two'), (NULL, 'null');
VACUUM ANALYZE dim_extreme;
SELECT c.* FROM unnest(ARRAY['fact_t2', 'fact_t1', 'fact_c2', 'fact_c1']) t, (VALUES
 ('F11 INT64_MIN/INT64_MAX dim keys JOIN',
  $q$SELECT d.tag, count(*), sum(f.i4) FROM %s f JOIN dim_extreme d ON d.id = f.di8 GROUP BY d.tag$q$),
 ('F11 INT64_MIN/INT64_MAX dim keys FULL JOIN',
  $q$SELECT d.tag, count(*), sum(f.i4) FROM %s f FULL JOIN dim_extreme d ON d.id = f.di8 GROUP BY d.tag$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;

-- Finding 12: mixed-sign interval in agg_interval_day_bounds (Const + VALUES CTE) must preserve 22008 parity
SELECT c.label, c.same, c.outcome FROM unnest(ARRAY['fact_t2', 'fact_t1', 'fact_c2', 'fact_c1']) t, (VALUES
 ('F12 mixed-sign interval Const 22008',
  $q$SELECT count(*) FROM %s f WHERE f.dd + interval '-1000000 months 30000000 days' > timestamp '1900-01-01' AND (f.metrics ->> 'x') = 'never'$q$),
 ('F12 mixed-sign interval mi Const 22008',
  $q$SELECT count(*) FROM %s f WHERE f.dd - interval '1000000 months -30000000 days' > timestamp '1900-01-01' AND (f.metrics ->> 'x') = 'never'$q$),
 ('F12 mixed-sign interval VALUES CTE 22008',
  $q$WITH ivs AS (SELECT k, iv FROM (VALUES (5, interval '-1000000 months 30000000 days'), (6, interval '1 day')) v(k, iv))
     SELECT count(*) FROM %s f JOIN ivs v ON v.k = f.dim_id WHERE f.dd + v.iv > timestamp '1900-01-01' AND 1 / (f.dim_id - v.k) >= 0$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;

-- Finding 13: sift_agg_gen_raises must include agg_aggref_raises (jsonb_object_agg NULL key 22023 vs f.big + 1 22003 in piped LEFT JOIN)
CREATE TABLE gen_pipe_t2 (
  id int PRIMARY KEY, dim_id int NOT NULL, k text, big int4 NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO gen_pipe_t2 VALUES (1, 1, NULL, 1), (2, 1, 'a', 2147483647);
INSERT INTO gen_pipe_t2 SELECT i, 1 + (i % 20), 'k' || (i % 5), i FROM generate_series(3, 300) i;
SET sift.test_create_format1 = on;
CREATE TABLE gen_pipe_t1 (LIKE gen_pipe_t2 INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SET sift.test_create_format1 = off;
INSERT INTO gen_pipe_t1 SELECT * FROM gen_pipe_t2;
CREATE TABLE gen_pipe_c2 (LIKE gen_pipe_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO gen_pipe_c2 SELECT * FROM gen_pipe_t2;
CREATE INDEX gen_pipe_c2_col ON gen_pipe_c2 USING sift_col (id, dim_id, k, big);
CREATE TABLE gen_pipe_c1 (LIKE gen_pipe_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO gen_pipe_c1 SELECT * FROM gen_pipe_t2;
SET sift.test_create_format1 = on;
CREATE INDEX gen_pipe_c1_col ON gen_pipe_c1 USING sift_col (id, dim_id, k, big);
SET sift.test_create_format1 = off;
VACUUM (FREEZE, ANALYZE) gen_pipe_t2, gen_pipe_t1, gen_pipe_c2, gen_pipe_c1;

SELECT t || ': ' || v.name AS label,
  runq(format(v.q, t), true) = runq(format(v.q, t), false) AS same,
  left(runq(format(v.q, t), true), 80) AS outcome
FROM unnest(ARRAY['gen_pipe_t2', 'gen_pipe_t1', 'gen_pipe_c2', 'gen_pipe_c1']) t, (VALUES
 ('F13 piped LEFT JOIN jsonb_object_agg vs derive ovf',
  $q$SELECT d.kind, jsonb_object_agg(f.k, 1), sum(f.big + 1) FROM %s f LEFT JOIN dim_e d ON d.id = f.dim_id GROUP BY 1$q$),
 ('F13 piped LEFT JOIN jsonb_object_agg vs jexpr ovf',
  $q$SELECT d.kind, jsonb_object_agg(f.k, 1), sum(CASE WHEN d.id IS NULL THEN 0 ELSE f.big + 1 END) FROM %s f LEFT JOIN dim_e d ON d.id = f.dim_id GROUP BY 1$q$)) v(name, q);

RESET sift.agg_force;

-- Finding 14 (48d8af9319): MemoizePath->param_exprs must be checked in out_param_rels under default GUCs (22012 parity across F2/F1 sift_table and sift_col)
CREATE TABLE dim_memoize (id int NOT NULL, unidx int NOT NULL, pad text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_memoize SELECT g, g % 10, repeat('p', 120) FROM generate_series(1, 5000) g;
CREATE INDEX dim_memoize_id_idx ON dim_memoize (id);

CREATE TABLE mem_t2 (
  id int PRIMARY KEY, dim_id int NOT NULL, denom int NOT NULL, grp text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO mem_t2
SELECT g, CASE WHEN g = 1 THEN 999999 ELSE 1 + (g % 3) END, CASE WHEN g = 1 THEN 0 ELSE 1 + (g % 2) END, 'g' || (g % 4)
FROM generate_series(1, 200) g;

SET sift.test_create_format1 = on;
CREATE TABLE mem_t1 (LIKE mem_t2 INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SET sift.test_create_format1 = off;
INSERT INTO mem_t1 SELECT * FROM mem_t2;

CREATE TABLE mem_c2 (LIKE mem_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO mem_c2 SELECT * FROM mem_t2;
CREATE INDEX mem_c2_col ON mem_c2 USING sift_col (id, dim_id, denom, grp);

CREATE TABLE mem_c1 (LIKE mem_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO mem_c1 SELECT * FROM mem_t2;
SET sift.test_create_format1 = on;
CREATE INDEX mem_c1_col ON mem_c1 USING sift_col (id, dim_id, denom, grp);
SET sift.test_create_format1 = off;

VACUUM (FREEZE, ANALYZE) dim_memoize, mem_t2, mem_t1, mem_c2, mem_c1;

CREATE FUNCTION has_memoize(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; found bool := false;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true);
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF l LIKE '%Memoize%' THEN found := true; END IF;
  END LOOP;
  RETURN found;
END $$;

SELECT has_memoize($q$SELECT f.grp, count(*), count(d.id) FROM mem_t2 f LEFT JOIN dim_memoize d ON d.id = f.dim_id AND d.unidx < 1000 / f.denom GROUP BY 1$q$) AS pg_uses_memoize_left,
       has_memoize($q$SELECT f.grp, count(*) FROM mem_t2 f JOIN dim_memoize d ON d.id = f.dim_id AND d.unidx < 1000 / f.denom GROUP BY 1$q$) AS pg_uses_memoize_inner;

SELECT t || ': ' || v.name AS label,
  pushed(format(v.q, t)) AS scan,
  runq(format(v.q, t), true) = runq(format(v.q, t), false) AS same,
  left(runq(format(v.q, t), true), 80) AS outcome
FROM unnest(ARRAY['mem_t2', 'mem_t1', 'mem_c2', 'mem_c1']) t, (VALUES
 ('F14 MemoizePath LEFT JOIN unidx < 1000 / f.denom 22012',
  $q$SELECT f.grp, count(*), count(d.id) FROM %s f LEFT JOIN dim_memoize d ON d.id = f.dim_id AND d.unidx < 1000 / f.denom GROUP BY 1$q$),
 ('F14 MemoizePath INNER JOIN unidx < 1000 / f.denom 22012',
  $q$SELECT f.grp, count(*) FROM %s f JOIN dim_memoize d ON d.id = f.dim_id AND d.unidx < 1000 / f.denom GROUP BY 1$q$)) v(name, q);

-- Finding 15 (Neon 5b81cec45b #2): MergePath with NULL outer merge key must preserve 22012 parity across F2 & F1
SET enable_hashjoin = off;
SET enable_nestloop = off;
SELECT c.label, c.scan, c.same, c.outcome FROM unnest(ARRAY['mem_t2', 'mem_t1', 'mem_c2', 'mem_c1']) t, (VALUES
 ('F15 MergePath NULL outer merge key 22012',
  $q$SELECT g.n, count(f.id) FROM generate_series(1, 2) g(n) LEFT JOIN %s f ON to_tsvector('simple', f.id::text) = (CASE WHEN g.n > 0 THEN NULL::tsvector END) AND 1000 / f.denom > 0 GROUP BY 1 ORDER BY 1$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;
RESET enable_nestloop;
RESET enable_hashjoin;

-- Finding 16 (Neon 5b81cec45b #3): HashJoin / unordered_join_eq_safe with NULL dim join key VALUES (NULL::jsonb) must preserve 22012 parity across F2 & F1
SELECT c.label, c.scan, c.same, c.outcome FROM unnest(ARRAY['mem_t2', 'mem_t1', 'mem_c2', 'mem_c1']) t, (VALUES
 ('F16 HashJoin NULL dim key in raising eq 22012',
  $q$SELECT count(*) FROM %s f JOIN (VALUES (NULL::jsonb), (NULL::jsonb)) v(k) ON jsonb_build_array((1000 / f.denom)::numeric) = v.k$q$),
 ('F16 HashJoin NULL dim key with raising WHERE 22012',
  $q$SELECT count(*) FROM %s f JOIN (VALUES (NULL::jsonb), (NULL::jsonb)) v(k) ON jsonb_build_array(f.id::numeric) = v.k WHERE 1000 / f.denom > 0$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;

-- Finding 17 (Neon 5b81cec45b #4): user-defined raising HASHES operator === in unordered_join_eq_safe must preserve P0001 parity across F2 & F1
CREATE FUNCTION eq_raise_fn(int, int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$
BEGIN
  IF $1 <> $2 THEN RAISE EXCEPTION 'eq_raise % vs %', $1, $2; END IF;
  RETURN true;
END $$;
CREATE OPERATOR === (LEFTARG = int4, RIGHTARG = int4, FUNCTION = eq_raise_fn, COMMUTATOR = ===, HASHES);
CREATE OPERATOR FAMILY my_int_hash_ops USING hash;
CREATE OPERATOR CLASS my_int_hash_cls FOR TYPE int4 USING hash FAMILY my_int_hash_ops AS
  OPERATOR 1 === (int4, int4),
  FUNCTION 1 hashint4(int4);

SET enable_nestloop = off;
SELECT c.label, c.scan, c.same, c.outcome FROM unnest(ARRAY['mem_t2', 'mem_t1', 'mem_c2', 'mem_c1']) t, (VALUES
 ('F17 user HASHES === match 1',
  $q$SELECT count(*) FROM %s f JOIN (VALUES (1), (999)) v(k) ON f.id === v.k$q$),
 ('F17 user HASHES === match none',
  $q$SELECT count(*) FROM %s f JOIN (VALUES (-999), (-998)) v(k) ON f.id === v.k$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;
RESET enable_nestloop;

-- Finding 19 (unordered_join_eq_safe): unkeyed join eq with raising aggregate/FILTER/HAVING preserves 22012 vs 22P02 parity across F2 & F1
SELECT c.label, c.scan, c.same, c.outcome FROM unnest(ARRAY['mem_t2', 'mem_t1', 'mem_c2', 'mem_c1']) t, (VALUES
 ('F19 unkeyed eq + raising targetList',
  $q$SELECT sum(f.grp::int) FROM %s f JOIN (VALUES ('[1]'::jsonb), ('[2]'::jsonb)) v(k) ON jsonb_build_array((1000 / (f.id - 2))::numeric) = v.k$q$),
 ('F19 unkeyed eq + raising FILTER',
  $q$SELECT count(*) FILTER (WHERE f.grp::int > 0) FROM %s f JOIN (VALUES ('[1]'::jsonb), ('[2]'::jsonb)) v(k) ON jsonb_build_array((1000 / (f.id - 2))::numeric) = v.k$q$),
 ('F19 unkeyed eq + raising HAVING',
  $q$SELECT f.grp, count(*) FROM %s f JOIN (VALUES ('[1]'::jsonb), ('[2]'::jsonb)) v(k) ON jsonb_build_array((1000 / (f.id - 2))::numeric) = v.k GROUP BY 1 HAVING max(f.grp)::int > 0$q$)) v(name, q),
 check_q(t || ': ' || v.name, format(v.q, t)) c;

-- Finding 18 + Neon R5 (Fix G2 fail-closed plan_may_raise & cursor fusion):
-- Limit (-1 / WITH TIES), BitmapAnd/BitmapOr, TidScan, RecursiveUnion, SampleScan,
-- CustomScan (Sift Window raising WHERE), IndexScan/IndexOnlyScan/BitmapIndexScan (custom BTORDER_PROC),
-- Append runtime partition pruning (custom HASHEXTENDED_PROC), and top-level SELECT fusion across F2 & F1 under default GUCs
CREATE TABLE fuse_t2 (
  id int PRIMARY KEY, k int NOT NULL, v float8 NOT NULL, pad text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO fuse_t2
SELECT g, ((g - 1) % 10) + 1,
  CASE WHEN g = 10000 OR ((g - 1) % 10) + 1 = 10 THEN 1e308::float8 ELSE 1.0::float8 END,
  repeat('x', 200)
FROM generate_series(1, 10000) g;

SET sift.test_create_format1 = on;
CREATE TABLE fuse_t1 (LIKE fuse_t2 INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SET sift.test_create_format1 = off;
INSERT INTO fuse_t1 SELECT * FROM fuse_t2;

CREATE TABLE fuse_c2 (LIKE fuse_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO fuse_c2 SELECT * FROM fuse_t2;
CREATE INDEX fuse_c2_col ON fuse_c2 USING sift_col (id, k, v);

CREATE TABLE fuse_c1 (LIKE fuse_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO fuse_c1 SELECT * FROM fuse_t2;
SET sift.test_create_format1 = on;
CREATE INDEX fuse_c1_col ON fuse_c1 USING sift_col (id, k, v);
SET sift.test_create_format1 = off;

-- Auxiliary sift_col table for Sift Window (non-raising k=1..10 except 0-denom in WHERE)
CREATE TABLE aux_win (
  id int PRIMARY KEY, k int NOT NULL, pad text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO aux_win SELECT g, (g - 1) % 10, repeat('w', 200) FROM generate_series(1, 5000) g;
CREATE INDEX aux_win_col ON aux_win USING sift_col (id, k);

CREATE TABLE aux_fuse (
  id int PRIMARY KEY, a int NOT NULL, b int NOT NULL, k int NOT NULL, u int NOT NULL, pad text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO aux_fuse
SELECT g, g % 100, g % 100, (g % 5) + 1,
  CASE WHEN (g * 7919) % 5000 = 4500 THEN 4499 ELSE (g * 7919) % 5000 END,
  repeat('p', 200)
FROM generate_series(1, 5000) g;
CREATE INDEX aux_fuse_a_idx ON aux_fuse (a);
CREATE INDEX aux_fuse_b_idx ON aux_fuse (b);

CREATE FUNCTION ties_lt(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT $1 < $2';
CREATE FUNCTION ties_eq(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT $1 = $2 AND (1 / 0) = 0';
CREATE FUNCTION ties_cmp(int, int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT CASE WHEN $1 < $2 THEN -1 WHEN $1 > $2 THEN 1 ELSE 0 END';
CREATE OPERATOR <<! (LEFTARG = int, RIGHTARG = int, PROCEDURE = ties_lt);
CREATE OPERATOR ===! (LEFTARG = int, RIGHTARG = int, PROCEDURE = ties_eq, COMMUTATOR = ===!);
CREATE OPERATOR FAMILY my_ties_fam USING btree;
CREATE OPERATOR CLASS my_ties_ops FOR TYPE int USING btree FAMILY my_ties_fam AS
  OPERATOR 1 <<!, OPERATOR 3 ===!, FUNCTION 1 ties_cmp(int, int);
CREATE INDEX aux_fuse_k_ties ON aux_fuse USING btree (k my_ties_ops);

-- Non-inlined plpgsql operators (=!, >=!) whose BTORDER_PROC raises only on key 4500 (never stored in aux_fuse)
CREATE FUNCTION idx_eq(int, int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1 = $2; END';
CREATE FUNCTION idx_lt(int, int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1 < $2; END';
CREATE FUNCTION idx_le(int, int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1 <= $2; END';
CREATE FUNCTION idx_ge(int, int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1 >= $2; END';
CREATE FUNCTION idx_gt(int, int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1 > $2; END';
CREATE FUNCTION idx_cmp(int, int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$
BEGIN
  IF $1 = 4500 OR $2 = 4500 THEN RAISE EXCEPTION 'idx_cmp_boom % vs %', $1, $2; END IF;
  RETURN CASE WHEN $1 < $2 THEN -1 WHEN $1 > $2 THEN 1 ELSE 0 END;
END $$;
CREATE OPERATOR <! (LEFTARG = int, RIGHTARG = int, PROCEDURE = idx_lt, RESTRICT = scalarltsel, JOIN = scalarltjoinsel);
CREATE OPERATOR <=! (LEFTARG = int, RIGHTARG = int, PROCEDURE = idx_le, RESTRICT = scalarlesel, JOIN = scalarlejoinsel);
CREATE OPERATOR =! (LEFTARG = int, RIGHTARG = int, PROCEDURE = idx_eq, RESTRICT = eqsel, JOIN = eqjoinsel);
CREATE OPERATOR >=! (LEFTARG = int, RIGHTARG = int, PROCEDURE = idx_ge, RESTRICT = scalargesel, JOIN = scalargejoinsel);
CREATE OPERATOR >! (LEFTARG = int, RIGHTARG = int, PROCEDURE = idx_gt, RESTRICT = scalargtsel, JOIN = scalargtjoinsel);
CREATE OPERATOR FAMILY idx_raise_fam USING btree;
CREATE OPERATOR CLASS idx_raise_ops FOR TYPE int USING btree FAMILY idx_raise_fam AS
  OPERATOR 1 <!, OPERATOR 2 <=!, OPERATOR 3 =!, OPERATOR 4 >=!, OPERATOR 5 >!,
  FUNCTION 1 idx_cmp(int, int);
CREATE INDEX aux_fuse_u_raise ON aux_fuse USING btree (u idx_raise_ops);

-- Hash-partitioned table with raising HASHEXTENDED_PROC for runtime partition pruning
CREATE FUNCTION pr_hash_ext(int, int8) RETURNS int8 LANGUAGE plpgsql IMMUTABLE AS $$
BEGIN
  IF $1 < 0 THEN RAISE EXCEPTION 'pr_hash_boom %', $1; END IF;
  RETURN hashint4extended($1, $2);
END $$;
CREATE OPERATOR FAMILY pr_hfam USING hash;
CREATE OPERATOR CLASS pr_int_hash FOR TYPE int USING hash FAMILY pr_hfam AS
  OPERATOR 1 = (int, int),
  FUNCTION 2 pr_hash_ext(int, int8);
CREATE TABLE part_pr (k int NOT NULL, v int NOT NULL) PARTITION BY HASH (k pr_int_hash);
CREATE TABLE part_pr_0 PARTITION OF part_pr FOR VALUES WITH (MODULUS 2, REMAINDER 0);
CREATE TABLE part_pr_1 PARTITION OF part_pr FOR VALUES WITH (MODULUS 2, REMAINDER 1);
INSERT INTO part_pr SELECT g, g FROM generate_series(1, 100) g;

CREATE FUNCTION bm_raise(x int) RETURNS int LANGUAGE plpgsql STABLE AS $$
BEGIN RETURN 1 / (x - 1); END $$;
CREATE FUNCTION tid_raise(x int) RETURNS tid LANGUAGE plpgsql STABLE AS $$
BEGIN PERFORM 1 / (x - 1); RETURN '(0,1)'::tid; END $$;

CREATE TYPE ru_u AS (x int);
CREATE FUNCTION ru_u_lt(a ru_u, b ru_u) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x < b.x';
CREATE FUNCTION ru_u_eq(a ru_u, b ru_u) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$
BEGIN IF a.x <> b.x THEN RAISE EXCEPTION 'ru_u_eq % vs %', a.x, b.x; END IF; RETURN true; END $$;
CREATE FUNCTION ru_u_cmp(a ru_u, b ru_u) RETURNS int LANGUAGE sql IMMUTABLE AS
  'SELECT CASE WHEN a.x < b.x THEN -1 WHEN a.x > b.x THEN 1 ELSE 0 END';
CREATE FUNCTION ru_u_hash(a ru_u) RETURNS int4 LANGUAGE sql IMMUTABLE AS 'SELECT 0';
CREATE OPERATOR < (LEFTARG = ru_u, RIGHTARG = ru_u, PROCEDURE = ru_u_lt);
CREATE OPERATOR = (LEFTARG = ru_u, RIGHTARG = ru_u, PROCEDURE = ru_u_eq, COMMUTATOR = =, HASHES, MERGES);
CREATE OPERATOR FAMILY ru_u_bfam USING btree;
CREATE OPERATOR CLASS ru_u_bops DEFAULT FOR TYPE ru_u USING btree FAMILY ru_u_bfam AS
  OPERATOR 1 <, OPERATOR 3 =, FUNCTION 1 ru_u_cmp(ru_u, ru_u);
CREATE OPERATOR FAMILY ru_u_hfam USING hash;
CREATE OPERATOR CLASS ru_u_hops DEFAULT FOR TYPE ru_u USING hash FAMILY ru_u_hfam AS
  OPERATOR 1 =, FUNCTION 1 ru_u_hash(ru_u);

VACUUM (FREEZE, ANALYZE) fuse_t2, fuse_t1, fuse_c2, fuse_c1, aux_win, aux_fuse, part_pr;

CREATE FUNCTION plan_has_node(q text, pat text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF l ~ pat THEN RETURN true; END IF;
  END LOOP;
  RETURN false;
END $$;

-- Direct EXECUTE q parity helper (NO jsonb_agg(to_jsonb(t)) wrapper so plan_exec_unconditional walks Append directly)
CREATE FUNCTION check_fuse_err(label text, q text)
RETURNS TABLE (name text, same bool, outcome text) LANGUAGE plpgsql AS $$
DECLARE
  pg_state text := 'ok';
  sf_state text := 'ok';
BEGIN
  BEGIN
    SET LOCAL sift.enable_agg = off;
    EXECUTE q;
  EXCEPTION WHEN OTHERS THEN
    pg_state := SQLSTATE;
  END;
  BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE q;
  EXCEPTION WHEN OTHERS THEN
    sf_state := SQLSTATE;
  END;
  name := label;
  same := (pg_state = sf_state);
  outcome := sf_state;
  RETURN NEXT;
END $$;

CREATE FUNCTION check_fuse_shared(label text, q text, min_shared int)
RETURNS TABLE (name text, same bool, outcome text, fused_ok bool) LANGUAGE plpgsql AS $$
DECLARE
  plan_txt text;
  m        text[];
  shared   int := 0;
BEGIN
  SELECT e.same, e.outcome INTO same, outcome FROM check_fuse_err(label, q) e;
  SET LOCAL sift.enable_agg = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q INTO plan_txt;
  FOR m IN SELECT regexp_matches(plan_txt, '"Aggregates Sharing Scan": (\d+)', 'g') LOOP
    IF m[1]::int > shared THEN shared := m[1]::int; END IF;
  END LOOP;
  name := label;
  fused_ok := (shared >= min_shared);
  RETURN NEXT;
END $$;

-- Verify Sift Aggregate runs under default GUCs on all 4 flavors and sibling arms produce expected plan nodes
SELECT t, pushed(format('SELECT k, sum(v) FROM %s GROUP BY k', t)) AS sift_pushed
FROM unnest(ARRAY['fuse_t2', 'fuse_t1', 'fuse_c2', 'fuse_c1']) t;

SELECT label, plan_has_node(q, pat) AS has_node
FROM (VALUES
  ('Limit', $q$SELECT 1 AS arm, k, ''::text FROM aux_fuse ORDER BY k USING <<! FETCH FIRST 1 ROW WITH TIES$q$, 'Limit'),
  ('BitmapAnd', $q$SELECT 1 AS arm, 0 AS k, count(*)::text FROM aux_fuse WHERE a = 1 AND b = bm_raise((SELECT 1 OFFSET 0))$q$, 'BitmapAnd'),
  ('BitmapOr', $q$SELECT 1 AS arm, 0 AS k, count(*)::text FROM aux_fuse WHERE a = 1 OR b = bm_raise((SELECT 1 OFFSET 0))$q$, 'BitmapOr'),
  ('TidScan', $q$SELECT 1 AS arm, 0 AS k, count(*)::text FROM aux_fuse WHERE ctid = tid_raise((SELECT 1 OFFSET 0))$q$, 'Tid Scan'),
  ('RecursiveUnion', $q$WITH RECURSIVE r(u) AS (SELECT ROW(1)::ru_u UNION SELECT ROW(2)::ru_u FROM r) SELECT 1 AS arm, 0 AS k, count(*)::text FROM r$q$, 'Recursive Union'),
  ('SampleScan', $q$SELECT 1 AS arm, 0 AS k, count(*)::text FROM aux_fuse TABLESAMPLE BERNOULLI(-1)$q$, 'Sample Scan'),
  ('SiftWindow', $q$SELECT 1 AS arm, k, (count(*) OVER (PARTITION BY k))::text FROM aux_win WHERE 1 / k > 0$q$, 'Custom Scan \(Sift Window\)'),
  ('IndexOnlyScan', $q$SELECT 1 AS arm, 0 AS k, u::text FROM aux_fuse WHERE u =! 4500$q$, 'Index Only Scan using aux_fuse_u_raise'),
  ('IndexScan', $q$SELECT 1 AS arm, 0 AS k, pad FROM aux_fuse WHERE u =! 4500$q$, 'Index Scan using aux_fuse_u_raise'),
  ('BitmapIndexScan', $q$SELECT 1 AS arm, 0 AS k, count(length(pad))::text FROM aux_fuse WHERE u >=! 4500$q$, 'Bitmap Index Scan on aux_fuse_u_raise'),
  ('AppendPartPrune', $q$SELECT 1 AS arm, 0 AS k, count(*)::text FROM part_pr WHERE k = (SELECT -1 OFFSET 0)$q$, 'Append')
) v(label, q, pat);

-- Non-vacuity control: identical 3-arm UNION ALL with safe arm 1 MUST fuse arm 0 + arm 2 (Aggregates Sharing Scan = 2)
SELECT c.*
FROM unnest(ARRAY['fuse_t2', 'fuse_t1', 'fuse_c2', 'fuse_c1']) t,
  check_fuse_shared(t || ': F18 safe sibling arm control fuses', format($q$
    SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 AND id <> 9999 GROUP BY k
    UNION ALL SELECT 1, 0, count(*)::text FROM aux_fuse WHERE a = -1
    UNION ALL SELECT 2, k, sum(v)::text FROM %s WHERE k < 10 AND id <> 9999 GROUP BY k$q$, t, t), 2) c;

-- Direct EXECUTE parity checks (F18 + R5 Findings #1-#3) across all 4 flavors under 100% default GUCs
SELECT c.*
FROM unnest(ARRAY['fuse_t2', 'fuse_t1', 'fuse_c2', 'fuse_c1']) t, (VALUES
 ('F18 LIMIT -1',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL (SELECT 1, 0, count(*)::text FROM aux_fuse LIMIT -1)
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('F18 OFFSET -1',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL (SELECT 1, 0, count(*)::text FROM aux_fuse OFFSET -1)
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('F18 WITH TIES custom op',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL (SELECT 1, k, ''::text FROM aux_fuse ORDER BY k USING <<! FETCH FIRST 1 ROW WITH TIES)
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('F18 BitmapAnd raising qual',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL SELECT 1, 0, count(*)::text FROM aux_fuse WHERE a = 1 AND b = bm_raise((SELECT 1 OFFSET 0))
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('F18 BitmapOr raising qual',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL SELECT 1, 0, count(*)::text FROM aux_fuse WHERE a = 1 OR b = bm_raise((SELECT 1 OFFSET 0))
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('F18 TidScan raising tidqual',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL SELECT 1, 0, count(*)::text FROM aux_fuse WHERE ctid = tid_raise((SELECT 1 OFFSET 0))
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('F18 RecursiveUnion custom eq',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL (WITH RECURSIVE r(u) AS (SELECT ROW(1)::ru_u UNION SELECT ROW(2)::ru_u FROM r) SELECT 1, 0, count(*)::text FROM r)
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('F18 SampleScan BERNOULLI(-1)',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL SELECT 1, 0, count(*)::text FROM aux_fuse TABLESAMPLE BERNOULLI(-1)
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('R5-1 CustomScan Sift Window raising WHERE',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL SELECT 1, k, (count(*) OVER (PARTITION BY k))::text FROM aux_win WHERE 1 / k > 0
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('R5-2 IndexOnlyScan raising BTORDER_PROC',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL SELECT 1, 0, u::text FROM aux_fuse WHERE u =! 4500
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('R5-2 IndexScan raising BTORDER_PROC',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL SELECT 1, 0, pad FROM aux_fuse WHERE u =! 4500
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('R5-2 BitmapIndexScan raising BTORDER_PROC',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL SELECT 1, 0, count(length(pad))::text FROM aux_fuse WHERE u >=! 4500
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$),
 ('R5-3 Append runtime partition pruning raising HASHEXTENDED_PROC',
  $q$SELECT 0 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 GROUP BY k
     UNION ALL SELECT 1, 0, count(*)::text FROM part_pr WHERE k = (SELECT -1 OFFSET 0)
     UNION ALL SELECT 2, k, sum(v)::text FROM %s GROUP BY k$q$)) v(name, q),
  check_fuse_err(t || ': ' || v.name, format(v.q, t, t)) c;

-- R5 Finding #4: normal top-level SELECT and EXPLAIN (ANALYZE) of raising-arm UNION ALL (raise_mask != 0) must fuse across all 4 flavors
SELECT c.*
FROM unnest(ARRAY['fuse_t2', 'fuse_t1', 'fuse_c2', 'fuse_c1']) t,
  check_fuse_shared(t || ': R5-4 raising-arm UNION ALL fuses', format($q$
    SELECT 1 AS arm, k, count(*)::text AS res FROM %s WHERE k < 10 AND id <> 9999 GROUP BY k
    UNION ALL SELECT 2, k, sum(v)::text FROM %s WHERE k < 10 AND id <> 9999 GROUP BY k$q$, t, t), 2) c;

-- Direct top-level simple-query SELECTs (not wrapped in EXPLAIN or PL/pgSQL EXECUTE)
SELECT 1 AS arm, k, count(*)::text AS res FROM fuse_t2 WHERE k < 10 AND id <> 9999 GROUP BY k
UNION ALL SELECT 2, k, sum(v)::text FROM fuse_t2 WHERE k < 10 AND id <> 9999 GROUP BY k ORDER BY 1, 2;
SELECT 1 AS arm, k, count(*)::text AS res FROM fuse_c2 WHERE k < 10 AND id <> 9999 GROUP BY k
UNION ALL SELECT 2, k, sum(v)::text FROM fuse_c2 WHERE k < 10 AND id <> 9999 GROUP BY k ORDER BY 1, 2;

-- Finding 20 (probe_raises_unsafe): keyed raising join probe alongside post-join raising targetList/FILTER/GROUP BY or raising join filter
CREATE TABLE dim_probe (id int PRIMARY KEY, val int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_probe SELECT g, 5 FROM generate_series(981, 1000) g;

CREATE TABLE dim_probe2 (k1 int NOT NULL, k2 int NOT NULL, PRIMARY KEY (k1, k2)) WITH (autovacuum_enabled = false);
INSERT INTO dim_probe2 SELECT 1, g FROM generate_series(981, 1000) g UNION ALL SELECT g, 1 FROM generate_series(981, 1000) g;

CREATE TABLE probe_t2 (
  id int PRIMARY KEY, k1 int, denom int NOT NULL, f8 float8 NOT NULL, txt text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO probe_t2
SELECT g, CASE WHEN g = 3 THEN NULL ELSE 1 END,
  CASE WHEN g = 3 THEN 0 ELSE 1 END,
  CASE WHEN g IN (1, 2) THEN 1e308::float8 ELSE 1.0::float8 END,
  CASE WHEN g IN (1, 2) THEN 'bad' ELSE '1' END
FROM generate_series(1, 200) g;

SET sift.test_create_format1 = on;
CREATE TABLE probe_t1 (LIKE probe_t2 INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SET sift.test_create_format1 = off;
INSERT INTO probe_t1 SELECT * FROM probe_t2;

CREATE TABLE probe_c2 (LIKE probe_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO probe_c2 SELECT * FROM probe_t2;
CREATE INDEX probe_c2_col ON probe_c2 USING sift_col (id, k1, denom, f8, txt);

CREATE TABLE probe_c1 (LIKE probe_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO probe_c1 SELECT * FROM probe_t2;
SET sift.test_create_format1 = on;
CREATE INDEX probe_c1_col ON probe_c1 USING sift_col (id, k1, denom, f8, txt);
SET sift.test_create_format1 = off;

VACUUM (FREEZE, ANALYZE) dim_probe, dim_probe2, probe_t2, probe_t1, probe_c2, probe_c1;

SELECT c.label, c.scan, c.same, c.outcome
FROM unnest(ARRAY['probe_t2', 'probe_t1', 'probe_c2', 'probe_c1']) t, (VALUES
 ('F20 keyed probe + sum(txt::int) 22P02',
  $q$SELECT sum(f.txt::int) FROM %s f JOIN dim_probe d ON d.id = (1000 / f.denom)$q$),
 ('F20 keyed probe + sum(f8) 22003',
  $q$SELECT sum(f.f8) FROM %s f JOIN dim_probe d ON d.id = (1000 / f.denom)$q$),
 ('F20 keyed probe + FILTER(txt::int) 22P02',
  $q$SELECT count(*) FILTER (WHERE f.txt::int > 0) FROM %s f JOIN dim_probe d ON d.id = (1000 / f.denom)$q$),
 ('F20 keyed probe + GROUP BY txt::int 22P02',
  $q$SELECT f.txt::int, count(*) FROM %s f JOIN dim_probe d ON d.id = (1000 / f.denom) GROUP BY 1$q$),
 ('F20 keyed probe + raising ON filter 22P02',
  $q$SELECT count(*) FROM %s f JOIN dim_probe d ON d.id = (1000 / f.denom) AND d.val < f.txt::int$q$)) v(name, q),
  check_q(t || ': ' || v.name, format(v.q, t)) c;

-- Finding 21 (probe_raises_unsafe): raising WHERE alongside raising probe, >= 2 raising probe keys, and non-first raising probe key
SELECT c.label, c.scan, c.same, c.outcome
FROM unnest(ARRAY['probe_t2', 'probe_t1', 'probe_c2', 'probe_c1']) t, (VALUES
 ('F21 keyed probe + raising WHERE 22P02',
  $q$SELECT count(*) FROM %s f JOIN dim_probe d ON d.id = (1000 / f.denom) WHERE f.txt::int > 0$q$),
 ('F21 >=2 raising probe keys 22P02',
  $q$SELECT count(*) FROM %s f JOIN dim_probe2 d ON d.k1 = (1000 / f.denom) AND d.k2 = f.txt::int$q$),
 ('F21 non-first raising probe key OK',
  $q$SELECT count(*) FROM %s f JOIN dim_probe2 d ON d.k1 = f.k1 AND d.k2 = (1000 / f.denom)$q$)) v(name, q),
  check_q(t || ': ' || v.name, format(v.q, t)) c;

-- Finding 22 (Track 4C-2 keys_covers_outer_filters): raising EC join equality must not use keyed_dim,
-- while non-raising EC join equality retains the fast keyed_dim Sift plan (4 flavors, default GUCs)
CREATE TABLE ent_ec (id int PRIMARY KEY, kind text NOT NULL, tier int NOT NULL);
INSERT INTO ent_ec SELECT g, CASE WHEN g % 2 = 0 THEN 'a' ELSE 'b' END, g FROM generate_series(1, 20) g;

CREATE TABLE lm_ec (id int PRIMARY KEY, kind text NOT NULL, cat text NOT NULL, mapped text NOT NULL);
INSERT INTO lm_ec VALUES (1, 'a', 'raw_a', 'cat_a'), (2, 'b', 'raw_b', 'cat_b');
INSERT INTO lm_ec SELECT 10 + g, CASE WHEN g % 2 = 0 THEN 'a' ELSE 'b' END, 'pad_' || g, 'p' || (g % 50) FROM generate_series(1, 15000) g;
CREATE UNIQUE INDEX lm_ec_uniq ON lm_ec (kind, cat);

CREATE TABLE o_ec_nonnull (id int, k int NOT NULL, v int NOT NULL, w int NOT NULL);
INSERT INTO o_ec_nonnull VALUES (999999, 1, 0, 1);
INSERT INTO o_ec_nonnull SELECT 900000 + g, 1, 0, 1 FROM generate_series(1, 500) g;
CREATE TABLE o_ec_null (id int, k int NOT NULL, v int NOT NULL, w int NOT NULL);
INSERT INTO o_ec_null SELECT NULL::int, 1, 0, 1 FROM generate_series(1, 500) g;

CREATE TABLE ec_t2 (id int PRIMARY KEY, entity_id int NOT NULL, o_id int NOT NULL, k int NOT NULL, doc jsonb NOT NULL, tags jsonb NOT NULL)
  USING sift_table WITH (autovacuum_enabled = false);
DO $$ BEGIN PERFORM sift.table_set_option('ec_t2', 'paths', 'doc.* float8, tags[] astext'); END $$;
INSERT INTO ec_t2 SELECT g, 1 + (g % 20), 1 + (g % 5000), 1 + (g % 5), '{"m1": 5.0}'::jsonb, '["raw_a"]'::jsonb FROM generate_series(1, 20000) g;
INSERT INTO ec_t2 VALUES (99998, 2, 1, 1, '{"m1": 5.0}'::jsonb, '"not_an_array"'::jsonb);
DO $$ BEGIN PERFORM sift.table_maintain('ec_t2'); END $$;

SET sift.test_create_format1 = on;
CREATE TABLE ec_t1 (LIKE ec_t2 INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SET sift.test_create_format1 = off;
INSERT INTO ec_t1 SELECT * FROM ec_t2;

CREATE TABLE ec_c2 (LIKE ec_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO ec_c2 SELECT * FROM ec_t2;
CREATE INDEX ec_c2_col ON ec_c2 USING sift_col (id, entity_id, o_id, k, doc, tags) WITH (paths = 'doc.* float8, tags[] astext');

CREATE TABLE ec_c1 (LIKE ec_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO ec_c1 SELECT * FROM ec_t2;
SET sift.test_create_format1 = on;
CREATE INDEX ec_c1_col ON ec_c1 USING sift_col (id, entity_id, o_id, k, doc, tags) WITH (paths = 'doc.* float8, tags[] astext');
SET sift.test_create_format1 = off;

VACUUM (FREEZE, ANALYZE) ent_ec, lm_ec, o_ec_nonnull, o_ec_null, ec_t2, ec_t1, ec_c2, ec_c1;

CREATE FUNCTION has_keyed_sift_agg(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb; n int;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
  SELECT count(*) INTO n FROM jsonb_path_query(j, 'lax $.**."Custom Plan Provider"') p
  WHERE p #>> '{}' = 'Sift Aggregate';
  RETURN n >= 2;
END $$;

SELECT t || ': ' || v.name AS label,
  runq(format(v.q, t, v.otbl), true) = runq(format(v.q, t, v.otbl), false) AS same,
  runq(format(v.q, t, v.otbl), true) AS outcome,
  CASE WHEN v.want_keyed AND t IN ('ec_t2', 'ec_c2') THEN has_keyed_sift_agg(format(v.q, t, v.otbl)) ELSE true END AS plan_ok
FROM unnest(ARRAY['ec_t2', 'ec_t1', 'ec_c2', 'ec_c1']) t, (VALUES
 ('F22 raising EC nonnull', 'o_ec_nonnull', false,
  $q$SELECT o.id, o.v, count(*) FROM %s f JOIN ent_ec e ON e.id = f.entity_id JOIN %s o ON o.k = f.k AND o.id = f.o_id + 1
     CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
     WHERE e.tier <= 5 AND o.v = 0 AND o.w = 1 AND f.o_id >= 1 AND f.o_id <= 100000
       AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_ec lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
     GROUP BY o.id, o.v$q$),
 ('F22 raising EC all-null', 'o_ec_null', false,
  $q$SELECT o.id, o.v, count(*) FROM %s f JOIN ent_ec e ON e.id = f.entity_id JOIN %s o ON o.k = f.k AND o.id = f.o_id + 1
     CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
     WHERE e.tier <= 5 AND o.v = 0 AND o.w = 1 AND f.o_id >= 1 AND f.o_id <= 100000
       AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_ec lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
     GROUP BY o.id, o.v$q$),
 ('F22 non-raising +0 nonnull', 'o_ec_nonnull', true,
  $q$SELECT o.id, o.v, count(*) FROM %s f JOIN ent_ec e ON e.id = f.entity_id JOIN %s o ON o.id = f.o_id + 0
     CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
     WHERE e.tier <= 5 AND o.v = 0 AND o.w = 1
       AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_ec lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
     GROUP BY o.id, o.v$q$),
 ('F22 non-raising +0 all-null', 'o_ec_null', true,
  $q$SELECT o.id, o.v, count(*) FROM %s f JOIN ent_ec e ON e.id = f.entity_id JOIN %s o ON o.id = f.o_id + 0
     CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
     WHERE e.tier <= 5 AND o.v = 0 AND o.w = 1
       AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_ec lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
     GROUP BY o.id, o.v$q$),
 ('F22 control non-raising =', 'o_ec_nonnull', true,
  $q$SELECT o.id, o.v, count(*) FROM %s f JOIN ent_ec e ON e.id = f.entity_id JOIN %s o ON o.id = f.o_id
     CROSS JOIN LATERAL jsonb_each_text(f.doc) d(key, value)
     WHERE e.tier <= 5 AND o.v = 0 AND o.w = 1
       AND EXISTS (SELECT 1 FROM jsonb_array_elements_text(f.tags) t(tag) LEFT JOIN LATERAL (SELECT lm.mapped FROM lm_ec lm WHERE lm.kind = e.kind AND lm.cat = t.tag LIMIT 1) rm ON true WHERE COALESCE(rm.mapped, t.tag) = 'cat_a')
     GROUP BY o.id, o.v$q$)) v(name, otbl, want_keyed, q);

-- Finding 22 (sift_agg_join_probe_key_first): IS NOT DISTINCT FROM raising probe[0] + 2nd key, expression index (k2 + 0), indexed ON ANY(ARRAY[...]), and unindexed 1-row NestLoop order_qual_clauses
CREATE TABLE dim_probe_expr (k1 int NOT NULL, k2 int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_probe_expr SELECT 1, g FROM generate_series(981, 5980) g;
CREATE UNIQUE INDEX dim_probe_expr_u ON dim_probe_expr ((k2 + 0));

CREATE TABLE dim_probe_any (id int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_probe_any SELECT g, g FROM generate_series(981, 5980) g;
CREATE INDEX dim_probe_any_val ON dim_probe_any (val);

CREATE TABLE dim_probe_one (id int NOT NULL, k2 int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_probe_one VALUES (99999, 99999);
VACUUM (FREEZE, ANALYZE) dim_probe_expr, dim_probe_any, dim_probe_one;

SET sift.agg_force = on;
SELECT t || ': ' || v.name AS label,
  pushed(format(v.q, t)) AS scan,
  runq(format(v.q, t), true) = runq(format(v.q, t), false) AS same,
  left(runq(format(v.q, t), true), 80) AS outcome
FROM unnest(ARRAY['probe_t2', 'probe_t1', 'probe_c2', 'probe_c1']) t, (VALUES
 ('F22 IS NOT DISTINCT FROM probe[0] + 2nd key',
  $q$SELECT count(*) FROM %s f JOIN dim_probe2 d ON d.k1 IS NOT DISTINCT FROM (1000 / f.denom) AND d.k2 = f.k1$q$),
 ('F22 expression index (k2 + 0) bypasses raising key',
  $q$SELECT count(*) FROM %s f JOIN dim_probe_expr d ON d.k1 = (1000 / f.denom) AND (d.k2 + 0) = f.k1 WHERE f.id = 3$q$),
 ('F22 indexed non-raising ON ANY(ARRAY) bypasses raising key',
  $q$SELECT count(*) FROM %s f JOIN dim_probe_any d ON d.id = (1000 / f.denom) AND d.val = ANY(ARRAY[f.k1]) WHERE f.id <= 5$q$),
 ('F22 unindexed 1-row dim NestLoop order_qual_clauses',
  $q$SELECT count(*) FROM %s f JOIN dim_probe_one d ON d.id = (1000 / f.denom) AND d.k2 = f.k1 WHERE f.id <= 5$q$)) v(name, q);
RESET sift.agg_force;

-- strip_covered_arms_mutator: Param placeholder prevents false safety on covered-arm post-join expressions (4 flavors, default GUCs)
SELECT t || ': ' || v.name AS label,
  runs_in_scan(format(v.q, t)) AS scan,
  runq(format(v.q, t), true) = runq(format(v.q, t), false) AS same,
  runq(format(v.q, t), true) AS outcome
FROM unnest(ARRAY['probe_t2', 'probe_t1', 'probe_c2', 'probe_c1']) t, (VALUES
 ('F23 min(1/u.x) 22012',
  $q$SELECT min(1 / u.x) FROM %s f CROSS JOIN LATERAL (SELECT f.id - 4 AS x UNION SELECT f.txt::int AS x) u WHERE f.id >= 4$q$),
 ('F23 min(split_part(..., u.x)) 22023',
  $q$SELECT min(split_part(f.txt, ',', u.x)) FROM %s f CROSS JOIN LATERAL (SELECT f.id - 4 AS x UNION SELECT 100 / f.denom AS x) u WHERE f.id >= 4$q$),
 ('F23 min(date_trunc(u.x, ...)) 22023',
  $q$SELECT min(date_trunc(u.x, TIMESTAMP '2025-01-01')) FROM %s f CROSS JOIN LATERAL (SELECT CASE WHEN f.id = 4 THEN 'bad' ELSE 'day' END AS x UNION SELECT (100 / f.denom)::text AS x) u WHERE f.id >= 4$q$)) v(name, q);

SET client_min_messages = warning;
DROP SCHEMA neon_fixes CASCADE;
RESET ALL;
