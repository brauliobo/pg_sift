-- Custom HASHES/MERGES operators, composite equality operators, XID-assigning STABLE builtins, Row Top-N CASE SubPlans, TABLESAMPLE, and unfolded constants in dropped LATERALs:
-- the aggregate scan answers identically to PostgreSQL across all 4 flavors (F2/F1 sift_table and sift_col)
-- requires: build col
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
CREATE SCHEMA runops;
SET search_path = runops, public;
\ir test/common/sql/agg/base.sql
CREATE FUNCTION check_plan(name text, q text) RETURNS TABLE (label text, same bool, outcome text) LANGUAGE sql AS $$
  SELECT name, runq(q, true) = runq(q, false), left(runq(q, false), 70)
$$;

-- Fact tables across all 4 flavors (F2/F1 sift_table and heap + sift_col) with int8 dim_id
CREATE TABLE fs8 (id int, dim_id int8, v int) USING sift_table;
CREATE TABLE fs8_c (LIKE fs8);
SET sift.test_create_format1 = on;
CREATE TABLE fs8_1 (LIKE fs8) USING sift_table;
CREATE TABLE fs8_c1 (LIKE fs8);
RESET sift.test_create_format1;
DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['', '_c', '_1', '_c1'] LOOP
    EXECUTE format('INSERT INTO fs8%s SELECT i, 1 + i %% 40, i %% 7 + 2 FROM generate_series(1, 20000) i', t);
    IF t LIKE '%_c%' THEN
      PERFORM set_config('sift.test_create_format1', (t = '_c1')::text, true);
      EXECUTE format('CREATE INDEX ON fs8%s USING sift_col (id, dim_id, v)', t);
      PERFORM set_config('sift.test_create_format1', 'off', true);
    END IF;
  END LOOP;
END $$;

CREATE TABLE small_dim8 (id int8 PRIMARY KEY, pad text);
INSERT INTO small_dim8 SELECT g, 's' || g FROM generate_series(1, 40) g;
CREATE TABLE big_dim2 (id int8, pad text);
INSERT INTO big_dim2 SELECT g, repeat('x', 80) || g FROM generate_series(1, 2000) g;
CREATE TABLE dims_e (id int PRIMARY KEY, kind text);
INSERT INTO dims_e SELECT g, 'k' || g % 3 FROM generate_series(1, 2000) g;
CREATE TABLE dims_bad (id int, d int);
INSERT INTO dims_bad VALUES (1, 0);
VACUUM (FREEZE, ANALYZE) fs8, fs8_c, fs8_1, fs8_c1, small_dim8, big_dim2, dims_e, dims_bad;

-- Finding #1: Custom HASHES and MERGES operators on Star, Sift Hash Join, join/plan, semi, lateral, and spine joins
CREATE FUNCTION raise_hash8(int8) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'raise_hash8'; END $f$;
CREATE FUNCTION eq_plus1(a int8, b int8) RETURNS bool LANGUAGE sql IMMUTABLE STRICT AS 'SELECT a = b + 1';
CREATE OPERATOR ===# (LEFTARG = int8, RIGHTARG = int8, FUNCTION = int8eq, HASHES);
CREATE OPERATOR FAMILY h8_op USING hash;
ALTER OPERATOR FAMILY h8_op USING hash ADD OPERATOR 1 ===# (int8, int8), FUNCTION 1 (int8, int8) raise_hash8(int8);
CREATE OPERATOR =++= (LEFTARG = int8, RIGHTARG = int8, FUNCTION = eq_plus1, HASHES);
CREATE OPERATOR FAMILY h8_p1 USING hash;
ALTER OPERATOR FAMILY h8_p1 USING hash ADD OPERATOR 1 =++= (int8, int8), FUNCTION 1 (int8, int8) hashint8(int8);
CREATE OPERATOR =++@ (LEFTARG = int8, RIGHTARG = int8, FUNCTION = eq_plus1, MERGES);
CREATE OPERATOR FAMILY m8_p1 USING btree;
ALTER OPERATOR FAMILY m8_p1 USING btree ADD OPERATOR 3 =++@ (int8, int8), FUNCTION 1 (int8, int8) btint8cmp(int8, int8);

SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, (VALUES
 ('Star LEFT JOIN raising HASHES', 'SELECT count(*) FROM %s f LEFT JOIN small_dim8 d ON f.dim_id ===# d.id'),
 ('Star JOIN non-eq HASHES', 'SELECT count(*) FROM %s f JOIN small_dim8 d ON f.dim_id =++= d.id'),
 ('Star JOIN non-eq MERGES', 'SELECT count(*) FROM %s f JOIN small_dim8 d ON f.dim_id =++@ d.id'),
 ('RIGHT JOIN non-eq HASHES', 'SELECT count(*) FROM %s f RIGHT JOIN small_dim8 d ON f.dim_id =++= d.id'),
 ('EXISTS semi non-eq HASHES', 'SELECT count(*) FROM %s f WHERE EXISTS (SELECT 1 FROM small_dim8 d WHERE d.id =++= f.dim_id)'),
 ('LATERAL LIMIT 1 non-eq HASHES', 'SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT pad FROM small_dim8 d WHERE d.id =++= f.dim_id LIMIT 1) s ON true'),
 ('Two-level spine non-eq HASHES', 'WITH a AS (SELECT dim_id, count(*) AS n FROM %s GROUP BY 1) SELECT count(*) FROM a JOIN small_dim8 d ON a.dim_id =++= d.id')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

SET work_mem = '64kB';
SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, (VALUES
 ('Sift Hash Join non-eq HASHES', 'SELECT count(t.pad) FROM (SELECT f.id, d.pad FROM %s f LEFT JOIN big_dim2 d ON f.dim_id =++= d.id OFFSET 0) t'),
 ('Sift Hash Join raising HASHES', 'SELECT count(t.pad) FROM (SELECT f.id, d.pad FROM %s f LEFT JOIN big_dim2 d ON f.dim_id ===# d.id OFFSET 0) t')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;
RESET work_mem;

-- Same-tx ALTER OPERATOR FAMILY must invalidate family_of_user cache immediately
CREATE FUNCTION raise_cmp8(int8, int8) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'raise_cmp8'; END $f$;
CREATE OPERATOR ===~ (LEFTARG = int8, RIGHTARG = int8, FUNCTION = int8eq, COMMUTATOR = ===~, MERGES);
CREATE OPERATOR FAMILY fam_same_tx USING btree;
ALTER OPERATOR FAMILY fam_same_tx USING btree ADD
  OPERATOR 1 < (int8, int8), OPERATOR 2 <= (int8, int8), OPERATOR 3 ===~ (int8, int8),
  OPERATOR 4 >= (int8, int8), OPERATOR 5 > (int8, int8), FUNCTION 1 (int8, int8) btint8cmp(int8, int8);
SELECT pushed('SELECT count(*) FROM fs8 f JOIN small_dim8 d1 ON f.dim_id ===~ d1.id JOIN small_dim8 d2 ON f.dim_id ===~ d2.id WHERE f.id + f.v < 0') AS same_tx_opfam_before;
BEGIN;
ALTER OPERATOR FAMILY fam_same_tx USING btree DROP FUNCTION 1 (int8, int8);
ALTER OPERATOR FAMILY fam_same_tx USING btree ADD FUNCTION 1 (int8, int8) raise_cmp8(int8, int8);
SELECT NOT pushed('SELECT count(*) FROM fs8 f JOIN small_dim8 d1 ON f.dim_id ===~ d1.id JOIN small_dim8 d2 ON f.dim_id ===~ d2.id WHERE f.id + f.v < 0') AS same_tx_opfam_refused,
       runq('SELECT count(*) FROM fs8 f JOIN small_dim8 d1 ON f.dim_id ===~ d1.id JOIN small_dim8 d2 ON f.dim_id ===~ d2.id WHERE f.id + f.v < 0', true)
     = runq('SELECT count(*) FROM fs8 f JOIN small_dim8 d1 ON f.dim_id ===~ d1.id JOIN small_dim8 d2 ON f.dim_id ===~ d2.id WHERE f.id + f.v < 0', false) AS same_tx_opfam_parity;
ROLLBACK;

-- Finding #2: Composite with builtin btrecordcmp and user raising OPERATOR 3 =, nested in array and outer composite
CREATE TYPE tricky_eq2 AS (x int);
CREATE FUNCTION tricky_eq2_lt(a tricky_eq2, b tricky_eq2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x < b.x';
CREATE FUNCTION tricky_eq2_le(a tricky_eq2, b tricky_eq2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x <= b.x';
CREATE FUNCTION tricky_eq2_fn(a tricky_eq2, b tricky_eq2) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'tricky_eq2_fn'; END $f$;
CREATE FUNCTION tricky_eq2_ge(a tricky_eq2, b tricky_eq2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x >= b.x';
CREATE FUNCTION tricky_eq2_gt(a tricky_eq2, b tricky_eq2) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT a.x > b.x';
CREATE OPERATOR < (LEFTARG = tricky_eq2, RIGHTARG = tricky_eq2, FUNCTION = tricky_eq2_lt);
CREATE OPERATOR <= (LEFTARG = tricky_eq2, RIGHTARG = tricky_eq2, FUNCTION = tricky_eq2_le);
CREATE OPERATOR = (LEFTARG = tricky_eq2, RIGHTARG = tricky_eq2, FUNCTION = tricky_eq2_fn);
CREATE OPERATOR >= (LEFTARG = tricky_eq2, RIGHTARG = tricky_eq2, FUNCTION = tricky_eq2_ge);
CREATE OPERATOR > (LEFTARG = tricky_eq2, RIGHTARG = tricky_eq2, FUNCTION = tricky_eq2_gt);
CREATE OPERATOR CLASS tricky_eq2_ops DEFAULT FOR TYPE tricky_eq2 USING btree AS
  OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 btrecordcmp(record, record);
CREATE TYPE outer_eq2 AS (t tricky_eq2);
CREATE TABLE dims_tk2 (id int PRIMARY KEY, e2a1 tricky_eq2[], e2a2 tricky_eq2[], e2o1 outer_eq2, e2o2 outer_eq2);
INSERT INTO dims_tk2 SELECT g, ARRAY[ROW(g)::tricky_eq2], ARRAY[ROW(g + 1)::tricky_eq2], ROW(ROW(g)::tricky_eq2)::outer_eq2, ROW(ROW(g + 1)::tricky_eq2)::outer_eq2 FROM generate_series(1, 50) g;
VACUUM (FREEZE, ANALYZE) dims_tk2 (id);

SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, unnest(ARRAY['d.e2a1 = d.e2a2', 'd.e2o1 = d.e2o2']) e, (VALUES
 ('NOT IN', 'SELECT count(*) FROM %1$s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_tk2 d WHERE %2$s)'),
 ('LEFT JOIN sub-select', 'SELECT count(*) FROM %1$s f LEFT JOIN (SELECT id FROM dims_tk2 d WHERE %2$s OFFSET 0) s ON s.id = f.dim_id WHERE f.id + f.v < 0'),
 ('unused LATERAL', 'SELECT count(*) FROM %1$s f LEFT JOIN LATERAL (SELECT id FROM dims_tk2 d WHERE d.id = f.dim_id AND %2$s LIMIT 1) s ON true'),
 ('Top-N CASE', 'SELECT f.id, CASE WHEN f.id = 20000 THEN (SELECT count(*) > 0 FROM dims_tk2 d WHERE %2$s) END FROM %1$s f ORDER BY f.id LIMIT 3')) v(name, q),
 check_plan(t || ': ' || e || ', ' || v.name, format(v.q, t, e)) c;

-- Finding #3: pg_current_xact_id() / txid_current() and VOLATILE SQL wrapper vol_sql_xid in fresh transactions (XID assignment parity)
CREATE FUNCTION vol_sql_xid(x int) RETURNS int LANGUAGE sql VOLATILE AS 'SELECT (pg_current_xact_id()::text::bigint + x * 0)::int';

CREATE TABLE xid_checks (id serial, label text, sql text);
INSERT INTO xid_checks (label, sql)
SELECT t || ': ' || name, format(q, t)
FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, (VALUES
 ('CTE LEFT JOIN pg_current_xact_id', 'WITH bad AS MATERIALIZED (SELECT pg_current_xact_id() AS x FROM dims_bad b) SELECT count(*) FROM %s f LEFT JOIN bad ON true WHERE f.id + f.v < 0'),
 ('CTE LEFT JOIN txid_current', 'WITH bad AS MATERIALIZED (SELECT txid_current() AS x FROM dims_bad b) SELECT count(*) FROM %s f LEFT JOIN bad ON true WHERE f.id + f.v < 0'),
 ('CTE unused LATERAL vol_sql_xid', 'WITH bad AS MATERIALIZED (SELECT id, vol_sql_xid(d) AS x FROM dims_bad b) SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM bad WHERE id = f.dim_id LIMIT 1) s ON true'),
 ('InitPlan pg_current_xact_id', 'SELECT count(*) FROM %s f WHERE f.v = 999 AND f.dim_id < (SELECT count(*) FROM dims_bad b WHERE pg_current_xact_id() IS NOT NULL)')) v(name, q);

SELECT stmt FROM xid_checks, LATERAL (VALUES
  (1, 'BEGIN'),
  (2, 'SET LOCAL sift.enable_agg = on'),
  (3, format('SELECT %L AS label, (%s) AS on_res', label, sql)),
  (4, format('SELECT %L AS label, pg_current_xact_id_if_assigned() IS NOT NULL AS on_xid', label)),
  (5, 'ROLLBACK'),
  (6, 'BEGIN'),
  (7, 'SET LOCAL sift.enable_agg = off'),
  (8, format('SELECT %L AS label, (%s) AS off_res', label, sql)),
  (9, format('SELECT %L AS label, pg_current_xact_id_if_assigned() IS NOT NULL AS off_xid', label)),
  (10, 'ROLLBACK')
) s(step, stmt) ORDER BY id, step \gexec

-- Finding #4: Row Top-N CASE SubPlans calling volatile raising builtins
CREATE FUNCTION vol_sql_wrap(x int) RETURNS int LANGUAGE sql VOLATILE AS 'SELECT random(10, x)';
SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, unnest(ARRAY[
  'random(10, b.d)',
  'num_nulls(setseed(2.0)) + b.d',
  'length(lo_get(999999)) + b.d',
  'cardinality(array_sample(ARRAY[1, 2], -1)) + b.d',
  $e$length(pg_read_file('/nonexistent/sift')) + b.d$e$,
  $e$length(query_to_xml('SELECT 1/0', false, true, '')::text) + b.d$e$,
  $e$length(uuidv7('1000000 years'::interval)::text) + b.d$e$,
  'vol_sql_wrap(b.d)'
]) e,
 check_plan(t || ': Top-N CASE SubPlan ' || e,
   format('SELECT f.id, CASE WHEN f.id = 20000 THEN f.dim_id NOT IN (SELECT %s FROM dims_bad b) END FROM %s f ORDER BY f.id LIMIT 3', e, t)) c;

-- Finding #5: TABLESAMPLE and unfolded raising constants in dropped LATERALs (plus chr and current_setting)
SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, (VALUES
 ('TABLESAMPLE unused LATERAL', 'SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d TABLESAMPLE SYSTEM (-1) WHERE d.id = f.dim_id LIMIT 1) s ON true'),
 ('TABLESAMPLE LEFT JOIN', 'SELECT count(d.kind) FROM %s f LEFT JOIN dims_e d TABLESAMPLE SYSTEM (-1) ON d.id = f.dim_id'),
 ('TABLESAMPLE LEFT JOIN empty fact', 'SELECT count(d.kind) FROM %s f LEFT JOIN dims_e d TABLESAMPLE SYSTEM (-1) ON d.id = f.dim_id WHERE f.id + f.v < 0'),
 ('chr(0) in dropped LATERAL', 'SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND chr(0) IS NOT NULL LIMIT 1) s ON true'),
 ('make_date(2020,2,30) in dropped LATERAL', 'SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND make_date(2020, 2, 30) IS NOT NULL LIMIT 1) s ON true'),
 ('decode(zz, hex) in dropped LATERAL', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND decode('zz', 'hex') IS NOT NULL LIMIT 1) s ON true$q$),
 ('get_byte oob in dropped LATERAL', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND get_byte('\x01'::bytea, 5) = 0 LIMIT 1) s ON true$q$),
 ('date_trunc(bogus) in dropped LATERAL', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND date_trunc('bogus', '2020-01-01'::timestamp) IS NOT NULL LIMIT 1) s ON true$q$),
 ('jsonb_build_object(a) in dropped LATERAL', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND jsonb_build_object('a') IS NOT NULL LIMIT 1) s ON true$q$),
 ('jsonb_build_object(a) in LEFT JOIN', $q$SELECT count(*) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id AND jsonb_build_object('a') IS NOT NULL WHERE f.id + f.v < 0$q$),
 ('width_bucket(1,5,5,10) in dropped LATERAL', 'SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND width_bucket(1, 5, 5, 10) > 0 LIMIT 1) s ON true'),
 ('json_array_length(1) in dropped LATERAL', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND json_array_length('1'::json) > 0 LIMIT 1) s ON true$q$),
 ('current_setting(missing) in dropped LATERAL', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND current_setting('sift.no_such_guc') IS NOT NULL LIMIT 1) s ON true$q$),
 ('chr(f.v - f.v) in LEFT JOIN', 'SELECT count(*) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id AND chr(f.v - f.v) IS NOT NULL WHERE f.id + f.v < 0'),
 ('current_setting in LEFT JOIN', $q$SELECT count(*) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id AND current_setting('sift.no_such_guc') IS NOT NULL WHERE f.id + f.v < 0$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- Re-audit F51s #1: Sift Join Filter refuses user MERGES operator (=++@) on INNER and SEMI joins
BEGIN;
SET LOCAL seq_page_cost = 1000;
SET LOCAL random_page_cost = 4;
SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, (VALUES
 ('SIP INNER user MERGES', 'SELECT count(*) FROM (SELECT f.id FROM %s f JOIN small_dim8 d ON f.dim_id =++@ d.id WHERE d.id = 1 OFFSET 0) s'),
 ('SIP SEMI user MERGES', 'SELECT count(*) FROM (SELECT f.id FROM %s f WHERE EXISTS (SELECT 1 FROM small_dim8 d WHERE d.id = 1 AND f.dim_id =++@ d.id) OFFSET 0) s')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;
COMMIT;

-- Re-audit F51s #2: Non-superuser role with privileged GUC (no plan-time 42501, and missing_ok=true still raises 42501 in dropped LATERAL & CTE LEFT JOIN)
CREATE ROLE runops_nonsuper NOSUPERUSER LOGIN;
GRANT USAGE ON SCHEMA runops TO runops_nonsuper;
GRANT SELECT ON ALL TABLES IN SCHEMA runops TO runops_nonsuper;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA runops TO runops_nonsuper;
SET ROLE runops_nonsuper;
SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, (VALUES
 ('nonsuper unexecuted CASE data_directory', $q$SELECT count(*) FROM %s f WHERE CASE WHEN f.id < 0 THEN current_setting('data_directory') IS NOT NULL ELSE false END$q$),
 ('nonsuper dropped LATERAL data_directory missing_ok', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND current_setting('data_directory', true) IS NOT NULL LIMIT 1) s ON true$q$),
 ('nonsuper MATERIALIZED CTE data_directory missing_ok', $q$WITH c AS MATERIALIZED (SELECT id, current_setting('data_directory', true) AS s FROM dims_bad) SELECT count(*) FROM %s f LEFT JOIN c ON c.id = f.dim_id WHERE f.id + f.v < 0$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;
RESET ROLE;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA runops FROM runops_nonsuper;
REVOKE ALL ON ALL TABLES IN SCHEMA runops FROM runops_nonsuper;
REVOKE USAGE ON SCHEMA runops FROM runops_nonsuper;
DROP ROLE runops_nonsuper;

-- Re-audit F51s #3: Same-transaction ALTER OPERATOR FAMILY integer_ops invalidates warm family_of_user memo
SELECT count(*) = 0 AS warmed FROM fs8 f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT a.id FROM small_dim8 a JOIN small_dim8 b ON a.id = b.id AND b.id = 1);
BEGIN;
CREATE FUNCTION eq_int8_oid_sql(int8, oid) RETURNS bool LANGUAGE sql IMMUTABLE STRICT AS 'SELECT $1 = $2::bigint';
CREATE FUNCTION cmp_int8_oid_raise(int8, oid) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'cmp_int8_oid_raise'; END $f$;
CREATE OPERATOR =^= (LEFTARG = int8, RIGHTARG = oid, FUNCTION = eq_int8_oid_sql, MERGES);
ALTER OPERATOR FAMILY integer_ops USING btree ADD OPERATOR 3 =^= (int8, oid), FUNCTION 1 (int8, oid) cmp_int8_oid_raise(int8, oid);
SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, (VALUES
 ('warmed integer_ops NOT IN cross-type', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT a.id FROM small_dim8 a JOIN small_dim8 b ON a.id = b.id AND b.id =^= 1::oid)'),
 ('warmed integer_ops LEFT JOIN cross-type', 'SELECT count(*) FROM %s f LEFT JOIN (SELECT a.id FROM small_dim8 a JOIN small_dim8 b ON a.id = b.id AND b.id =^= 1::oid) d ON d.id = f.dim_id WHERE f.id + f.v < 0')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;
ROLLBACK;

-- Re-audit F51s #4: Inlined SQL wrappers (stable_mkdate/immut_mkdate) and non-constant raising builtins across dropped LATERAL, empty-fact LEFT JOIN, MATERIALIZED CTE LEFT JOIN, and Top-N CASE SubPlan
CREATE FUNCTION stable_mkdate(d int) RETURNS date LANGUAGE sql STABLE AS 'SELECT make_date(2020, 2, d)';
CREATE FUNCTION immut_mkdate(d int) RETURNS date LANGUAGE sql IMMUTABLE AS 'SELECT make_date(2020, 2, d)';
SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, unnest(ARRAY[
 'stable_mkdate(30)',
 'immut_mkdate(30)',
 'make_date(2020, 2, b.d + 30)',
 $e$decode(repeat('z', b.id + 1), 'hex')$e$,
 $e$get_byte('\\x01'::bytea, b.id + 4)$e$,
 $e$date_trunc('k' || b.id, '2020-01-01'::timestamp)$e$,
 'width_bucket(1, 5, b.d + 5, 10)',
 $e$json_array_length((b.id)::text::json)$e$
]) e, (VALUES
 ('dropped LATERAL', 'SELECT count(*) FROM %1$s f LEFT JOIN LATERAL (SELECT id FROM dims_bad b WHERE b.id = f.dim_id AND (%2$s) IS NOT NULL LIMIT 1) s ON true'),
 ('empty-fact LEFT JOIN', 'SELECT count(*) FROM %1$s f LEFT JOIN dims_bad b ON b.id = f.dim_id AND (%2$s) IS NOT NULL WHERE f.id + f.v < 0'),
 ('CTE LEFT JOIN', 'WITH c AS MATERIALIZED (SELECT id, (%2$s) AS x FROM dims_bad b) SELECT count(*) FROM %1$s f LEFT JOIN c ON c.id = f.dim_id WHERE f.id + f.v < 0'),
 ('Top-N CASE SubPlan', 'SELECT f.id, CASE WHEN f.id = 20000 THEN f.dim_id NOT IN (SELECT CASE WHEN (%2$s) IS NOT NULL THEN 1 ELSE 2 END FROM dims_bad b) END FROM %1$s f ORDER BY f.id LIMIT 3')) v(name, q),
 check_plan(t || ': ' || v.name || ' ' || e, format(v.q, t, e)) c;

-- Re-audit Batch 1 #2: BC timestamp/timestamptz date_trunc 22008 across all 4 flavors
CREATE TABLE dims_dt (id int, ts timestamp, tstz timestamptz);
INSERT INTO dims_dt VALUES (1, '4713-01-01 BC'::timestamp, '4714-11-24 00:00:00+00 BC'::timestamptz);
VACUUM (FREEZE, ANALYZE) dims_dt;
SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, (VALUES
 ('dropped LATERAL ts millennium', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_dt b WHERE b.id = f.dim_id AND date_trunc('millennium', b.ts) IS NOT NULL LIMIT 1) s ON true$q$),
 ('empty-fact LEFT JOIN tstz LA day', $q$SELECT count(*) FROM %s f LEFT JOIN dims_dt b ON b.id = f.dim_id AND date_trunc('day', b.tstz, 'America/Los_Angeles') IS NOT NULL WHERE f.id + f.v < 0$q$),
 ('CTE LEFT JOIN ts century', $q$WITH c AS MATERIALIZED (SELECT id, date_trunc('century', b.ts) AS x FROM dims_dt b) SELECT count(*) FROM %s f LEFT JOIN c ON c.id = f.dim_id WHERE f.id + f.v < 0$q$),
 ('Top-N CASE SubPlan ts decade', $q$SELECT f.id, CASE WHEN f.id = 20000 THEN f.dim_id NOT IN (SELECT CASE WHEN date_trunc('decade', b.ts) IS NOT NULL THEN 1 ELSE 2 END FROM dims_dt b) END FROM %s f ORDER BY f.id LIMIT 3$q$),
 ('dropped LATERAL const BC ts', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND date_trunc('millennium', '4713-01-01 BC'::timestamp) IS NOT NULL LIMIT 1) s ON true$q$),
 ('dropped LATERAL const BC tstz', $q$SELECT count(*) FROM %s f LEFT JOIN LATERAL (SELECT id FROM dims_e d WHERE d.id = f.dim_id AND date_trunc('minute', '4714-11-24 00:00:00+00 BC'::timestamptz, 'America/Los_Angeles') IS NOT NULL LIMIT 1) s ON true$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- Wave H4: temporal overflow arithmetic/casts (date_pli, ts + interval, date::timestamp, justify_interval, interval::time) across all 4 flavors
CREATE TABLE dims_tovf (id int, d date, ts timestamp, iv_j interval, iv_inf interval);
INSERT INTO dims_tovf VALUES (1, '5874897-12-31', '294276-12-31 00:00:00', interval '2147483647 months 2147483647 days', 'infinity'::interval);
VACUUM (FREEZE, ANALYZE) dims_tovf;
SELECT c.* FROM unnest(ARRAY['fs8', 'fs8_c', 'fs8_1', 'fs8_c1']) t, unnest(ARRAY[
 'b.d + 30',
 'b.ts + interval ''7 days''',
 'b.d::timestamp',
 'justify_interval(b.iv_j)',
 'b.iv_inf::time'
]) e, (VALUES
 ('dropped LATERAL', 'SELECT count(*) FROM %1$s f LEFT JOIN LATERAL (SELECT id FROM dims_tovf b WHERE b.id = f.dim_id AND (%2$s) IS NOT NULL LIMIT 1) s ON true'),
 ('empty-fact LEFT JOIN', 'SELECT count(*) FROM %1$s f LEFT JOIN dims_tovf b ON b.id = f.dim_id AND (%2$s) IS NOT NULL WHERE f.id + f.v < 0'),
 ('CTE LEFT JOIN', 'WITH c AS MATERIALIZED (SELECT id, (%2$s) AS x FROM dims_tovf b) SELECT count(*) FROM %1$s f LEFT JOIN c ON c.id = f.dim_id WHERE f.id + f.v < 0'),
 ('Top-N CASE SubPlan', 'SELECT f.id, CASE WHEN f.id = 20000 THEN f.dim_id NOT IN (SELECT CASE WHEN (%2$s) IS NOT NULL THEN 1 ELSE 2 END FROM dims_tovf b) END FROM %1$s f ORDER BY f.id LIMIT 3')) v(name, q),
 check_plan(t || ': ' || v.name || ' ' || e, format(v.q, t, e)) c;

SET client_min_messages = warning;
DROP SCHEMA runops CASCADE;
RESET ALL;
