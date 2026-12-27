-- Calls PostgreSQL makes beside the operators of a statement (the comparison of a row comparison or GREATEST, the hash and equality of a hashed NOT IN, an equality it derives), the
-- statements of a SQL function it does not inline, CTEs of an outer query and volatile ones, and nodes that raise by themselves: the aggregate scan answers as PostgreSQL does
-- requires: build col
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
CREATE SCHEMA runsupport;
SET search_path = runsupport, public;
\ir test/common/sql/agg/base.sql
CREATE FUNCTION check_plan(name text, q text) RETURNS TABLE (label text, scan bool, same bool, outcome text) LANGUAGE sql AS $$
  SELECT name, pushed(q), runq(q, true) = runq(q, false), left(runq(q, false), 90)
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

-- sift.score of a partitioned or inheritance parent with a foreign table below it: PostgreSQL scans that table with no BM25 scan, and the score raises there
CREATE EXTENSION file_fdw;
CREATE SERVER rs_files FOREIGN DATA WRAPPER file_fdw;
CREATE TABLE part_tx (id int, body text) PARTITION BY RANGE (id);
CREATE TABLE part_tx_a PARTITION OF part_tx FOR VALUES FROM (1) TO (1000);
CREATE FOREIGN TABLE part_tx_f PARTITION OF part_tx FOR VALUES FROM (1000) TO (2000) SERVER rs_files OPTIONS (program 'echo 1500,word', format 'csv');
CREATE TABLE sub_tx (id int, body text) PARTITION BY RANGE (id);
CREATE TABLE sub_tx_a PARTITION OF sub_tx FOR VALUES FROM (1) TO (1000);
CREATE TABLE sub_tx_b PARTITION OF sub_tx FOR VALUES FROM (1000) TO (3000) PARTITION BY RANGE (id);
CREATE FOREIGN TABLE sub_tx_f PARTITION OF sub_tx_b FOR VALUES FROM (1000) TO (2000) SERVER rs_files OPTIONS (program 'echo 1500,word', format 'csv');
CREATE TABLE inh_tx (id int, body text);
CREATE FOREIGN TABLE inh_tx_f () INHERITS (inh_tx) SERVER rs_files OPTIONS (program 'echo 1500,word', format 'csv');
INSERT INTO part_tx SELECT g, CASE WHEN g % 2 = 0 THEN 'word ' ELSE 'other ' END || g FROM generate_series(1, 200) g;
INSERT INTO sub_tx SELECT * FROM part_tx_a;
INSERT INTO inh_tx SELECT * FROM part_tx_a;
CREATE INDEX ON part_tx_a USING sift (body);
CREATE INDEX ON sub_tx_a USING sift (body);
CREATE INDEX ON inh_tx USING sift (body);
SELECT current_setting('server_version_num')::int >= 180000 AS vacuum_recurses \gset
\if :vacuum_recurses
VACUUM (FREEZE, ANALYZE) part_tx_a, sub_tx_a, ONLY inh_tx;
\else
VACUUM (FREEZE, ANALYZE) part_tx_a, sub_tx_a, inh_tx;
\endif
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, unnest(ARRAY['part_tx', 'sub_tx', 'inh_tx']) p,
 check_plan(t || ': score of ' || p || ', NOT IN', format($q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM %s d
   WHERE d.body @@> 'word' AND sift.score(d.ctid) >= 0)$q$, t, p)) c;

-- A SQL function PostgreSQL does not inline runs its statements, which it plans and folds when the call runs: a division of constants in them raises there
CREATE FUNCTION wrap_div_1(x int) RETURNS int LANGUAGE sql STABLE AS $f$ SELECT CASE WHEN x = 1 THEN 1 / 0 ELSE 0 END OFFSET 0 $f$;
CREATE FUNCTION wrap_div_2(x int) RETURNS int LANGUAGE sql STABLE BEGIN ATOMIC SELECT CASE WHEN x = 1 THEN 1 / 0 ELSE 0 END OFFSET 0; END;
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('statements of a function, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_e d WHERE wrap_div_1(d.id) = 0)'),
 ('atomic body of a function, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_e d WHERE wrap_div_2(d.id) = 0)'),
 ('statements of a function, Top-N', 'SELECT f.id, CASE WHEN f.id = 20000 THEN wrap_div_1(1) ELSE 0 END AS q FROM %s f ORDER BY f.id LIMIT 3')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- A row comparison and GREATEST call the btree comparison of their columns' type, not their operators, and PostgreSQL does not fold them: a range whose subtype compares by a
