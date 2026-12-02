-- Regression test for runtime partition pruning memory leak, early-exit, and speed on 100k-element arrays.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE items (id int NOT NULL, k int NOT NULL, v int NOT NULL) PARTITION BY RANGE (k);
CREATE TABLE items_p0 PARTITION OF items FOR VALUES FROM (0) TO (1000);
CREATE TABLE items_p1 PARTITION OF items FOR VALUES FROM (1000) TO (2000);
CREATE TABLE items_p2 PARTITION OF items FOR VALUES FROM (2000) TO (3000);
CREATE TABLE items_p3 PARTITION OF items FOR VALUES FROM (3000) TO (4000);
CREATE TABLE items_p4 PARTITION OF items FOR VALUES FROM (4000) TO (5000);
CREATE TABLE items_p5 PARTITION OF items FOR VALUES FROM (5000) TO (6000);
CREATE TABLE items_p6 PARTITION OF items FOR VALUES FROM (6000) TO (7000);
CREATE TABLE items_p7 PARTITION OF items FOR VALUES FROM (7000) TO (8000);

INSERT INTO items SELECT g, g, g % 101 FROM generate_series(0, 7999) g;
CREATE INDEX items_col ON items USING sift_col (id, k, v);
VACUUM (FREEZE, ANALYZE) items;

CREATE TEMP TABLE arr_cases (name text PRIMARY KEY, arr int[]);
INSERT INTO arr_cases VALUES
	('warm', ARRAY[0, 1000, 2000, 3000, 4000, 5000, 6000, 7000]),
	-- 100k elements hitting all 8 partitions exercises early-exit and ExecutorState bound
	('all_parts_100k', ARRAY(SELECT (g * 1000) % 8000 FROM generate_series(0, 99999) g)),
	-- 100k elements hitting a single partition exercises the full O(E * L) pruning loop
	('single_part_100k', ARRAY(SELECT g % 1000 FROM generate_series(0, 99999) g));

CREATE FUNCTION run_on(p_arr int[], OUT cnt bigint, OUT total bigint, OUT exec_bytes bigint)
LANGUAGE plpgsql SET plan_cache_mode = force_generic_plan SET sift.enable_agg = on SET sift.agg_force = on AS $$
BEGIN
	SELECT t.cnt, t.total, t.exec_bytes INTO cnt, total, exec_bytes
	FROM (
		SELECT count(*) AS cnt, sum(v) AS total,
		       (SELECT sum(total_bytes) FROM pg_backend_memory_contexts WHERE name = 'ExecutorState') AS exec_bytes
		FROM items WHERE k = ANY(p_arr)
	) t;
END $$;

CREATE FUNCTION run_off(p_arr int[], OUT cnt bigint, OUT total bigint)
LANGUAGE plpgsql SET plan_cache_mode = force_generic_plan SET sift.enable_agg = off SET sift.agg_force = off AS $$
BEGIN
	SELECT count(*), sum(v) INTO cnt, total FROM items WHERE k = ANY(p_arr);
END $$;

SET plan_cache_mode = force_generic_plan;
PREPARE q_prune(int[]) AS SELECT count(*), sum(v) FROM items WHERE k = ANY($1);

CREATE FUNCTION check_prune() RETURNS TABLE(name text, fast bool, mem_bounded bool, same bool) LANGUAGE plpgsql AS $$
DECLARE
	base_bytes bigint;
	t0 timestamptz;
	dt double precision;
	dt_off double precision;
	on_cnt bigint; on_sum bigint; on_bytes bigint;
	off_cnt bigint; off_sum bigint;
	r record;
BEGIN
	SELECT c.arr INTO STRICT r FROM arr_cases c WHERE c.name = 'warm';
	SELECT rg.cnt, rg.total, rg.exec_bytes INTO on_cnt, on_sum, base_bytes FROM run_on(r.arr) rg;
	SELECT rg.cnt, rg.total INTO off_cnt, off_sum FROM run_off(r.arr) rg;

	FOR r IN SELECT c.name, c.arr FROM arr_cases c WHERE c.name <> 'warm' ORDER BY c.name LOOP
		t0 := clock_timestamp();
		SELECT rg.cnt, rg.total, rg.exec_bytes INTO on_cnt, on_sum, on_bytes FROM run_on(r.arr) rg;
		dt := extract(epoch FROM clock_timestamp() - t0);

		t0 := clock_timestamp();
		SELECT rg.cnt, rg.total INTO off_cnt, off_sum FROM run_off(r.arr) rg;
		dt_off := extract(epoch FROM clock_timestamp() - t0);

		name := r.name;
		fast := dt < greatest(0.2, 3 * dt_off);
		mem_bounded := (on_bytes - base_bytes) < 2 * 1024 * 1024;
		same := (on_cnt IS NOT DISTINCT FROM off_cnt) AND (on_sum IS NOT DISTINCT FROM off_sum);
		RETURN NEXT;
	END LOOP;
END $$;

SELECT * FROM check_prune();

SET sift.enable_agg = on;
SET sift.agg_force = on;
EXECUTE q_prune(ARRAY[0, 1000, 2000, 3000, 4000, 5000, 6000, 7000]);
EXECUTE q_prune(ARRAY[10, 20, 30]);
EXECUTE q_prune(NULL);
EXECUTE q_prune('{}');

RESET sift.enable_agg;
RESET sift.agg_force;
RESET plan_cache_mode;
DEALLOCATE ALL;
DROP FUNCTION check_prune(), run_on(int[]), run_off(int[]);
DROP TABLE arr_cases, items;
DROP EXTENSION pg_sift;
