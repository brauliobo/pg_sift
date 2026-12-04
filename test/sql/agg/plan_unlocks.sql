-- Plans the aggregate scan takes that it used to miss, each answering what the heap does: a shared CTE over a partitioned table with sift_col indexes on its partitions only, float8 and
-- char(n) group keys in parallel (a COUNT(DISTINCT) by them stays in one process), the spill of several keys and of ROLLUP priced, the index of the
-- right order picked among two, and a varchar dimension of a scope. Every check prints t.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET jit = off;
SET TimeZone = 'UTC';
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION pg_temp.plan_text(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE line text; out text := '';
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS off) ' || q LOOP out := out || line || E'\n'; END LOOP;
	RETURN out;
END $$;

CREATE FUNCTION pg_temp.total_cost(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE j json;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	RETURN (j->0->'Plan'->>'Total Cost')::float8;
END $$;

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual text; expected text;
BEGIN
	EXECUTE 'SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (' || q || ') r' INTO actual;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (' || q || ') r' INTO expected;
	SET LOCAL sift.enable_agg = on;
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;

-- 1. A MATERIALIZED CTE over a partitioned table whose partitions alone carry sift_col indexes is planned inline into the aggregate scan
CREATE TABLE pu_part (id int, grp int, at date, amount int) PARTITION BY RANGE (at);
CREATE TABLE pu_part_1 PARTITION OF pu_part FOR VALUES FROM ('2030-01-01') TO ('2030-07-01') WITH (autovacuum_enabled = false);
CREATE TABLE pu_part_2 PARTITION OF pu_part FOR VALUES FROM ('2030-07-01') TO ('2031-01-01') WITH (autovacuum_enabled = false);
INSERT INTO pu_part SELECT g, g % 9, date '2030-01-01' + (g % 360), g % 100 FROM generate_series(1, 30000) g;
CREATE INDEX pu_part_1_sift ON pu_part_1 USING sift_col (id, grp, at, amount);
CREATE INDEX pu_part_2_sift ON pu_part_2 USING sift_col (id, grp, at, amount);
ANALYZE pu_part;
SET sift.agg_force = on;
\set q_cte 'WITH c AS MATERIALIZED (SELECT grp, amount FROM pu_part WHERE at >= ''2030-02-01'') SELECT grp, sum(amount) FROM c GROUP BY grp'
SELECT pg_temp.plan_text(:'q_cte') ~ 'Sift Aggregate' AND pg_temp.plan_text(:'q_cte') !~ 'CTE Scan' AS partitioned_cte_inline_plan;
SELECT pg_temp.same(:'q_cte') AS partitioned_cte_inline_parity;
RESET sift.agg_force;

-- 2. float8 (NaN, -0, +0, NULL) and char(n) group keys run in parallel workers, also beside a pushed condition on an InitPlan value; COUNT(DISTINCT) by such a key stays in one process
CREATE TABLE pu_keys (id int, f float8, c char(4), grp int, amount int) WITH (autovacuum_enabled = false);
INSERT INTO pu_keys
SELECT g, CASE g % 9 WHEN 0 THEN 'NaN' WHEN 1 THEN -0.0 WHEN 2 THEN 0.0 WHEN 3 THEN NULL ELSE (g % 17) * 0.25 END, CASE WHEN g % 11 = 0 THEN NULL ELSE 'k' || (g % 4) END,
	g % 13, g % 100
-- 37 granules of 8192 rows: both workers get units, and the -0 and +0 keys fall in granules of different workers
FROM generate_series(1, 300000) g;
CREATE INDEX pu_keys_sift ON pu_keys USING sift_col (id, f, c, grp, amount);
ANALYZE pu_keys;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET sift.agg_force = on;
SELECT pg_temp.plan_text('SELECT f + 0.0 AS f, count(*), sum(amount) FROM pu_keys GROUP BY f') ~ 'Parallel Custom Scan \(Sift Aggregate\)' AS float_key_parallel_plan;
SELECT pg_temp.same('SELECT f + 0.0 AS f, count(*), sum(amount) FROM pu_keys GROUP BY f') AS float_key_parallel_parity;
SELECT pg_temp.plan_text('SELECT c, count(*), sum(amount) FROM pu_keys GROUP BY c') ~ 'Parallel Custom Scan \(Sift Aggregate\)' AS bpchar_key_parallel_plan;
SELECT pg_temp.same('SELECT c, count(*), sum(amount) FROM pu_keys GROUP BY c') AS bpchar_key_parallel_parity;
SELECT pg_temp.plan_text('SELECT f + 0.0 AS f, count(DISTINCT grp) FROM pu_keys GROUP BY f') !~ 'Parallel' AS float_key_distinct_serial_plan;
SELECT pg_temp.same('SELECT f + 0.0 AS f, count(DISTINCT grp) FROM pu_keys GROUP BY f') AS float_key_distinct_parity;
\set q_initplan 'SELECT f + 0.0 AS f, count(*) FROM pu_keys WHERE amount < (SELECT max(id) % 100 FROM pu_keys WHERE id < 50) GROUP BY f'
SELECT pg_temp.same(:'q_initplan') AS initplan_key_parity;
RESET sift.agg_force;
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
SET max_parallel_workers_per_gather = 0;

-- 3. Groups of two keys that outgrow work_mem cost more than those that fit, by plain keys and by ROLLUP (the NDV of one key is not a bound on the groups of two)
CREATE TABLE pu_spill (a int, b int, v int) WITH (autovacuum_enabled = false);
INSERT INTO pu_spill SELECT g % 1000, g / 1000, g % 10 FROM generate_series(1, 50000) g;
CREATE INDEX pu_spill_sift ON pu_spill USING sift_col (a, b, v);
ANALYZE pu_spill;
SET work_mem = '64kB';
SELECT pg_temp.plan_text('SELECT a, b, sum(v) FROM pu_spill GROUP BY a, b') ~ 'Sift Aggregate' AS two_keys_spill_plan,
	pg_temp.plan_text('SELECT a, b, sum(v) FROM pu_spill GROUP BY ROLLUP (a, b)') ~ 'Sift Aggregate' AS rollup_spill_plan;
CREATE TEMP TABLE pu_small AS SELECT pg_temp.total_cost('SELECT a, b, sum(v) FROM pu_spill GROUP BY a, b') AS keys, pg_temp.total_cost('SELECT a, b, sum(v) FROM pu_spill GROUP BY ROLLUP (a, b)') AS rollup;
SET work_mem = '1GB';
SELECT pg_temp.total_cost('SELECT a, b, sum(v) FROM pu_spill GROUP BY a, b') < keys AS two_keys_spill_priced,
	pg_temp.total_cost('SELECT a, b, sum(v) FROM pu_spill GROUP BY ROLLUP (a, b)') < rollup AS rollup_spill_priced
FROM pu_small;
RESET work_mem;
DROP TABLE pu_small;

-- 4. Of two indexes, the Top-N takes the one sorted by its keys, whichever PostgreSQL lists first; a window, DISTINCT ON and a streaming aggregate over them answer as the heap does
CREATE TABLE pu_ord (id int, grp int, at timestamptz, amount int) WITH (autovacuum_enabled = false);
INSERT INTO pu_ord SELECT g, g % 50, timestamptz '2030-01-01' + ((g * 7919) % 100000) * interval '1 minute', g % 100 FROM generate_series(1, 50000) g;
CREATE INDEX pu_ord_by_grp ON pu_ord USING sift_col (id, grp, at, amount) WITH (key_order = 'grp, at');
CREATE INDEX pu_ord_by_id ON pu_ord USING sift_col (id, grp, at, amount) WITH (key_order = 'id');
ANALYZE pu_ord;
SET sift.agg_force = on;
\set q_win 'SELECT grp, at, row_number() OVER (PARTITION BY grp ORDER BY at) FROM pu_ord'
\set q_don 'SELECT DISTINCT ON (grp) grp, at, amount FROM pu_ord ORDER BY grp, at'
\set q_stream 'SELECT grp, sum(amount) FROM pu_ord GROUP BY grp'
\set q_topn 'SELECT id, at FROM pu_ord ORDER BY grp, at LIMIT 5'
SELECT pg_temp.plan_text(:'q_topn') ~ 'Index: pu_ord_by_grp' AS topn_ordered_index;
SELECT pg_temp.same(:'q_win') AND pg_temp.same(:'q_don') AND pg_temp.same(:'q_stream') AND pg_temp.same(:'q_topn') AS ordered_index_parity;
RESET sift.agg_force;

-- 5. The summaries of a scope group by a varchar column of its facts as by a text one
CREATE TABLE pu_pairs (entity_id int NOT NULL, group_id int NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX pu_pairs_key ON pu_pairs (entity_id, group_id);
CREATE INDEX pu_pairs_journal ON pu_pairs USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');
INSERT INTO pu_pairs SELECT e, 1 + (e - 1) / 30 FROM generate_series(1, 120) e;
CREATE TABLE pu_facts (id int PRIMARY KEY, entity_id int NOT NULL, code varchar(8), at timestamp NOT NULL, amount float8) WITH (autovacuum_enabled = false);
INSERT INTO pu_facts SELECT i, 1 + (i % 120), CASE WHEN i % 23 = 0 THEN NULL ELSE 'c' || (i % 6) END, TIMESTAMP '2030-01-01' + i * interval '10 minutes', (i % 41) * 0.5
FROM generate_series(1, 12000) i;
CREATE INDEX pu_facts_scope ON pu_facts USING sift_col (id, entity_id, code, at, amount)
	WITH (key_order = 'entity_id, at', scope = 'group_id: entity_id -> pu_pairs(entity_id, group_id)', track_changes = 'ctid');
ANALYZE pu_pairs, pu_facts;
\set q_scope_group 'SELECT f.code, count(*), sum(f.amount) FROM pu_facts f JOIN pu_pairs g ON g.entity_id = f.entity_id WHERE g.group_id = 3 GROUP BY f.code'
SELECT pg_temp.plan_text(:'q_scope_group') ~ 'Sift Scope Summary' AS varchar_scope_dim_plan;
SELECT pg_temp.same(:'q_scope_group') AS varchar_scope_dim_parity;

DROP TABLE pu_part, pu_keys, pu_spill, pu_ord, pu_facts, pu_pairs;