-- raising function, an array, a composite of one, and a composite whose operators are quiet SQL and whose comparison raises
CREATE FUNCTION boom_int4_cmp(a int, b int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $f$
BEGIN IF abs(a - b) >= 900 THEN RAISE EXCEPTION 'boom_cmp'; END IF; RETURN btint4cmp(a, b); END $f$;
CREATE OPERATOR CLASS boom_int4_ops FOR TYPE int4 USING btree AS
  OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 boom_int4_cmp(int, int);
CREATE TYPE boom_range AS RANGE (subtype = int4, subtype_opclass = boom_int4_ops);
CREATE TYPE r_box AS (r boom_range);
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
CREATE TABLE dims_cmp (id int PRIMARY KEY, r1 boom_range, r2 boom_range, a1 boom_range[], a2 boom_range[], b1 r_box, b2 r_box, tk2a tricky2, tk2b tricky2);
INSERT INTO dims_cmp SELECT g, boom_range(g, g + 1), boom_range(g + 5000, g + 5001), ARRAY[boom_range(g, g + 1)], ARRAY[boom_range(g + 5000, g + 5001)],
  ROW(boom_range(g, g + 1))::r_box, ROW(boom_range(g + 5000, g + 5001))::r_box, ROW(g)::tricky2, ROW(g + 1)::tricky2 FROM generate_series(1, 200) g;
VACUUM (FREEZE, ANALYZE) dims_cmp (id);
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('row comparison of two range constants, NOT IN', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_cmp d
   WHERE (d.id, '[1,2]'::boom_range) < (d.id, '[999,1000]'::boom_range))$q$),
 ('row comparison of two range constants, Top-N', $q$SELECT f.id, CASE WHEN f.id = 20000 THEN (f.id, '[1,2]'::boom_range) < (f.id, '[999,1000]'::boom_range) END AS q
   FROM %s f ORDER BY f.id LIMIT 3$q$),
 ('row comparison of a quiet operator, raising comparison, NOT IN', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_cmp d
   WHERE (d.id, d.tk2a) < (d.id, d.tk2b))$q$),
 ('GREATEST of ranges, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_cmp d WHERE GREATEST(d.r1, d.r2) IS NOT NULL)'),
 ('GREATEST of arrays of ranges, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_cmp d WHERE GREATEST(d.a1, d.a2) IS NOT NULL)'),
 ('LEAST of composites of ranges, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_cmp d WHERE LEAST(d.b1, d.b2) IS NOT NULL)'),
 ('GREATEST of a raising comparison, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_cmp d WHERE GREATEST(d.tk2a, d.tk2b) IS NOT NULL)'),
 ('quiet GREATEST, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_cmp d WHERE GREATEST(d.id, 5) > 0)')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- A hashed NOT IN hashes the rows of its sub-select and compares those of a hash by the equality of their type: a range whose subtype comparison raises on equal bounds
