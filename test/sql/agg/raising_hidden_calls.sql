-- Calls PostgreSQL makes where a rewrite or an early run of the aggregate scan may not: sift.max_score through a parent table, a constant that raises in a LATERAL a rewrite drops,
-- the comparison of a composite of a user's inside an array or a composite, IS JSON, arrays of arrays a sub-select accumulates, a materialized view of no data, volatile calls in
-- sub-selects and CTEs, the hashes of a hashed NOT IN, equalities derived inside sub-selects, and the hash and merge support of a user's operator: the scan answers as PostgreSQL does
-- requires: build col
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
CREATE SCHEMA runhidden;
SET search_path = runhidden, public;
\ir test/common/sql/agg/base.sql
CREATE FUNCTION check_plan(name text, q text) RETURNS TABLE (label text, same bool, outcome text) LANGUAGE sql AS $$
  SELECT name, runq(q, true) = runq(q, false), left(runq(q, false), 70)
$$;
-- fact tables of Format 2.0 and 1, sift_table and heap with a sift_col index; f.id + f.v < 0 keeps no row
CREATE TABLE fs (id int, dim_id int, v int) USING sift_table;
CREATE TABLE fs_c (LIKE fs);
SET sift.test_create_format1 = on;
CREATE TABLE fs1 (LIKE fs) USING sift_table;
CREATE TABLE fs_c1 (LIKE fs);
RESET sift.test_create_format1;
DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['', '_c', '1', '_c1'] LOOP
    EXECUTE format('INSERT INTO fs%s SELECT i, 1 + i %% 40, i %% 7 + 2 FROM generate_series(1, 20000) i', t);
    IF t LIKE '_c%' THEN
      PERFORM set_config('sift.test_create_format1', (t = '_c1')::text, true);
      EXECUTE format('CREATE INDEX ON fs%s USING sift_col (id, dim_id, v)', t);
      PERFORM set_config('sift.test_create_format1', 'off', true);
    END IF;
  END LOOP;
END $$;
CREATE TABLE dims_e (id int PRIMARY KEY, kind text);
INSERT INTO dims_e SELECT g, 'k' || g % 3 FROM generate_series(1, 2000) g;
CREATE TABLE dims_bad (id int, d int);
INSERT INTO dims_bad VALUES (1, 0);
VACUUM (FREEZE, ANALYZE) fs, fs_c, fs1, fs_c1, dims_e, dims_bad;

-- sift.max_score of a partitioned or inheritance parent: PostgreSQL refuses it there when it plans the statement, which a call of a function or an unused LATERAL plans
CREATE TABLE part_ok (id int, body text) PARTITION BY RANGE (id);
CREATE TABLE part_ok_a PARTITION OF part_ok FOR VALUES FROM (1) TO (1000);
CREATE TABLE inh_ok (id int, body text);
CREATE TABLE inh_ok_b () INHERITS (inh_ok);
INSERT INTO part_ok SELECT g, CASE WHEN g % 2 = 0 THEN 'word ' ELSE 'other ' END || g FROM generate_series(1, 200) g;
INSERT INTO inh_ok SELECT * FROM part_ok_a;
CREATE INDEX ON part_ok_a USING sift (body);
CREATE INDEX ON inh_ok USING sift (body);
CREATE INDEX ON inh_ok_b USING sift (body);
VACUUM (FREEZE, ANALYZE) part_ok_a, inh_ok, inh_ok_b;
CREATE FUNCTION max_part(x int) RETURNS float4 LANGUAGE sql STABLE AS $f$ SELECT sift.max_score(d.ctid) FROM part_ok d WHERE d.body @@> 'word' AND x > 0 LIMIT 1 $f$;
CREATE FUNCTION max_inh(x int) RETURNS float4 LANGUAGE sql STABLE AS $f$ SELECT sift.max_score(d.ctid) FROM inh_ok d WHERE d.body @@> 'word' AND x > 0 LIMIT 1 $f$;
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, unnest(ARRAY['part', 'inh']) p, (VALUES
 ('max_score of %2$s_ok in a function, NOT IN', 'SELECT count(*) FROM %1$s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_e d WHERE max_%2$s(d.id) > 0)'),
 ('max_score of %2$s_ok, unused LATERAL', $q$SELECT count(*) FROM %1$s f LEFT JOIN LATERAL (SELECT d.id FROM %2$s_ok d WHERE d.body @@> 'word' AND d.id = f.dim_id
   ORDER BY sift.max_score(d.ctid) LIMIT 1) s ON true$q$)) v(name, q),
 check_plan(t || ': ' || format(v.name, t, p), format(v.q, t, p)) c;

