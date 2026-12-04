-- Planning a lookup reads no block of a sift_col index for its projections: equalities on every column of a unique index (a primary key) leave the sort projections out, and
-- whether the index has a projection is read from the registry in shared memory, which creating and dropping one updates. A lookup a projection serves still takes it.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE pl (id int PRIMARY KEY, k int4, v int4) WITH (autovacuum_enabled = off);
INSERT INTO pl SELECT i, (i::int8 * 7919 % 100003)::int, i % 50 FROM generate_series(1, 20000) i;
CREATE INDEX pl_idx ON pl USING sift_col (v, k) WITH (key_order = 'v');
VACUUM (FREEZE, ANALYZE) pl;

CREATE FUNCTION pl_fetched() RETURNS int8 LANGUAGE sql AS $$ SELECT pg_stat_get_xact_blocks_fetched('pl_idx'::regclass) $$;

CREATE FUNCTION pl_plans(q text) RETURNS int8 LANGUAGE plpgsql AS $$
DECLARE before int8 := pl_fetched();
BEGIN
	FOR i IN 1..20 LOOP EXECUTE 'EXPLAIN (COSTS OFF) ' || format(q, i); END LOOP;
	RETURN pl_fetched() - before;
END $$;

CREATE FUNCTION pl_proj(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; seen bool := false;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP seen := seen OR l ~ 'Sift Projection Scan'; END LOOP;
	RETURN seen;
END $$;

PREPARE pl_get(int) AS SELECT id, k, v FROM pl WHERE id = $1;
SET plan_cache_mode = force_custom_plan;
EXPLAIN (COSTS OFF) SELECT * FROM pl WHERE id = 0;

-- no projection: neither the primary key lookup nor another lookup reads the index to plan
SELECT pl_plans('SELECT * FROM pl WHERE id = %s') AS pk_blocks, pl_plans('SELECT * FROM pl WHERE id + 0 = %s') AS lookup_blocks;
BEGIN;
SELECT pl_fetched() AS before \gset
EXECUTE pl_get(7);
EXECUTE pl_get(19999);
SELECT pl_fetched() - :before AS execute_blocks;
COMMIT;

-- a projection: a lookup on its leading column takes it, the primary key lookup still reads nothing to plan and gives the row of the heap
SELECT sift.create_projection('pl_idx', 'by_k', 'ORDER BY k, v');
SELECT pl_proj('SELECT k, v FROM pl WHERE k = 15838') AS lookup_takes_projection, pl_plans('SELECT * FROM pl WHERE id = %s') AS pk_blocks;
SELECT (SELECT array_agg(v ORDER BY v) FROM pl WHERE k = 15838) = (SELECT array_agg(v ORDER BY v) FROM pl WHERE k + 0 = 15838) AS same_rows;
EXECUTE pl_get(2);

-- dropped (VACUUM takes it out of the directory), and created again: the planner follows each
SELECT sift.drop_projection('pl_idx', 'by_k');
VACUUM pl;
SELECT pl_proj('SELECT k, v FROM pl WHERE k = 15838') AS lookup_takes_projection, pl_plans('SELECT * FROM pl WHERE id + 0 = %s') AS lookup_blocks;
SELECT sift.create_projection('pl_idx', 'by_k', 'ORDER BY k, v');
SELECT pl_proj('SELECT k, v FROM pl WHERE k = 15838') AS lookup_takes_projection;

RESET plan_cache_mode;
DEALLOCATE pl_get;
DROP FUNCTION pl_plans(text), pl_proj(text), pl_fetched();
DROP TABLE pl;