CREATE FUNCTION eq_raising_cmp(a int, b int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN btint4cmp(a, b) + 0 / (a - b); END';
CREATE OPERATOR CLASS eq_raising_int4_ops FOR TYPE int4 USING btree AS
  OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 eq_raising_cmp(int, int);
CREATE TYPE raising_eq_range AS RANGE (subtype = int4, subtype_opclass = eq_raising_int4_ops);
CREATE TABLE d_eq_dup2 (id int, r raising_eq_range);
INSERT INTO d_eq_dup2 VALUES (1, '[5,6)'), (1, '[5,6)');
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t,
 check_plan(t || ': hashed NOT IN of duplicate ranges', format($q$SELECT count(*) FROM %s f WHERE (f.dim_id, '[1,2)'::raising_eq_range) NOT IN (SELECT id, r FROM d_eq_dup2)
   AND f.id + f.v + f.dim_id + f.id + f.v < 0$q$, t)) c;

-- A CTE of the outer query that an unused LATERAL sub-select or a sub-plan reads: PostgreSQL runs it only for the rows that read it, whether it raises or is volatile
CREATE SEQUENCE seq_exhaust MINVALUE 0 MAXVALUE 1 START 1;
SELECT nextval('seq_exhaust');
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('unused LATERAL of a raising CTE', $q$WITH bad AS MATERIALIZED (SELECT 100 / d AS id FROM dims_bad)
   SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM bad WHERE id = f.dim_id LIMIT 1) l ON true$q$),
 ('unused LATERAL of an XMLTABLE CTE', $q$WITH bad AS MATERIALIZED (SELECT x AS id FROM XMLTABLE('/r/x' PASSING '<r><x>a</x></r>' COLUMNS x int PATH '.'))
   SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM bad WHERE id = f.dim_id LIMIT 1) l ON true$q$),
 ('unused LATERAL of a quiet CTE', $q$WITH ok AS MATERIALIZED (SELECT id FROM dims_e)
   SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM ok WHERE id = f.dim_id LIMIT 1) l ON true$q$),
 ('NOT IN of a set_config CTE', $q$WITH bad AS MATERIALIZED (SELECT id FROM dims_bad WHERE set_config('work_mem', 'not_a_size', false) <> '')
   SELECT count(*) FROM %s f WHERE f.dim_id NOT IN (SELECT id FROM bad) AND f.id + f.v + f.dim_id + f.id + f.v < 0$q$),
 ('init plan of a nextval CTE', $q$WITH bad AS MATERIALIZED (SELECT nextval('seq_exhaust') AS id FROM dims_bad)
   SELECT count(*) FROM %s f WHERE f.v = 999 AND f.dim_id < (SELECT max(id) FROM bad)$q$),
 ('LEFT JOIN of a nextval CTE', $q$WITH bad AS MATERIALIZED (SELECT nextval('seq_exhaust') AS id FROM dims_bad)
   SELECT count(*) FROM %s f LEFT JOIN bad ON bad.id = f.dim_id WHERE f.id + f.v < 0$q$),
 ('LEFT JOIN of a nextval sub-select', $q$SELECT count(*) FROM %s f LEFT JOIN (SELECT nextval('seq_exhaust') AS id FROM dims_bad OFFSET 0) bad ON bad.id = f.dim_id
   WHERE f.id + f.v < 0$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- An equality PostgreSQL derives between two dimensions from a family of a user's: the comparison of the two types the conditions do not name raises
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
CREATE TABLE d_mc_big (id int, k int2);
CREATE TABLE d_ma_small (k int4);
CREATE TABLE d_mb_small (k int8);
INSERT INTO d_mc_big SELECT g, g % 100 FROM generate_series(1, 5000) g;
INSERT INTO d_ma_small SELECT g FROM generate_series(1, 3) g;
INSERT INTO d_mb_small SELECT g FROM generate_series(1, 3) g;
VACUUM (FREEZE, ANALYZE) d_mc_big, d_ma_small, d_mb_small;
-- a and b of 3 rows each are joined first, by the equality derived from their conditions with c, whose merge join calls the comparison of int4 and int8 of the family
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t,
 check_plan(t || ': derived equality of a family of a user''s', format($q$SELECT c.k, count(*) FROM %s f LEFT JOIN (d_ma_small a JOIN d_mb_small b ON true
   JOIN d_mc_big c ON a.k === c.k AND b.k === c.k) ON c.id = f.dim_id WHERE f.id + f.v < 0 GROUP BY 1$q$, t)) c;

-- XML expressions, JSON constructors and the next value of a sequence raise by themselves
SELECT c.* FROM unnest(ARRAY['fs', 'fs_c', 'fs1', 'fs_c1']) t, (VALUES
 ('XMLPARSE in a CTE', $q$WITH bad AS MATERIALIZED (SELECT id, XMLPARSE(DOCUMENT '<bad' || kind) AS x FROM dims_e)
   SELECT count(*) FROM %s f LEFT JOIN bad ON bad.id = f.dim_id WHERE f.id + f.v < 0$q$),
 ('JSON_OBJECT WITH UNIQUE KEYS in a join', $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id
   AND JSON_OBJECT(d.kind: 1, d.kind: 2 WITH UNIQUE KEYS) IS NOT NULL WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('multidimensional ARRAY in a join', $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id
   AND cardinality(ARRAY[ARRAY[d.id], ARRAY[d.id, d.id]]) >= 0 WHERE f.id + f.v < 0 GROUP BY 1$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

SET client_min_messages = warning;
DROP EXTENSION file_fdw CASCADE;
DROP SCHEMA runsupport CASCADE;
RESET ALL;