-- A constant call PostgreSQL computes when it plans the statement raises there, unless a rewrite dropped the LATERAL it is in first
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('division by zero in an unused LATERAL', 'SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND 1 / 0 = 0 LIMIT 1) s ON true'),
 ('overflow in the ON of an unused LATERAL', 'SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id LIMIT 1) s ON 2147483647 + 1 > 0')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- An array or a composite of a composite whose comparison of a user's raises: the comparison of the array or the record calls it
CREATE TYPE tricky2 AS (x int);
CREATE FUNCTION tricky2_lt(a tricky2, b tricky2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x < b.x';
CREATE FUNCTION tricky2_le(a tricky2, b tricky2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x <= b.x';
CREATE FUNCTION tricky2_eq(a tricky2, b tricky2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x = b.x';
CREATE FUNCTION tricky2_ge(a tricky2, b tricky2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x >= b.x';
CREATE FUNCTION tricky2_gt(a tricky2, b tricky2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x > b.x';
CREATE FUNCTION tricky2_cmp(a tricky2, b tricky2) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'tricky2_cmp'; END $f$;
CREATE OPERATOR < (LEFTARG = tricky2, RIGHTARG = tricky2, FUNCTION = tricky2_lt);
CREATE OPERATOR <= (LEFTARG = tricky2, RIGHTARG = tricky2, FUNCTION = tricky2_le);
CREATE OPERATOR = (LEFTARG = tricky2, RIGHTARG = tricky2, FUNCTION = tricky2_eq);
CREATE OPERATOR >= (LEFTARG = tricky2, RIGHTARG = tricky2, FUNCTION = tricky2_ge);
CREATE OPERATOR > (LEFTARG = tricky2, RIGHTARG = tricky2, FUNCTION = tricky2_gt);
CREATE OPERATOR CLASS tricky2_ops DEFAULT FOR TYPE tricky2 USING btree AS
  OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 tricky2_cmp(tricky2, tricky2);
CREATE TYPE outer_box AS (t tricky2);
CREATE TABLE dims_tk (id int PRIMARY KEY, a1 tricky2[], a2 tricky2[], o1 outer_box, o2 outer_box);
INSERT INTO dims_tk SELECT g, ARRAY[ROW(g)::tricky2], ARRAY[ROW(g + 1)::tricky2], ROW(ROW(g)::tricky2)::outer_box, ROW(ROW(g + 1)::tricky2)::outer_box FROM generate_series(1, 200) g;
VACUUM (FREEZE, ANALYZE) dims_tk (id);
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, unnest(ARRAY['(d.id, d.a1) < (d.id, d.a2)', '(d.id, d.o1) < (d.id, d.o2)', 'GREATEST(d.a1, d.a2) IS NOT NULL',
  'GREATEST(d.o1, d.o2) IS NOT NULL', 'd.a1 < d.a2', 'd.o1 < d.o2']) e,
 check_plan(t || ': ' || e || ', NOT IN', format('SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_tk d WHERE %s)', t, e)) c;

-- IS JSON of a bytea checks its encoding
CREATE TABLE dims_raw (id int PRIMARY KEY, raw_bytes bytea, raw_text text);
INSERT INTO dims_raw VALUES (1, E'\\xff', '{'), (2, '{}', '{}');
VACUUM (FREEZE, ANALYZE) dims_raw;
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('IS JSON of a bytea, LEFT JOIN', 'SELECT d.id, count(*) FROM %s f LEFT JOIN dims_raw d ON d.id = f.dim_id AND d.raw_bytes IS JSON WHERE f.id + f.v < 0 GROUP BY 1'),
 ('IS JSON of a bytea, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_raw d WHERE d.raw_bytes IS JSON)'),
 ('IS JSON of a text, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_raw d WHERE d.raw_text IS JSON)')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- ARRAY of a sub-select of arrays accumulates arrays of arrays, which raises on arrays of other dimensions
CREATE TABLE dims_arr2 (a int[]);
INSERT INTO dims_arr2 VALUES (ARRAY[1]), (ARRAY[1, 2]);
VACUUM (FREEZE, ANALYZE) dims_arr2;
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('init plan of an ARRAY of arrays', 'SELECT count(*) FROM %s f WHERE f.v = 999 AND f.dim_id = cardinality(ARRAY(SELECT a FROM dims_arr2))'),
 ('ARRAY of arrays in an unused LATERAL', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id
   AND (ARRAY(SELECT a FROM dims_arr2)) IS NOT NULL LIMIT 1) s ON true$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- A materialized view of no data raises when it is scanned
CREATE MATERIALIZED VIEW mv_empty AS SELECT id, kind FROM dims_e WITH NO DATA;
CREATE FUNCTION mv_ids(x int) RETURNS int LANGUAGE sql STABLE AS $f$ SELECT count(*)::int FROM mv_empty WHERE id = x $f$;
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('unpopulated view in an unused LATERAL', 'SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM mv_empty m WHERE m.id = f.dim_id LIMIT 1) s ON true'),
 ('unpopulated view in a function, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_e d WHERE mv_ids(d.id) = 0)')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- Volatile calls in a sub-select, a CTE or a dimension run when PostgreSQL runs those: they raise or have an effect there
CREATE FUNCTION vol_sql_wrap(x int) RETURNS int LANGUAGE sql VOLATILE AS 'SELECT random(10, x)';
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, unnest(ARRAY['random(10, b.d)', 'num_nulls(setseed(2.0))', 'length(lo_get(999999))',
  'cardinality(array_sample(ARRAY[1, 2], -1))', $e$length(pg_read_file('/nonexistent/sift'))$e$, $e$(pg_stat_file('/nonexistent/sift')).size::int$e$, 'vol_sql_wrap(b.d)']) e, (VALUES
 ('init plan', 'SELECT count(*) FROM %1$s f WHERE f.v = 999 AND f.dim_id < (SELECT max(%2$s) FROM dims_bad b)'),
 ('init plan of a CTE', 'WITH bad AS MATERIALIZED (SELECT %2$s AS id FROM dims_bad b) SELECT count(*) FROM %1$s f WHERE f.v = 999 AND f.dim_id < (SELECT max(id) FROM bad)'),
 ('NOT IN', 'SELECT count(*) FROM %1$s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT %2$s FROM dims_bad b)'),
 ('NOT IN of a CTE', 'WITH bad AS MATERIALIZED (SELECT %2$s AS id FROM dims_bad b) SELECT count(*) FROM %1$s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM bad)'),
 ('LEFT JOIN of a sub-select', 'SELECT count(*) FROM %1$s f LEFT JOIN (SELECT %2$s AS id FROM dims_bad b OFFSET 0) bad ON bad.id = f.dim_id WHERE f.id + f.v < 0'),
 ('LEFT JOIN of a CTE', 'WITH bad AS MATERIALIZED (SELECT %2$s AS id FROM dims_bad b) SELECT count(*) FROM %1$s f LEFT JOIN bad ON bad.id = f.dim_id WHERE f.id + f.v < 0'),
 ('unused LATERAL', 'SELECT count(*) FROM %1$s f LEFT JOIN LATERAL (SELECT b.id FROM dims_bad b WHERE b.id = f.dim_id AND %2$s > 0 LIMIT 1) s ON true'),
 ('unused LATERAL of a CTE', $q$WITH bad AS MATERIALIZED (SELECT id, %2$s AS x FROM dims_bad b)
   SELECT count(*) FROM %1$s f LEFT JOIN LATERAL (SELECT id FROM bad WHERE id = f.dim_id LIMIT 1) s ON true$q$)) v(name, q),
 check_plan(t || ': ' || v.name || ' of ' || e, format(v.q, t, e)) c;
-- a volatile projection of the fact table runs on its rows alike
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t,
 check_plan(t || ': random() of the fact rows', format('SELECT count(*) FROM %s f WHERE f.id + f.v + (random() * 0)::int < 0', t)) c;

-- A hashed NOT IN hashes the outer value by the hash of its type in the family of the operator, and the rows of the sub-select by theirs
CREATE FUNCTION raise_hash4(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'raise_hash4'; END $f$;
CREATE FUNCTION eq_48h(a int4, b int8) RETURNS bool LANGUAGE sql IMMUTABLE STRICT AS 'SELECT a = b';
CREATE OPERATOR =#= (LEFTARG = int4, RIGHTARG = int8, FUNCTION = eq_48h, HASHES);
CREATE OPERATOR FAMILY h48 USING hash;
ALTER OPERATOR FAMILY h48 USING hash ADD OPERATOR 1 =#= (int4, int8), OPERATOR 1 = (int4, int4), OPERATOR 1 = (int8, int8),
  FUNCTION 1 (int4, int4) raise_hash4(int4), FUNCTION 1 (int8, int8) hashint8(int8);
CREATE TABLE d_i8 (id int, k int8);
INSERT INTO d_i8 SELECT g, g FROM generate_series(1, 3) g;
VACUUM (FREEZE, ANALYZE) d_i8;
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('hashed NOT IN of a raising outer hash', 'SELECT count(*) FROM %s f WHERE NOT (f.dim_id =#= ANY (SELECT k FROM d_i8))'),
 ('hashed NOT IN in a LEFT JOIN sub-select', $q$SELECT count(*) FROM %s f LEFT JOIN (SELECT id FROM dims_e d WHERE NOT (d.id =#= ANY (SELECT k FROM d_i8)) OFFSET 0) s
   ON s.id = f.dim_id WHERE f.id + f.v < 0$q$),
 ('hashed NOT IN in a Top-N CASE', $q$SELECT f.id, CASE WHEN f.id = 20000 THEN NOT (f.dim_id =#= ANY (SELECT k FROM d_i8)) END AS q FROM %s f ORDER BY f.id LIMIT 3$q$),
 ('hashed NOT IN in a CTE, LEFT JOIN', $q$WITH bad AS MATERIALIZED (SELECT id FROM dims_e d WHERE NOT (d.id =#= ANY (SELECT k FROM d_i8)))
   SELECT count(*) FROM %s f LEFT JOIN bad ON bad.id = f.dim_id WHERE f.id + f.v < 0$q$),
 ('hashed NOT IN in a CTE, unused LATERAL', $q$WITH bad AS MATERIALIZED (SELECT id FROM dims_e d WHERE NOT (d.id =#= ANY (SELECT k FROM d_i8)))
   SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM bad WHERE id = f.dim_id LIMIT 1) s ON true$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- An equality PostgreSQL derives from a family of a user's within a sub-select, a CTE, a NOT IN or an init plan: the comparison of the two types the conditions do not name raises
CREATE FUNCTION eq_42(a int4, b int2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a = b OFFSET 0';
CREATE FUNCTION eq_82(a int8, b int2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a = b OFFSET 0';
CREATE FUNCTION eq_48(a int4, b int8) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'boom_ab'; END $f$;
CREATE FUNCTION cmp_48(a int4, b int8) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'boom_ab'; END $f$;
CREATE OPERATOR === (LEFTARG = int4, RIGHTARG = int2, FUNCTION = eq_42, MERGES);
CREATE OPERATOR === (LEFTARG = int8, RIGHTARG = int2, FUNCTION = eq_82, MERGES);
CREATE OPERATOR === (LEFTARG = int4, RIGHTARG = int8, FUNCTION = eq_48, MERGES);
CREATE OPERATOR FAMILY my_opf USING btree;
ALTER OPERATOR FAMILY my_opf USING btree ADD
  OPERATOR 3 === (int4, int2), OPERATOR 3 === (int8, int2), OPERATOR 3 === (int4, int8),
  FUNCTION 1 (int4, int2) btint42cmp(int4, int2), FUNCTION 1 (int8, int2) btint82cmp(int8, int2), FUNCTION 1 (int4, int8) cmp_48(int4, int8);
DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['int2', 'int4', 'int8'] LOOP
    EXECUTE format('ALTER OPERATOR FAMILY my_opf USING btree ADD OPERATOR 1 < (%1$s, %1$s), OPERATOR 2 <= (%1$s, %1$s), OPERATOR 3 = (%1$s, %1$s),
      OPERATOR 4 >= (%1$s, %1$s), OPERATOR 5 > (%1$s, %1$s), FUNCTION 1 (%1$s, %1$s) bt%1$scmp(%1$s, %1$s)', t);
  END LOOP;
END $$;
CREATE TABLE dm_c (id int, k int2);
CREATE TABLE dm_a (k int4);
CREATE TABLE dm_b (k int8);
INSERT INTO dm_c SELECT g, g % 100 FROM generate_series(1, 5000) g;
INSERT INTO dm_a SELECT g FROM generate_series(1, 3) g;
INSERT INTO dm_b SELECT g FROM generate_series(1, 3) g;
VACUUM (FREEZE, ANALYZE) dm_c, dm_a, dm_b;
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('derived equality, LEFT JOIN', $q$SELECT c.k, count(*) FROM %s f LEFT JOIN (dm_a a JOIN dm_b b ON true JOIN dm_c c ON a.k === c.k AND b.k === c.k) ON c.id = f.dim_id
   WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('derived equality, LEFT JOIN sub-select', $q$SELECT count(*) FROM %s f LEFT JOIN (SELECT c.id FROM dm_a a JOIN dm_b b ON true JOIN dm_c c ON a.k === c.k AND b.k === c.k
   OFFSET 0) s ON s.id = f.dim_id WHERE f.id + f.v < 0$q$),
 ('derived equality, CTE', $q$WITH s AS MATERIALIZED (SELECT c.id FROM dm_a a JOIN dm_b b ON true JOIN dm_c c ON a.k === c.k AND b.k === c.k)
   SELECT count(*) FROM %s f LEFT JOIN s ON s.id = f.dim_id WHERE f.id + f.v < 0$q$),
 ('derived equality, NOT IN', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT c.id FROM dm_a a JOIN dm_b b ON true
   JOIN dm_c c ON a.k === c.k AND b.k === c.k)$q$),
 ('derived equality, init plan', $q$SELECT count(*) FROM %s f WHERE f.v = 999 AND f.dim_id < (SELECT max(c.id) FROM dm_a a JOIN dm_b b ON true
   JOIN dm_c c ON a.k === c.k AND b.k === c.k)$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- The hash functions of a user's operator a hash join calls, and the comparison a merge join calls, though the operator's own function is a builtin
CREATE FUNCTION raise_hash8(int8) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'raise_hash8'; END $f$;
CREATE FUNCTION raise_cmp8(int8, int8) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'raise_cmp8'; END $f$;
CREATE OPERATOR ===# (LEFTARG = int8, RIGHTARG = int8, FUNCTION = int8eq, HASHES);
CREATE OPERATOR FAMILY h8 USING hash;
ALTER OPERATOR FAMILY h8 USING hash ADD OPERATOR 1 ===# (int8, int8), FUNCTION 1 (int8, int8) raise_hash8(int8);
CREATE OPERATOR ==@ (LEFTARG = int8, RIGHTARG = int8, FUNCTION = int8eq, MERGES);
CREATE OPERATOR <@@ (LEFTARG = int8, RIGHTARG = int8, FUNCTION = int8lt);
CREATE OPERATOR FAMILY m8 USING btree;
ALTER OPERATOR FAMILY m8 USING btree ADD OPERATOR 1 <@@ (int8, int8), OPERATOR 3 ==@ (int8, int8), FUNCTION 1 (int8, int8) raise_cmp8(int8, int8);
CREATE TABLE da (id int, k int8);
CREATE TABLE db (id int, k int8);
CREATE TABLE dc (id int, k int8);
INSERT INTO da SELECT g, g FROM generate_series(1, 2000) g;
INSERT INTO db SELECT g, g FROM generate_series(1, 2000) g;
INSERT INTO dc SELECT g, g FROM generate_series(1, 2000) g;
VACUUM (FREEZE, ANALYZE) da, db, dc;
SELECT c.label, c.same, regexp_replace(c.outcome, 'for operator \d+', 'for an operator') AS outcome FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('hash join of a raising hash', 'SELECT count(*) FROM %s f LEFT JOIN (da a JOIN db b ON a.k ===# b.k) ON a.id = f.dim_id WHERE f.id + f.v < 0'),
 ('left hash join of a raising hash, sub-select', $q$SELECT count(*) FROM %s f LEFT JOIN (SELECT a.id, a.k FROM da a LEFT JOIN db b ON a.k ===# b.k OFFSET 0) s
   ON s.id = f.dim_id WHERE f.id + f.v < 0$q$),
 ('derived hash join of a raising hash', 'SELECT count(*) FROM %s f LEFT JOIN (da a JOIN db b ON a.k ===# b.k JOIN dc c ON b.k ===# c.k) ON a.id = f.dim_id WHERE f.id + f.v < 0'),
 ('derived constant of a raising comparison', $q$SELECT count(*) FROM %s f LEFT JOIN (da a JOIN dc c ON a.k ==@ c.k AND c.k ==@ 1::int8) ON a.id = f.dim_id
   WHERE f.id + f.v < 0$q$),
 ('merge join of a raising comparison', 'SELECT count(*) FROM %s f LEFT JOIN (da a LEFT JOIN db b ON a.k ==@ b.k) ON a.id = f.dim_id WHERE f.id + f.v < 0')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

SET client_min_messages = warning;
DROP SCHEMA runhidden CASCADE;
RESET ALL;
