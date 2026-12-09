-- A Sift Scope Scan runs in parallel workers with the keys of a generic plan (a parameter, CURRENT_DATE) that the leader evaluates and hands to them, with a
-- condition no key holds, a FILTER, a date_trunc group and a COUNT(DISTINCT); a scope of more than 4096 members keeps its member array, so the scan reads only
-- the granules of its members, in workers too. A Sift Aggregate whose lookup table is a MATERIALIZED CTE or an OFFSET 0 sub-select, which only the leader runs,
-- runs in workers. Every statement equals the scan without workers and the plan without Sift.
SET client_min_messages = warning;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=256';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE members (scope_id int NOT NULL, member_id int NOT NULL, deleted_at date) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX members_active ON members (scope_id, member_id) WHERE deleted_at IS NULL;
-- Scope 1 holds 6000 members in blocks of 500 (more than 4096, and granules of other members between the blocks); scope 2 holds 300.
INSERT INTO members SELECT 1, m, NULL FROM generate_series(1, 24000) m WHERE (m / 500) % 4 = 0;
INSERT INTO members SELECT 2, m, NULL FROM generate_series(1, 900, 3) m;
INSERT INTO members SELECT 1, m, DATE '2025-01-01' FROM generate_series(24001, 24200) m;
CREATE TABLE facts (id int PRIMARY KEY, member_id int NOT NULL, event_date date NOT NULL, kind int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, 1 + g * 7919 % 24000, DATE '2025-01-01' + g % 150, g % 7, g * 31 % 1000 FROM generate_series(1, 48000) g;
CREATE INDEX facts_col ON facts USING sift_col (id, member_id, event_date, kind, amount)
	WITH (key_order = 'member_id, event_date',
		  scope = 'scope_id: member_id -> members(member_id, scope_id) using members_active max_multiplicity(3)', rollup_columns = 'off');
CREATE TABLE groups (group_id int PRIMARY KEY, label text NOT NULL);
INSERT INTO groups SELECT k, 'group-' || k % 4 FROM generate_series(0, 6) k;
VACUUM (FREEZE, ANALYZE) members, facts, groups;

CREATE FUNCTION unsafe_label(text) RETURNS text LANGUAGE sql STABLE PARALLEL UNSAFE AS 'SELECT $1';

SET min_parallel_table_scan_size = 0;
SET random_page_cost = 100;
SET seq_page_cost = 1000;
SET max_parallel_workers_per_gather = 4;
SET sift.parallel_scan = on;

-- The Sift node of q, whether a node of it launched workers (a launch can fail while other sessions hold the workers: tried again), and whether its rows equal
-- those with no worker and those of the plan without Sift.
CREATE FUNCTION pg_temp.check(q text) RETURNS TABLE (node text, workers boolean, serial_parity boolean, heap_parity boolean) LANGUAGE plpgsql
SET max_parallel_workers_per_gather FROM CURRENT SET sift.enable_agg FROM CURRENT AS $$
DECLARE plan jsonb; par text; ser text; heap text;
BEGIN
	FOR i IN 1..20 LOOP
		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO plan;
		workers := jsonb_path_exists(plan, 'strict $.** ? (@."Workers Launched" >= 1)');
		EXIT WHEN workers OR NOT jsonb_path_exists(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Scan" || @."Workers Planned" >= 1)');
		PERFORM pg_sleep(0.2);
	END LOOP;
	node := jsonb_path_query_first(plan, 'strict $.**."Custom Plan Provider" ? (@ starts with "Sift")') #>> '{}';
	EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (%s) r', q) INTO par;
	SET LOCAL max_parallel_workers_per_gather = 0;
	EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (%s) r', q) INTO ser;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (%s) r', q) INTO heap;
	serial_parity := par IS NOT DISTINCT FROM ser;
	heap_parity := par IS NOT DISTINCT FROM heap;
	RETURN NEXT;
END $$;

-- 1. Sift Scope Scan: the forms that ran in the leader alone now launch workers.
SELECT tag, c.* FROM (VALUES
	('large_scope', 'SELECT f.kind, count(*), sum(f.amount), avg(f.amount) FROM facts f JOIN members m ON m.member_id = f.member_id WHERE m.scope_id = 1 AND m.deleted_at IS NULL AND f.id > 0 GROUP BY f.kind'),
	('min_max', 'SELECT f.kind, count(f.amount), min(f.amount), max(f.amount) FROM facts f JOIN members m ON m.member_id = f.member_id WHERE m.scope_id = 1 AND m.deleted_at IS NULL AND f.id > 0 GROUP BY f.kind'),
	('vqual_filter_trunc_distinct', 'SELECT date_trunc(''month'', f.event_date) AS month, count(*) FILTER (WHERE f.kind = 2), count(DISTINCT f.kind), count(DISTINCT f.amount), sum(f.amount) FROM facts f JOIN members m ON m.member_id = f.member_id WHERE m.scope_id = 1 AND m.deleted_at IS NULL AND f.amount % 7 <> 3 GROUP BY 1'),
	('distinct_fused_filter', 'SELECT count(DISTINCT f.kind) FILTER (WHERE f.amount < 500), count(DISTINCT f.kind) FILTER (WHERE f.amount >= 500), count(DISTINCT f.event_date) FILTER (WHERE f.kind = 1), count(DISTINCT f.event_date) FILTER (WHERE f.kind = 2) FROM facts f JOIN members m ON m.member_id = f.member_id WHERE m.scope_id = 1 AND m.deleted_at IS NULL AND f.id > 0'),
	('distinct_fused_filter_text', 'SELECT count(DISTINCT f.kind) FILTER (WHERE f.amount < 500), count(DISTINCT f.kind) FILTER (WHERE f.amount >= 500), count(DISTINCT f.amount::text) FROM facts f JOIN members m ON m.member_id = f.member_id WHERE m.scope_id = 1 AND m.deleted_at IS NULL AND f.id > 0'),
	('distinct_no_keys', 'SELECT count(DISTINCT f.event_date), count(DISTINCT f.kind), count(*) FROM facts f JOIN members m ON m.member_id = f.member_id WHERE m.scope_id = 1 AND m.deleted_at IS NULL AND f.id > 0'),
	('current_date', 'SELECT f.kind, count(*), sum(f.amount) FROM facts f JOIN members m ON m.member_id = f.member_id WHERE m.scope_id = 1 AND m.deleted_at IS NULL AND f.event_date < CURRENT_DATE - 300 AND f.id > 0 GROUP BY f.kind')
) v(tag, q), LATERAL pg_temp.check(q) c ORDER BY tag;

-- 2. A generic plan: the parameters and CURRENT_DATE are keys of the scan that the leader evaluates for its workers. Its rows equal those with no worker and
-- those of the statement with the values written, without Sift; scope 2, and a date past every row, leave too few granules to share with workers.
SET plan_cache_mode = force_generic_plan;
PREPARE by_kind(int, date) AS SELECT f.kind, count(*) AS n, sum(f.amount), count(DISTINCT f.event_date) AS days FROM facts f JOIN members m ON m.member_id = f.member_id
	WHERE m.scope_id = $1 AND m.deleted_at IS NULL AND f.event_date >= $2 AND f.event_date < CURRENT_DATE AND f.id > 0 GROUP BY f.kind;
CREATE FUNCTION pg_temp.check_prepared(scope_id int, since date, shares boolean) RETURNS TABLE (node text, workers boolean, serial_parity boolean, heap_parity boolean) LANGUAGE plpgsql
SET max_parallel_workers_per_gather FROM CURRENT SET sift.enable_agg FROM CURRENT AS $$
DECLARE plan jsonb; args text := format('(%s, %L::date)', scope_id, since); par text; ser text; heap text;
BEGIN
	FOR i IN 1..20 LOOP
		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) EXECUTE by_kind' || args INTO plan;
		workers := jsonb_path_exists(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Scan" && @."Workers Launched" >= 1)');
		EXIT WHEN workers OR NOT shares;
		PERFORM pg_sleep(0.2);
	END LOOP;
	node := jsonb_path_query_first(plan, 'strict $.**."Custom Plan Provider" ? (@ starts with "Sift")') #>> '{}';
	EXECUTE 'CREATE TEMP TABLE rows_par AS EXECUTE by_kind' || args;
	SET LOCAL max_parallel_workers_per_gather = 0;
	EXECUTE 'CREATE TEMP TABLE rows_ser AS EXECUTE by_kind' || args;
	SET LOCAL sift.enable_agg = off;
	CREATE TEMP TABLE rows_heap AS SELECT f.kind, count(*) AS n, sum(f.amount), count(DISTINCT f.event_date) AS days FROM facts f JOIN members m ON m.member_id = f.member_id
		WHERE m.scope_id = check_prepared.scope_id AND m.deleted_at IS NULL AND f.event_date >= since AND f.event_date < CURRENT_DATE AND f.id > 0 GROUP BY f.kind;
	SELECT string_agg(r::text, '|' ORDER BY r::text) FROM rows_par r INTO par;
	SELECT string_agg(r::text, '|' ORDER BY r::text) FROM rows_ser r INTO ser;
	SELECT string_agg(r::text, '|' ORDER BY r::text) FROM rows_heap r INTO heap;
	DROP TABLE rows_par, rows_ser, rows_heap;
	serial_parity := par IS NOT DISTINCT FROM ser;
	heap_parity := par IS NOT DISTINCT FROM heap;
	RETURN NEXT;
END $$;
SELECT tag, c.* FROM (VALUES ('param_large', 1, DATE '2025-03-01', true), ('param_small', 2, DATE '2025-02-01', false), ('param_no_rows', 1, DATE '2026-01-01', false))
	v(tag, s, d, shares), LATERAL pg_temp.check_prepared(s, d, shares) c ORDER BY tag;
RESET plan_cache_mode;

-- 3. EXPLAIN (SIFT), PostgreSQL 18 and later: the granules the workers read and why a scan stayed in one process. The member array of the large scope reads
-- the granules of its blocks; the hash of its weights, which a scope whose array passes its allocation limit reads through, reads them all.
CREATE FUNCTION pg_temp.scan_stats(q text) RETURNS TABLE (workers boolean, granules bigint, serial_because text) LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	IF current_setting('server_version_num')::int < 180000 THEN
		RETURN;
	END IF;
	FOR i IN 1..20 LOOP
		EXECUTE 'EXPLAIN (ANALYZE, SIFT, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO plan;
		workers := jsonb_path_exists(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Scan" && @."Workers Launched" >= 1)');
		EXIT WHEN workers OR current_setting('sift.parallel_scan')::bool = false OR current_setting('max_parallel_workers_per_gather')::int = 0;
		PERFORM pg_sleep(0.2);
	END LOOP;
	granules := (jsonb_path_query_first(plan, 'strict $.**."Granules Scanned"') #>> '{}')::bigint;
	serial_because := jsonb_path_query_first(plan, 'strict $.**."Serial Because"') #>> '{}';
	RETURN NEXT;
END $$;
\set q_large 'SELECT f.kind, count(*), sum(f.amount) FROM facts f JOIN members m ON m.member_id = f.member_id WHERE m.scope_id = 1 AND m.deleted_at IS NULL AND f.id > 0 GROUP BY f.kind'
-- A post-build part containing only nonmembers exercises the member array outside the scope summary.
INSERT INTO facts SELECT g, 1801 + g % 100, DATE '2025-05-01', g % 7, g % 1000 FROM generate_series(48001, 50048) g;
VACUUM (FREEZE, ANALYZE) facts;
CREATE TEMP TABLE stats AS SELECT 'array' AS path, * FROM pg_temp.scan_stats(:'q_large');
SET sift.test_limits = 'f2_granule_rows=256,scope_member_array_max=1024';
INSERT INTO stats SELECT 'hash', * FROM pg_temp.scan_stats(:'q_large');
SET sift.test_limits = 'f2_granule_rows=256';
SET sift.parallel_scan = off;
INSERT INTO stats SELECT 'serial', * FROM pg_temp.scan_stats(:'q_large');
SET sift.parallel_scan = on;
SET max_parallel_workers_per_gather = 0;
INSERT INTO stats SELECT 'no_workers', * FROM pg_temp.scan_stats(:'q_large');
SET max_parallel_workers_per_gather = 4;
SELECT current_setting('server_version_num')::int < 180000 OR (
	(SELECT workers AND serial_because IS NULL FROM stats WHERE path = 'array') AND (SELECT workers FROM stats WHERE path = 'hash') AND
	(SELECT a.granules < h.granules AND a.granules = s.granules FROM stats a, stats h, stats s WHERE a.path = 'array' AND h.path = 'hash' AND s.path = 'serial') AND
	(SELECT NOT workers AND serial_because = 'sift.parallel_scan is off' FROM stats WHERE path = 'serial') AND
	(SELECT NOT workers AND serial_because IS NULL FROM stats WHERE path = 'no_workers')) AS array_prunes_in_workers;

-- 4. Sift Aggregate with a lookup table only the leader runs: a MATERIALIZED CTE, an OFFSET 0 sub-select, a function restricted to the leader in it. A function
-- that is not parallel safe keeps the statement in one process.
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET seq_page_cost = 10000;
SET max_parallel_workers_per_gather = 2;
SET sift.test_agg_par_min_rows = 0;
SELECT tag, c.* FROM (VALUES
	('cte_materialized', 'WITH g AS MATERIALIZED (SELECT group_id, label FROM groups OFFSET 0) SELECT g.label, count(*), sum(f.amount) FROM facts f JOIN g ON g.group_id = f.kind GROUP BY g.label'),
	('cte_two_keys', 'WITH g AS MATERIALIZED (SELECT group_id, label FROM groups) SELECT g.label, f.event_date >= DATE ''2025-03-01'' AS late, count(*), min(f.amount), max(f.amount) FROM facts f JOIN g ON g.group_id = f.kind WHERE f.amount > 100 GROUP BY 1, 2'),
	('subquery_offset', 'SELECT g.label, count(*), sum(f.amount) FROM facts f JOIN (SELECT group_id, label FROM groups OFFSET 0) g ON g.group_id = f.kind GROUP BY g.label'),
	('cte_restricted', 'WITH g AS MATERIALIZED (SELECT group_id, CASE WHEN pg_backend_pid() > 0 THEN label END AS label FROM groups) SELECT g.label, count(*) FROM facts f JOIN g ON g.group_id = f.kind GROUP BY g.label'),
	('cte_unsafe', 'WITH g AS MATERIALIZED (SELECT group_id, unsafe_label(label) AS label FROM groups) SELECT g.label, count(*) FROM facts f JOIN g ON g.group_id = f.kind GROUP BY g.label')
) v(tag, q), LATERAL pg_temp.check(q) c ORDER BY tag;

-- The plan of a parallel node over a CTE, and EXPLAIN ANALYZE of it with every option: a worker starts no plan of the lookup table.
EXPLAIN (COSTS OFF)
WITH g AS MATERIALIZED (SELECT group_id, label FROM groups OFFSET 0) SELECT g.label, count(*), sum(f.amount) FROM facts f JOIN g ON g.group_id = f.kind GROUP BY g.label;
CREATE FUNCTION pg_temp.explain_runs(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE l text; n int := 0;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, BUFFERS) ' || q LOOP
		n := n + (l ~ 'CTE Scan on g')::int;
	END LOOP;
	RETURN n = 1;
END $$;
SELECT pg_temp.explain_runs('WITH g AS MATERIALIZED (SELECT group_id, label FROM groups OFFSET 0) SELECT g.label, count(*), sum(f.amount) FROM facts f JOIN g ON g.group_id = f.kind GROUP BY g.label') AS explain_analyze_verbose_buffers;

-- A sub-select whose plan starts workers runs below a node of one process: a Gather under the Gather of the node would start its workers twice. A CTE plan runs
-- apart, in the leader.
SET seq_page_cost = 1;
SET random_page_cost = 4;
\set q_sub 'SELECT f.kind, count(*), sum(f.amount) FROM facts f JOIN (SELECT member_id FROM members WHERE deleted_at IS NULL OFFSET 0) m ON m.member_id = f.member_id GROUP BY f.kind'
\set q_cte 'WITH m AS MATERIALIZED (SELECT member_id % 7 AS kind, count(*) AS n FROM members WHERE deleted_at IS NULL GROUP BY 1) SELECT m.n, count(*), sum(f.amount) FROM facts f JOIN m ON m.kind = f.kind GROUP BY m.n'
SELECT tag, c.* FROM (VALUES ('subquery_gather', :'q_sub'), ('cte_gather', :'q_cte')) v(tag, q), LATERAL pg_temp.check(q) c ORDER BY tag;
EXPLAIN (COSTS OFF) :q_sub;
EXPLAIN (COSTS OFF) :q_cte;

-- A sub-select or a CTE filtered by a hashed SubPlan whose plan starts workers: the SubPlan runs in the scan of the lookup table, below the node, so the node
-- runs in one process.
SET parallel_setup_cost = 0;
SET min_parallel_table_scan_size = 0;
ALTER TABLE groups SET (parallel_workers = 0);
\set q_sub_subplan 'SELECT g.label, count(*), sum(f.amount) FROM facts f JOIN (SELECT group_id, label FROM groups OFFSET 0) g ON g.group_id = f.kind WHERE g.group_id < 0 OR g.group_id IN (SELECT member_id % 7 FROM members WHERE deleted_at IS NULL) GROUP BY g.label'
\set q_cte_subplan 'WITH g AS MATERIALIZED (SELECT group_id, label FROM groups) SELECT g.label, count(*), sum(f.amount) FROM facts f JOIN g ON g.group_id = f.kind WHERE g.group_id < 0 OR g.group_id IN (SELECT member_id % 7 FROM members WHERE deleted_at IS NULL) GROUP BY g.label'
SELECT tag, c.serial_parity, c.heap_parity FROM (VALUES ('subquery_subplan', :'q_sub_subplan'), ('cte_subplan', :'q_cte_subplan')) v(tag, q), LATERAL pg_temp.check(q) c ORDER BY tag;
-- PostgreSQL 19 names and numbers sub-plans per kind (SubPlan any_1): the plans drop the name and number
CREATE FUNCTION pg_temp.plan(q text) RETURNS TABLE ("QUERY PLAN" text) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE 'EXPLAIN (COSTS OFF) ' || q;
END $$;
SELECT regexp_replace("QUERY PLAN", 'SubPlan ([a-z]+_)?\d+', 'SubPlan', 'g') AS "QUERY PLAN" FROM pg_temp.plan(:'q_sub_subplan');
SELECT regexp_replace("QUERY PLAN", 'SubPlan ([a-z]+_)?\d+', 'SubPlan', 'g') AS "QUERY PLAN" FROM pg_temp.plan(:'q_cte_subplan');
ALTER TABLE groups RESET (parallel_workers);

DROP TABLE facts, members, groups;
DROP FUNCTION unsafe_label(text);
