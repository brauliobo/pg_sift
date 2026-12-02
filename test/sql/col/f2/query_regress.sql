-- Fast regression suite for F2 query execution, preagg subtraction, parallel unnest, and planner rewrites.
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

-- ---------------------------------------------------------------------------
-- T-P0-15: SIFT_COLOP_IIN heap varattno vs index attno mapping & bounds
-- ---------------------------------------------------------------------------
CREATE TABLE iin_oob (
	pad1 int NOT NULL,
	pad2 int NOT NULL,
	pad3 int NOT NULL,
	label text COLLATE "C" NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO iin_oob
SELECT i, i, i, CASE i % 4 WHEN 0 THEN 'Foo' WHEN 1 THEN 'BAR' WHEN 2 THEN 'Baz' ELSE 'qux' END, i
FROM generate_series(1, 160) i;
-- varattno(label) = 4 > natts = 2, and column order is swapped vs heap.
CREATE INDEX iin_oob_idx ON iin_oob USING sift_col (val, label);
VACUUM (FREEZE, ANALYZE) iin_oob;

CREATE TABLE iin_swap (
	label text COLLATE "C" NOT NULL,
	tag text COLLATE "C" NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO iin_swap
SELECT CASE i % 4 WHEN 0 THEN 'Foo' WHEN 1 THEN 'BAR' WHEN 2 THEN 'Baz' ELSE 'qux' END, 't' || (i % 5)
FROM generate_series(1, 160) i;
-- varattno(label) = 1 maps to index attno 2 (tag is index attno 1).
CREATE INDEX iin_swap_idx ON iin_swap USING sift_col (tag, label);
VACUUM (FREEZE, ANALYZE) iin_swap;

CREATE FUNCTION pg_temp.check_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	a text;
	b text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'on', true);
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO b;
	RETURN a IS NOT DISTINCT FROM b;
END $$;

SELECT 'T-P0-15_oob_eq' AS test,
       pg_temp.check_parity($$SELECT count(*) FROM iin_oob WHERE lower(label) = 'foo'$$) AS ok;
SELECT 'T-P0-15_oob_any' AS test,
       pg_temp.check_parity($$SELECT count(*) FROM iin_oob WHERE lower(label) = ANY(ARRAY['foo', 'bar'])$$) AS ok;
SELECT 'T-P0-15_swap_eq' AS test,
       pg_temp.check_parity($$SELECT count(*) FROM iin_swap WHERE lower(label) = 'foo'$$) AS ok;
SELECT 'T-P0-15_swap_any' AS test,
       pg_temp.check_parity($$SELECT count(*) FROM iin_swap WHERE lower(label) = ANY(ARRAY['foo', 'bar'])$$) AS ok;

-- ---------------------------------------------------------------------------
-- T-P0-16: sift_preagg_v2_subtract with 2,048 rows x 35 JSONB array elements
-- ---------------------------------------------------------------------------
CREATE TABLE preagg_big_arr (
	id int PRIMARY KEY,
	dim1 int NOT NULL,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO preagg_big_arr
SELECT i, i % 4,
       jsonb_build_object(
           'items',
           (SELECT jsonb_agg(jsonb_build_object('code', 'c' || (j % 5), 'amt', j))
            FROM generate_series(1, 35) j)
       )
FROM generate_series(1, 2048) i;
CREATE INDEX preagg_big_arr_idx ON preagg_big_arr USING sift_col (id, dim1, doc)
	WITH (key_order = 'id', paths = 'doc.items[]{code text, amt int4}');
VACUUM (FREEZE, ANALYZE) preagg_big_arr;

-- Partial delete to trigger preagg delta subtraction, then delete all rows.
DELETE FROM preagg_big_arr WHERE id % 8 = 0;
VACUUM (INDEX_CLEANUP ON) preagg_big_arr;
SELECT 'T-P0-16_partial_del' AS test,
       pg_temp.check_parity($$SELECT dim1, count(*) FROM preagg_big_arr GROUP BY dim1$$)
   AND pg_temp.check_parity($$SELECT it.code, count(*), sum(it.amt) FROM preagg_big_arr f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(code text, amt int) GROUP BY it.code$$) AS ok;

DELETE FROM preagg_big_arr;
VACUUM (INDEX_CLEANUP ON) preagg_big_arr;
SELECT 'T-P0-16_all_del' AS test,
       pg_temp.check_parity($$SELECT dim1, count(*) FROM preagg_big_arr GROUP BY dim1$$)
   AND pg_temp.check_parity($$SELECT it.code, count(*), sum(it.amt) FROM preagg_big_arr f CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(code text, amt int) GROUP BY it.code$$) AS ok;

-- ---------------------------------------------------------------------------
-- T-P0-17: sparse_part.c bexc after granule 0 under Top-N bound pruning
-- ---------------------------------------------------------------------------
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.backend_cache_kb = 0;

CREATE TABLE sp_groups (
	id serial PRIMARY KEY,
	entity_id int NOT NULL,
	group_id int NOT NULL,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX sp_groups_cov ON sp_groups (group_id, entity_id) WHERE deleted_at IS NULL;
INSERT INTO sp_groups (entity_id, group_id)
SELECT e, CASE WHEN e = 1 THEN 1 ELSE 2 + (e % 20) END
FROM generate_series(1, 200) e;

CREATE TABLE sp_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	day_no int NOT NULL,
	doc jsonb NOT NULL,
	pad text NOT NULL
) WITH (autovacuum_enabled = false);
-- Part 1: 5 rows for entity 1 with score 600 (activates Top-5 bound = 600) + filler.
INSERT INTO sp_facts SELECT i, 1, i, '{"score": 600}'::jsonb, repeat('a', 200) FROM generate_series(1, 5) i;
INSERT INTO sp_facts SELECT 100 + i, 2 + (i % 99), 10 + i, '{"score": 10}'::jsonb, repeat('b', 200) FROM generate_series(1, 1200) i;
-- Part 2: 256 rows for entity 1 (4+ granules) with string variant exception "999999" in a later granule + filler.
INSERT INTO sp_facts
SELECT 2000 + i, 1, 2000 + i,
       CASE WHEN i = 150 THEN '{"score": "999999"}'::jsonb ELSE '{"score": 10}'::jsonb END,
       repeat('c', 200)
FROM generate_series(1, 256) i;
INSERT INTO sp_facts SELECT 3000 + i, 101 + (i % 100), 2300 + i, '{"score": 10}'::jsonb, repeat('d', 200) FROM generate_series(1, 700) i;

SET maintenance_work_mem = '512kB';
CREATE INDEX sp_facts_idx ON sp_facts USING sift_col (id, entity_id, day_no, doc, pad)
	WITH (key_order = 'day_no, entity_id', paths = 'doc.score int4',
	      scope = 'group_id: entity_id -> sp_groups(entity_id, group_id) using sp_groups_cov');
RESET maintenance_work_mem;
VACUUM (FREEZE, ANALYZE) sp_facts, sp_groups;

SELECT 'T-P0-17_sparse_bexc' AS test,
       pg_temp.check_parity($$
           SELECT f.id, (f.doc->>'score')::int AS sc
           FROM sp_facts f
           WHERE sift.in_scope('sp_facts_idx'::regclass, 'group_id', f.entity_id, 1::bigint)
           ORDER BY (f.doc->>'score')::int DESC NULLS LAST
           LIMIT 5
       $$) AS ok;

RESET sift.test_limits;
RESET sift.backend_cache_kb;

-- ---------------------------------------------------------------------------
-- T-P0-18b: rewrite.c unique_key collation & opclass check for COUNT(DISTINCT)
-- ---------------------------------------------------------------------------
CREATE TABLE uk_pat (
	k text NOT NULL,
	v int NOT NULL
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX uk_pat_uniq ON uk_pat (k text_pattern_ops);
CREATE INDEX uk_pat_col ON uk_pat USING sift_col (k, v);
INSERT INTO uk_pat VALUES ('a', 1), ('A', 2), ('b', 3);
VACUUM (FREEZE, ANALYZE) uk_pat;

SELECT 'T-P0-18b_pattern_ops' AS test,
       pg_temp.check_parity($$SELECT count(DISTINCT k) FROM uk_pat$$) AS ok;

SELECT EXISTS (SELECT 1 FROM pg_collation WHERE collprovider = 'i') AS has_icu \gset
\if :has_icu
CREATE COLLATION uk_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE uk_ci_tbl (k text COLLATE uk_ci NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX uk_ci_uniq ON uk_ci_tbl (k COLLATE "C");
CREATE INDEX uk_ci_col ON uk_ci_tbl USING sift_col (k, v);
INSERT INTO uk_ci_tbl VALUES ('a', 1), ('A', 2);
VACUUM (FREEZE, ANALYZE) uk_ci_tbl;
SELECT 'T-P0-18b_icu_ci' AS test,
       pg_temp.check_parity($$SELECT count(DISTINCT k) FROM uk_ci_tbl$$) AS ok;
DROP TABLE uk_ci_tbl;
DROP COLLATION uk_ci;
\else
SELECT 'T-P0-18b_icu_ci' AS test, true AS ok;
\endif

-- ---------------------------------------------------------------------------
-- T-P1-12a: scope_key_cte must not inline a CTE containing a SubLink
-- ---------------------------------------------------------------------------
CREATE TABLE cte_dim (tenant_id int NOT NULL, grp_id int NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE cte_sub (x int NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE cte_fact (id int PRIMARY KEY, tenant_id int NOT NULL, amt int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO cte_dim SELECT i, i % 5 FROM generate_series(1, 50) i;
INSERT INTO cte_sub SELECT i FROM generate_series(1, 20) i;
INSERT INTO cte_fact SELECT i, 1 + (i % 50), i FROM generate_series(1, 400) i;
CREATE INDEX cte_fact_idx ON cte_fact USING sift_col (id, tenant_id, amt);
VACUUM (FREEZE, ANALYZE) cte_dim, cte_sub, cte_fact;

CREATE FUNCTION pg_temp.plan_has(q text, pat text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	p text := '';
	l text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		p := p || l || E'\n';
	END LOOP;
	RETURN p ~ pat;
END $$;

SELECT 'T-P1-12a_cte_sublink_not_inlined' AS test,
       pg_temp.plan_has($$
           WITH keys AS (
               SELECT d.tenant_id FROM cte_dim d
               WHERE d.grp_id = 1 AND EXISTS (SELECT 1 FROM cte_sub s WHERE s.x = d.tenant_id)
           )
           SELECT count(*) FROM cte_fact WHERE tenant_id IN (SELECT tenant_id FROM keys)
           UNION ALL
           SELECT count(*) FROM cte_fact WHERE tenant_id IN (SELECT tenant_id FROM keys)
       $$, 'CTE Scan on keys')
   AND pg_temp.check_parity($$
           WITH keys AS (
               SELECT d.tenant_id FROM cte_dim d
               WHERE d.grp_id = 1 AND EXISTS (SELECT 1 FROM cte_sub s WHERE s.x = d.tenant_id)
           )
           SELECT count(*) FROM cte_fact WHERE tenant_id IN (SELECT tenant_id FROM keys)
           UNION ALL
           SELECT count(*) FROM cte_fact WHERE tenant_id IN (SELECT tenant_id FROM keys)
       $$) AS ok;

-- ---------------------------------------------------------------------------
-- T-P1-12b: pk_strip col_use_walker qstack alignment for outer RTE_JOIN alias vars
-- ---------------------------------------------------------------------------
CREATE TABLE pk_ent (ent_id int PRIMARY KEY, extra int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pk_ent VALUES (1, 10), (2, 20), (3, 30);
CREATE TABLE pk_a (k int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO pk_a VALUES (1), (2);
CREATE TABLE pk_b (k int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO pk_b VALUES (1), (3);
CREATE TABLE pk_c (k int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO pk_c VALUES (1), (4);
CREATE TABLE pk_fact (fid int PRIMARY KEY, ent_id int NOT NULL REFERENCES pk_ent(ent_id), v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pk_fact SELECT i, 1 + (i % 3), i FROM generate_series(1, 300) i;
CREATE INDEX pk_fact_idx ON pk_fact USING sift_col (fid, ent_id, v);
CREATE TABLE pk_t1 (c1 int PRIMARY KEY, c2 int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pk_t1 VALUES (1, 1), (2, 2);
CREATE TABLE pk_t2 (c1 int PRIMARY KEY, c2 int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pk_t2 VALUES (1, 1), (2, 2);
CREATE TABLE pk_t3 (c1 int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO pk_t3 VALUES (1);
VACUUM (FREEZE, ANALYZE) pk_ent, pk_a, pk_b, pk_c, pk_fact, pk_t1, pk_t2, pk_t3;

-- Outer RTE 5 is (a FULL JOIN b USING k); inner EXISTS RTE 5 is ((t3 JOIN t1) JOIN t2 USING c2) whose alias var points to t1.c2 (varno 2 = pk_ent).
-- With proper qstack slicing, pk_ent is cleanly stripped from the plan and parity holds.
SELECT 'T-P1-12b_pk_strip_outer_join_alias' AS test,
       NOT pg_temp.plan_has($$
           SELECT count(*)
           FROM pk_fact f, pk_ent e, ((pk_a a FULL JOIN pk_b b USING (k)) FULL JOIN pk_c c USING (k))
           WHERE f.ent_id = e.ent_id
             AND EXISTS (SELECT 1 FROM (pk_t3 t3 JOIN pk_t1 t1 ON true) JOIN pk_t2 t2 USING (c2) WHERE c2 = k)
       $$, 'Seq Scan on pk_ent')
   AND pg_temp.check_parity($$
           SELECT count(*)
           FROM pk_fact f, pk_ent e, ((pk_a a FULL JOIN pk_b b USING (k)) FULL JOIN pk_c c USING (k))
           WHERE f.ent_id = e.ent_id
             AND EXISTS (SELECT 1 FROM (pk_t3 t3 JOIN pk_t1 t1 ON true) JOIN pk_t2 t2 USING (c2) WHERE c2 = k)
       $$) AS ok;

-- ---------------------------------------------------------------------------
-- T-P1-12c: scope cube unit suite (includes binned/unbinned merge behavior)
-- ---------------------------------------------------------------------------
SELECT 'T-P1-12c_scope_cube_unit' AS test,
       sift._test_scope_summary('cube', 1) LIKE '%failures=0' AS ok;

-- ---------------------------------------------------------------------------
-- T-P0-18a: par_gen.c non-int/non-text dim join keys (uuid, float8, numeric)
-- ---------------------------------------------------------------------------
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET parallel_setup_cost = 100000;
SET parallel_tuple_cost = 100000;
SET max_parallel_workers_per_gather = 2;
SET work_mem = '64MB';

CREATE TABLE pu_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	kf8 float8 NOT NULL,
	knum numeric(10,2) NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO pu_facts
SELECT i, i % 4, (i % 4) + 1.5, ((i % 4) + 1.25)::numeric(10,2),
       jsonb_build_object('alpha_10', (i % 7) + 0.5, 'beta_20', (i % 5) + 1.0)
FROM generate_series(1, 16000) i;
CREATE INDEX pu_facts_idx ON pu_facts USING sift_col (id, entity_id, kf8, knum, metrics)
	WITH (paths = 'metrics.* float8');
VACUUM (FREEZE, ANALYZE) pu_facts;

CREATE TABLE pu_dim_uuid (entity_id int NOT NULL, kuuid uuid NOT NULL, cat_id int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pu_dim_uuid VALUES
	(0, md5('alpha')::uuid, 100),
	(1, md5('beta')::uuid,  200),
	(2, md5('alpha')::uuid, 300),
	(3, md5('beta')::uuid,  400);
CREATE TABLE pu_dim_f8 (kf8 float8 NOT NULL, code text NOT NULL, cat_id int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pu_dim_f8 VALUES (1.5, 'alpha', 101), (2.5, 'beta', 202), (3.5, 'alpha', 303), (4.5, 'beta', 404);
CREATE TABLE pu_dim_num (knum numeric(10,2) NOT NULL, code text NOT NULL, cat_id int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pu_dim_num VALUES (1.25, 'alpha', 101), (2.25, 'beta', 202), (3.25, 'alpha', 303), (4.25, 'beta', 404);
ANALYZE pu_dim_uuid, pu_dim_f8, pu_dim_num;

SELECT 'T-P0-18a_float8_join' AS test,
       pg_temp.check_parity($$
           SELECT f.entity_id, km.cat_id, count(*)
           FROM pu_facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
           LEFT JOIN pu_dim_f8 km ON km.kf8 = f.kf8 AND km.code = split_part(kv.key, '_', 1)
           GROUP BY 1, 2
       $$) AS ok;

SELECT 'T-P0-18a_numeric_join' AS test,
       pg_temp.check_parity($$
           SELECT f.entity_id, km.cat_id, count(*)
           FROM pu_facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
           LEFT JOIN pu_dim_num km ON km.knum = f.knum AND km.code = split_part(kv.key, '_', 1)
           GROUP BY 1, 2
       $$) AS ok;

SELECT 'T-P0-18a_uuid_join' AS test,
       pg_temp.check_parity($$
           SELECT f.entity_id, km.cat_id, count(*)
           FROM pu_facts f CROSS JOIN LATERAL jsonb_each_text(f.metrics) kv
           LEFT JOIN pu_dim_uuid km ON km.entity_id = f.entity_id AND km.kuuid = md5(split_part(kv.key, '_', 1))::uuid
           GROUP BY 1, 2
       $$) AS ok;

RESET seq_page_cost;
RESET random_page_cost;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET max_parallel_workers_per_gather;
RESET work_mem;

DROP TABLE pu_facts, pu_dim_uuid, pu_dim_f8, pu_dim_num;
DROP TABLE pk_fact, pk_ent, pk_a, pk_b, pk_c, pk_t1, pk_t2, pk_t3;
DROP TABLE cte_fact, cte_dim, cte_sub;
DROP TABLE uk_pat;
DROP TABLE sp_facts, sp_groups;
DROP TABLE preagg_big_arr;
DROP TABLE iin_oob, iin_swap;
DROP EXTENSION pg_sift_test, pg_sift;
