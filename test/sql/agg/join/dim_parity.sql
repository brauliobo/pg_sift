-- The dimensions of Sift Aggregate's joins answer as the normal plan does: an ASOF match from the last batch of the dimension keeps its columns, two scans of one table share
-- a hash table only when they read the same rows (a partial index reads fewer), a RIGHT JOIN on a range keeps the dimension rows of a NULL range when no other row is
-- left, a pushed join key reads the dimension again for each value of a parameter, composite keys sort as signed integers, and a SERIALIZABLE statement locks the table
-- a dimension is read from through its sift_col index. Every same column prints t.
SET client_min_messages = warning;
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;
SET sift.agg_force = on;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/agg/base.sql
CREATE FUNCTION plan_has(q text, node text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF strpos(l, node) > 0 THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;

-- ASOF: one batch of dimension rows, so every match comes from the last one, and fact rows past the last dimension row of their key
CREATE TABLE dim_a (ref_id int, created_at bigint, label_a int, PRIMARY KEY (ref_id, created_at)) USING sift_table;
SELECT sift.table_set_option('dim_a', 'key_order', 'ref_id, created_at');
INSERT INTO dim_a SELECT g % 3, g::bigint * 10, g FROM generate_series(1, 30) g;
CREATE TABLE facts (ref_id int, created_at bigint, id int, PRIMARY KEY (ref_id, created_at)) USING sift_table;
SELECT sift.table_set_option('facts', 'key_order', 'ref_id, created_at');
INSERT INTO facts SELECT g % 3, g::bigint * 10 + 5, g FROM generate_series(1, 40) g;
SELECT sift.table_maintain(t) IS NOT NULL FROM unnest(ARRAY['facts', 'dim_a']) t;
ANALYZE facts, dim_a;
SET enable_nestloop = off;
SELECT label, pushed(q) AS scan, runq(q, true) = runq(q, false) AS same FROM (VALUES
	('asof backward', $q$SELECT f.id, x.label_a FROM facts f LEFT JOIN LATERAL (SELECT label_a FROM dim_a d WHERE d.ref_id = f.ref_id AND d.created_at <= f.created_at ORDER BY d.created_at DESC LIMIT 1) x ON true$q$),
	('asof forward', $q$SELECT f.id, x.label_a FROM facts f LEFT JOIN LATERAL (SELECT label_a FROM dim_a d WHERE d.ref_id = f.ref_id AND d.created_at >= f.created_at ORDER BY d.created_at LIMIT 1) x ON true$q$)
) v(label, q);
RESET enable_nestloop;
DROP TABLE facts, dim_a;

CREATE TABLE events (id int, dim_a_id int, dim_b_id int, ref_id bigint, event_date date, counter_a int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, 1 + i % 3000, i % 500, (i % 61) - 30, date '2026-01-01' + i % 20, i % 100 FROM generate_series(1, 30000) i;
CREATE INDEX events_col ON events USING sift_col (dim_a_id, dim_b_id, ref_id, event_date, counter_a);
CREATE TABLE dim_a (id int, status int, flag_a bool) WITH (autovacuum_enabled = false);
INSERT INTO dim_a SELECT i, i % 4, i % 10 = 0 FROM generate_series(1, 3000) i;
CREATE INDEX dim_a_flag ON dim_a (id) WHERE flag_a;
CREATE TABLE dim_b (dim_b_id int, ref_id bigint, label text) WITH (autovacuum_enabled = false);
INSERT INTO dim_b SELECT x, y, 'l' || x || '_' || y FROM generate_series(0, 9) x, generate_series(-30, 30, 7) y;
CREATE TABLE facts AS SELECT g AS id, date '2026-01-01' + g % 20 AS event_date FROM generate_series(1, 2000) g;
CREATE INDEX facts_col ON facts USING sift_col (id, event_date);
CREATE TABLE dim_c (id int, r daterange);
INSERT INTO dim_c VALUES (1, NULL), (2, NULL);
CREATE TABLE dim_d (id int, status int) WITH (autovacuum_enabled = false);
INSERT INTO dim_d SELECT i % 3000, i % 5 FROM generate_series(1, 6000) i;
CREATE TABLE dim_e (dim_b_id int, status int) WITH (autovacuum_enabled = false);
INSERT INTO dim_e SELECT x, x % 7 FROM generate_series(0, 499) x;
CREATE INDEX dim_e_col ON dim_e USING sift_col (dim_b_id, status);
VACUUM (FREEZE, ANALYZE) events, facts, dim_a, dim_b, dim_c, dim_d, dim_e;

SELECT label, pushed(q) AS scan, runq(q, true) = runq(q, false) AS same, plan_has(q, 'Index Scan using dim_a_flag') AS partial_index FROM (VALUES
	('a sequential scan and a partial index of one table', $q$SELECT 1 AS arm, d.status, count(*) AS n FROM events JOIN dim_a d ON d.id = events.dim_a_id GROUP BY 2
		UNION ALL SELECT 2, d.status, count(*) FROM events JOIN dim_a d ON d.id = events.dim_a_id WHERE d.flag_a GROUP BY 2$q$),
	('right join on a range of NULL ranges only', $q$SELECT c.id, count(e.id) FROM facts e RIGHT JOIN dim_c c ON e.event_date <@ c.r GROUP BY c.id$q$),
	('composite keys of negative values', $q$SELECT b.label, count(*), sum(e.counter_a) FROM events e JOIN dim_b b ON b.dim_b_id = e.dim_b_id AND b.ref_id = e.ref_id GROUP BY 1$q$),
	('a pushed join key under a parameter', $q$SELECT g, (SELECT count(*) FROM events e WHERE EXISTS (SELECT 1 FROM dim_d d WHERE d.id = e.dim_a_id AND d.status = g) AND e.counter_a > 10) FROM generate_series(0, 4) g$q$)
) v(label, q);

-- a dimension read through its sift_col index takes the SERIALIZABLE read lock of its table
SET enable_indexscan = off;
SET enable_bitmapscan = off;
BEGIN ISOLATION LEVEL SERIALIZABLE;
SELECT count(*) FROM (SELECT d.status, count(*) FROM events e JOIN dim_e d ON d.dim_b_id = e.dim_b_id GROUP BY 1) s;
SELECT EXISTS (SELECT FROM pg_locks WHERE pid = pg_backend_pid() AND mode = 'SIReadLock' AND relation = 'dim_e'::regclass) AS dim_locked;
COMMIT;
RESET enable_indexscan;
RESET enable_bitmapscan;

DROP TABLE events, facts, dim_a, dim_b, dim_c, dim_d, dim_e;
DROP FUNCTION plan_has(text, text), outcome(text, boolean), runs_in_scan(text), runq(text, boolean), pushed(text);
