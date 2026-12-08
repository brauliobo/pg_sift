-- A parallel Sift Join Filter inside a correlated sub-select: the condition of the dimension reads an initplan of the outer row, so each rescan of the Gather reads the keys of the
-- dimension again into the shared filter (an outer row whose dimension rows are none, then one with rows, too). Every count is the heap's. A LIMIT stops the filter early: the Gather
-- shuts it down before its end, alone and in each rescan.
SET client_min_messages = warning;
SET jit = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE dim_a (id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_a SELECT i, CASE WHEN i <= 20 THEN 'a' WHEN i >= 480 THEN 'b' ELSE 'c' END FROM generate_series(1, 500) i;
CREATE TABLE facts (id int NOT NULL, dim_a_id int NOT NULL, counter_a int NOT NULL) WITH (autovacuum_enabled = false);
-- 13 granules of 8192 rows: the parallel scan has units to share
INSERT INTO facts SELECT i, 1 + ((i - 1) * 500) / 106496, i % 1000 FROM generate_series(1, 106496) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, counter_a) WITH (key_order = 'dim_a_id');
VACUUM (FREEZE, ANALYZE) dim_a, facts;

CREATE TEMP TABLE want AS
SELECT o.kind, (SELECT count(*) FROM facts f JOIN dim_a d ON d.id = f.dim_a_id WHERE d.kind = o.kind) AS n FROM (VALUES ('x'), ('a'), ('b'), ('a')) o(kind);
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
CREATE FUNCTION plan(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := ''; BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql LOOP
		r := r || l || E'\n';
	END LOOP;
	RETURN r;
END $$;
SELECT plan(q) ~ 'Parallel Custom Scan \(Sift Join Filter\)' AS parallel_filter
FROM (SELECT $$SELECT o.kind, (SELECT count(*) FROM (SELECT f.id FROM facts f JOIN dim_a d ON d.id = f.dim_a_id WHERE d.kind = (SELECT o.kind) OFFSET 0) s) FROM (VALUES ('x'), ('a'), ('b'), ('a')) o(kind)$$ AS q) x;
CREATE TEMP TABLE got AS
SELECT o.kind, (SELECT count(*) FROM (SELECT f.id FROM facts f JOIN dim_a d ON d.id = f.dim_a_id WHERE d.kind = (SELECT o.kind) OFFSET 0) s) AS n FROM (VALUES ('x'), ('a'), ('b'), ('a')) o(kind);
SELECT g.kind, g.n, g.n = w.n AS same FROM (SELECT row_number() OVER () rn, * FROM got) g JOIN (SELECT row_number() OVER () rn, * FROM want) w USING (rn) ORDER BY g.rn;
SET enable_nestloop = off;
SELECT plan(q) ~ 'Parallel Custom Scan \(Sift Join Filter\)' AS parallel_filter, (SELECT count(*) FROM (SELECT f.id FROM facts f JOIN dim_a d ON d.id = f.dim_a_id WHERE d.kind = 'a' LIMIT 5) s) AS limited
FROM (SELECT $$SELECT f.id FROM facts f JOIN dim_a d ON d.id = f.dim_a_id WHERE d.kind = 'a' LIMIT 5$$ AS q) x;
RESET enable_nestloop;
SELECT o.kind, (SELECT count(*) FROM (SELECT f.id FROM facts f JOIN dim_a d ON d.id = f.dim_a_id WHERE d.kind = (SELECT o.kind) LIMIT 3) s) AS limited
FROM (VALUES ('x'), ('a'), ('b'), ('a')) o(kind);

DROP FUNCTION plan(text);
DROP TABLE facts, dim_a;
