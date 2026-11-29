-- A denormalised copy (the facts once for each tenant of their id) is read with the tenant bound by a parameter: a prepared statement (custom plans, then the generic plan from the sixth execution) or a driver's Bind. The generic plan
-- prices the equality like any bound key (the rows of an average key; PostgreSQL's estimate), and on a copy partitioned by the key the scan reads the one partition the parameter
-- selects when it starts, priced as one partition of the average size, not as all of them. Plans and rows only: answers equal the normal plan's,
-- and a prepared statement on the partitioned copy takes its generic plan like one on the single copy.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
-- Format 1: the statements of agg/scope/param_plan on Format 1 indexes. The single copy is one unit of all its rows: the cubes of the unit answer the sums and counts by kind (the price
-- credits the rows they answer), and the other classes decode the whole unit for any tenant, which the normal plan matches at the rows of an average tenant and keeps.
SET sift.test_create_format1 = on;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE facts (id bigserial PRIMARY KEY, dim_a_id int NOT NULL, created_at timestamptz NOT NULL, kind smallint NOT NULL, amount numeric(8,2) NOT NULL)
	WITH (autovacuum_enabled = false);
CREATE INDEX ON facts (dim_a_id);
-- 260 ids of 100 facts each: ids 1..150 are in tenant 1 (large), 151..180 in tenant 2, 181..183 in tenant 3 (small), tenants 4..9 hold one id each,
-- id 1 is also in tenant 2 and id 151 in tenant 3 (two keys), ids 241..260 are in no tenant
INSERT INTO facts (dim_a_id, created_at, kind, amount)
SELECT 1 + i % 260, timestamptz '2026-01-01' + (i * 37 % 8760) * interval '1 hour', i % 7, (i * 13 % 1000)::numeric / 10 FROM generate_series(1, 26000) i;
CREATE TABLE pairs (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (tenant_id, dim_a_id)) WITH (autovacuum_enabled = false);
INSERT INTO pairs SELECT m, 1 FROM generate_series(1, 150) m;
INSERT INTO pairs SELECT m, 2 FROM generate_series(151, 180) m;
INSERT INTO pairs SELECT m, 3 FROM generate_series(181, 183) m;
INSERT INTO pairs SELECT 190 + t, t FROM generate_series(4, 9) t;
INSERT INTO pairs VALUES (1, 2), (151, 3);
SET client_min_messages = warning;
-- the copy as a single table and as a list partition by tenant, one sift_col index each (one for each partition)
CREATE TABLE copy_single (tenant_id int NOT NULL, id bigint NOT NULL, dim_a_id int NOT NULL, created_at timestamptz NOT NULL, kind smallint NOT NULL, amount numeric(8,2) NOT NULL);
INSERT INTO copy_single SELECT p.tenant_id, f.id, f.dim_a_id, f.created_at, f.kind, f.amount FROM facts f JOIN pairs p USING (dim_a_id) ORDER BY p.tenant_id, f.created_at;
CREATE INDEX ON copy_single USING sift_col (tenant_id, id, dim_a_id, created_at, kind, amount) WITH (key_order = 'tenant_id, created_at');
CREATE TABLE copy_parts (tenant_id int NOT NULL, id bigint NOT NULL, dim_a_id int NOT NULL, created_at timestamptz NOT NULL, kind smallint NOT NULL, amount numeric(8,2) NOT NULL) PARTITION BY LIST (tenant_id);
SELECT format('CREATE TABLE copy_parts_p%1$s PARTITION OF copy_parts FOR VALUES IN (%1$s)', t) FROM generate_series(1, 9) t \gexec
INSERT INTO copy_parts SELECT p.tenant_id, f.id, f.dim_a_id, f.created_at, f.kind, f.amount FROM facts f JOIN pairs p USING (dim_a_id) ORDER BY p.tenant_id, f.created_at;
CREATE INDEX ON copy_parts USING sift_col (tenant_id, id, dim_a_id, created_at, kind, amount) WITH (key_order = 'created_at');
RESET client_min_messages;
SET synchronous_commit = on;
VACUUM (FREEZE, ANALYZE) copy_single, copy_parts;

CREATE FUNCTION plan_kind(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := 'normal';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN r := 'scan'; END IF;
	END LOOP;
	RETURN r;
END $$;

-- the cost of the top node of a plan
CREATE FUNCTION plan_cost(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN ' || q LOOP
		RETURN substring(l from 'cost=[0-9.]+\.\.([0-9.]+)')::float8;
	END LOOP;
END $$;

-- the partitions the scan reads when it runs, the rows against the literal statement planned without the scan
CREATE FUNCTION same_exec(stmt text, ref text) RETURNS TABLE (partitions_read int, vs_normal_plan bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || stmt LOOP
		IF l ~ 'Partitions Considered: \d+$' THEN partitions_read := substring(l from 'Partitions Considered: (\d+)$')::int; END IF;
	END LOOP;
	EXECUTE format('CREATE TEMP TABLE r_on ON COMMIT DROP AS %s', stmt);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE r_off ON COMMIT DROP AS %s', ref);
	RESET sift.enable_agg;
	vs_normal_plan := (SELECT count(*) FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) d);
	DROP TABLE r_on, r_off;
	RETURN NEXT;
END $$;

CREATE TABLE classes (n int PRIMARY KEY, class text, q text);
INSERT INTO classes VALUES
	(1, 'sum and count by kind', 'SELECT kind, count(*), sum(amount) FROM %1$s WHERE tenant_id = %2$s GROUP BY kind'),
	(2, 'distinct ids by month', 'SELECT date_trunc(''month'', created_at) AS m, count(DISTINCT dim_a_id) FROM %1$s WHERE tenant_id = %2$s GROUP BY 1'),
	(3, 'top 20 ids by sum', 'SELECT dim_a_id, sum(amount) AS s FROM %1$s WHERE tenant_id = %2$s GROUP BY 1 ORDER BY s DESC, dim_a_id LIMIT 20'),
	(4, 'latest 20', 'SELECT id, created_at, kind, amount FROM %1$s WHERE tenant_id = %2$s ORDER BY created_at DESC, id LIMIT 20');

-- one prepared statement per copy and class
SELECT format('PREPARE %s_%s (int) AS %s', t.copy, c.n, format(c.q, t.copy, '$1')) FROM (VALUES ('copy_single'), ('copy_parts')) t(copy), classes c ORDER BY 1 \gexec

-- generic plans: the scan for the large and the small tenant (the plan is made once, for any value), the same rows as the normal plan, and a price of the order of the custom plans'
SET plan_cache_mode = force_generic_plan;
SELECT t.copy, c.class, plan_kind(format('EXECUTE %s_%s (%s)', t.copy, c.n, v.tenant)) AS generic_plan, v.tenant,
       (SELECT vs_normal_plan FROM same_exec(format('EXECUTE %s_%s (%s)', t.copy, c.n, v.tenant), format(c.q, t.copy, v.tenant))) AS vs_normal_plan
FROM (VALUES ('copy_single'), ('copy_parts')) t(copy), classes c, (VALUES (1), (3)) v(tenant) ORDER BY 1, c.n, v.tenant;
SELECT t.copy, c.class,
       plan_cost(format('EXECUTE %s_%s (1)', t.copy, c.n)) <= 3 * plan_cost(format(c.q, t.copy, 1)) AS generic_price_of_the_custom_plan
FROM (VALUES ('copy_single'), ('copy_parts')) t(copy), classes c ORDER BY 1, c.n;

-- the partitioned copy reads the one partition the parameter selects
SELECT v.tenant, s.partitions_read, s.vs_normal_plan
FROM (VALUES (1), (2), (3), (99)) v(tenant),
     LATERAL same_exec(format('EXECUTE copy_parts_1 (%s)', v.tenant), format((SELECT q FROM classes WHERE n = 1), 'copy_parts', v.tenant)) s ORDER BY 1;

-- from the sixth execution PostgreSQL takes the generic plan when it is not dearer than the custom plans: the partitioned copy does, as the single one
SET plan_cache_mode = auto;
SELECT format('PREPARE auto_%s (int) AS %s', t.copy, format((SELECT q FROM classes WHERE n = 1), t.copy, '$1')) FROM (VALUES ('copy_single'), ('copy_parts')) t(copy) \gexec
DO $$ BEGIN FOR i IN 1..8 LOOP EXECUTE 'EXECUTE auto_copy_single (1)'; EXECUTE 'EXECUTE auto_copy_parts (1)'; END LOOP; END $$;
SELECT right(name, -5) AS copy, generic_plans > 0 AS takes_the_generic_plan FROM pg_prepared_statements WHERE name LIKE 'auto\_%' ORDER BY 1;
DEALLOCATE ALL;

-- a driver's Bind: the plan is made for the value
SELECT format(c.q, 'copy_parts', '$1') || ' ORDER BY 1' AS q FROM classes c WHERE c.n = 1 \gset
EXPLAIN (COSTS OFF) :q \bind 1 \g
:q \bind 3 \g
-- the plan for the value, as a driver's Bind makes it, without the `Replaces:` line PostgreSQL 19 prints for a scan a Result stands in for
CREATE FUNCTION bound_plan(q text, k int) RETURNS TABLE ("QUERY PLAN" text) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE 'EXPLAIN (COSTS OFF) ' || q USING k;
END $$;
SELECT * FROM bound_plan(:'q', 99) p WHERE "QUERY PLAN" !~ 'Replaces:';

DROP FUNCTION plan_kind(text), plan_cost(text), same_exec(text, text), bound_plan(text, int);
DROP TABLE classes, copy_single, copy_parts, facts, pairs;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift;
