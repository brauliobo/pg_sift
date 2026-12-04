-- The compute threads of the backend fold the granules of a time bucket or of a star join from the columns of a slot that only its scan keys filtered: a statement with a condition
-- the scan tests on its batches (an arithmetic, a <> of an expression, a CASE) is not theirs. The answers on a frozen table, all granules visible, are the heap's; each statement is a
-- Sift Aggregate of one process (no Gather: the threads are the backend's) that tests the condition on its batches.
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 2;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE dim_a (id int PRIMARY KEY, kind int NOT NULL);
INSERT INTO dim_a SELECT i, i % 5 FROM generate_series(1, 200) i;
CREATE TABLE events (created_at timestamp, status int, counter_a int, counter_b int, dim_a_id int);
-- 40000 rows are five granules of 8192: the threads take a statement of two or more
INSERT INTO events SELECT timestamp '2030-01-01' + i * interval '1 second', i % 5, i % 100, i % 7, 1 + i % 200 FROM generate_series(1, 40000) i;
CREATE INDEX events_col ON events USING sift_col (created_at, status, counter_a, counter_b, dim_a_id);
VACUUM (FREEZE, ANALYZE) dim_a, events;

CREATE FUNCTION same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a text; b text; BEGIN
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT string_agg(r::text, '';'' ORDER BY r::text) FROM (' || q || ') r' INTO a;
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'SELECT string_agg(r::text, '';'' ORDER BY r::text) FROM (' || q || ') r' INTO b;
	RETURN a = b;
END $$;
CREATE FUNCTION batch_filtered(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE l text; r text := ''; BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		r := r || l || E'\n';
	END LOOP;
	RETURN r ~ 'Custom Scan \(Sift Aggregate\)' AND r ~ 'Pushed Filter: ' AND r !~ 'Gather';
END $$;
SET parallel_setup_cost = 10000000;
SET parallel_tuple_cost = 10000000;
SELECT cond, batch_filtered(format('SELECT date_bin(''1 hour'', created_at, timestamp ''2030-01-01''), count(*), sum(counter_a) FROM events WHERE %s GROUP BY 1', cond)) AS bucket_plan,
	batch_filtered(format('SELECT d.kind, count(*), sum(e.counter_a) FROM events e JOIN dim_a d ON e.dim_a_id = d.id WHERE %s GROUP BY 1', cond)) AS star_plan,
	same(format('SELECT date_bin(''1 hour'', created_at, timestamp ''2030-01-01''), count(*), sum(counter_a) FROM events WHERE %s GROUP BY 1', cond)) AS bucket,
	same(format('SELECT d.kind, count(*), sum(e.counter_a) FROM events e JOIN dim_a d ON e.dim_a_id = d.id WHERE %s GROUP BY 1', cond)) AS star
FROM (VALUES ('counter_a + counter_b > 50'), ('counter_a % 3 <> 1'), ('CASE WHEN status = 2 THEN counter_b > 3 ELSE true END')) v(cond)
ORDER BY cond;

DROP FUNCTION same(text), batch_filtered(text);
DROP TABLE events, dim_a;
