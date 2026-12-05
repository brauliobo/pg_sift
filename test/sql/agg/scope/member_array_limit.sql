-- ScopeScan reads members whose array would exceed the array allocation limit through the hash of their weights
-- (when work_mem holds them), and accounts for !attbyval member bytes against work_mem.
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE scope_pairs (member text NOT NULL, grp_id int NOT NULL, PRIMARY KEY (grp_id, member)) WITH (autovacuum_enabled = false);
CREATE TABLE fact_items (id int PRIMARY KEY, member text NOT NULL, kind int NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
WITH pad AS (SELECT repeat('a', 16378) AS p)
INSERT INTO fact_items SELECT i,
	CASE WHEN i <= 20 THEN p || lpad((1 + i % 4)::text, 6, '0') ELSE 'm' || (i % 50) END,
	i % 3, i % 17
FROM pad, generate_series(1, 400) i;
CREATE INDEX fact_items_col ON fact_items USING sift_col (id, member, kind, amount)
WITH (scope = 'grp_id: member -> scope_pairs(member, grp_id)');

-- 32 x 16 KB text members (~512 KB total) for grp_id = 1; small members for grp_id = 2.
WITH pad AS (SELECT repeat('a', 16378) AS p)
INSERT INTO scope_pairs SELECT p || lpad(i::text, 6, '0'), 1 FROM pad, generate_series(1, 32) i;
INSERT INTO scope_pairs VALUES ('m1', 2), ('m2', 2);
ANALYZE fact_items, scope_pairs;

SET random_page_cost = 100;
SET seq_page_cost = 1000;

CREATE FUNCTION pg_temp.plan_info(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	RETURN coalesce(jsonb_path_query_first(p, '$.**."Custom Plan Provider"') #>> '{}', '') || '|' ||
		coalesce(jsonb_path_query_first(p, '$.**."Scope Source"') #>> '{}', '') || '|' ||
		coalesce(jsonb_path_query_first(p, '$.**."Scope Fallback"') #>> '{}', '');
END $$;

CREATE FUNCTION pg_temp.same_rows(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	EXECUTE 'SELECT coalesce(string_agg(t::text, ''|'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(string_agg(t::text, ''|'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO b;
	RESET sift.enable_agg;
	RETURN a = b;
END $$;

\set q_big 'SELECT kind, count(*), sum(amount) FROM fact_items f JOIN scope_pairs p USING (member) WHERE p.grp_id = 1 AND f.kind = 1 GROUP BY kind'
\set q_small 'SELECT kind, count(*), sum(amount) FROM fact_items f JOIN scope_pairs p USING (member) WHERE p.grp_id = 2 AND f.kind = 1 GROUP BY kind'

-- 1. Members past the array allocation limit, with ample work_mem: the member scan reads them through their weights.
SET work_mem = '64MB';
SET sift.test_limits = 'scope_member_array_max=262144';
SELECT pg_temp.plan_info(:'q_big') AS array_limit_plan, pg_temp.same_rows(:'q_big') AS array_limit_parity;
-- 2. Small-member group still uses Member scan.
SELECT pg_temp.plan_info(:'q_small') AS small_plan, pg_temp.same_rows(:'q_small') AS small_parity;

-- 3. Exact !attbyval member_bytes() triggers work_mem fallback even with default array limit.
RESET sift.test_limits;
SET work_mem = '64kB';
SELECT pg_temp.plan_info(:'q_big') AS work_mem_plan, pg_temp.same_rows(:'q_big') AS work_mem_parity;

DROP TABLE fact_items, scope_pairs;
