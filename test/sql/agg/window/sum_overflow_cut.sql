-- The window functions of Sift Window and the rewrite of `rn <= N` into the groups' arrays answer as PostgreSQL does: a float8 SUM of finite rows past the range raises 22003 as
-- float8pl does (no Infinity), an AVG of a numeric keeps its value, a text partition or order of a collation that is not C is the collation's, and the columns a cut keeps of a row
-- stay together when the order ties (one array of rows, not one array of each column). A cut of more rows than the parse location of the aggregate can carry stays with the window.
-- Every same column prints t.
SET client_min_messages = warning;
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/agg/base.sql

CREATE TABLE events (id int PRIMARY KEY, set_id int NOT NULL, ord int NOT NULL, value_num numeric(18,2), counter_a float8, label text COLLATE "en-x-icu",
	counter_b int, counter_c int) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, i % 3, (i / 30) % 4, (i % 97) / 4.0, CASE WHEN i % 2 = 0 THEN 1e308 ELSE i END,
	chr(97 + i % 3) || CASE WHEN i % 2 = 0 THEN 'X' ELSE 'x' END, i, 2 * i
FROM generate_series(1, 3000) i;
CREATE INDEX events_col ON events USING sift_col (set_id, id, ord, value_num, counter_a, label, counter_b, counter_c);
VACUUM (FREEZE, ANALYZE) events;

-- the order of the rows matters: the rows of the statement as text, in the order it gives them
CREATE FUNCTION ordered(q text, agg bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', agg::text, true);
	EXECUTE format('SELECT md5(string_agg(t::text, E''\n'')) FROM (%s) t', q) INTO r;
	RETURN r;
EXCEPTION WHEN others THEN RETURN 'ERR ' || SQLSTATE || ' ' || SQLERRM;
END $$;

SELECT label, runs_in_scan(q) AS scan, outcome(q, true) = outcome(q, false) AS same, left(outcome(q, true), 40) AS answer FROM (VALUES
	('float8 sum past the range', $q$SELECT id, sum(counter_a) OVER w, sum(value_num) OVER w FROM events WINDOW w AS (PARTITION BY set_id ORDER BY id)$q$),
	('numeric avg', $q$SELECT id, avg(value_num) OVER w, sum(value_num) OVER w FROM events WINDOW w AS (PARTITION BY set_id ORDER BY id)$q$)
) v(label, q);

SELECT label, ordered(q, true) = ordered(q, false) AS same FROM (VALUES
	('DISTINCT ON a text of a collation', $q$SELECT DISTINCT ON (label) label, id FROM events ORDER BY label, id$q$),
	('the first text of a partition', $q$SELECT DISTINCT ON (set_id) set_id, label FROM events ORDER BY set_id, label$q$),
	('a window partitioned by the text', $q$SELECT label, count(*) OVER (PARTITION BY label) FROM events ORDER BY label, 2$q$)
) v(label, q);

-- the columns of a row the cut keeps come from that row, whatever ties the order has
SELECT label, outcome(q, true) = outcome(q, false) AS same, (SELECT count(*) FROM jsonb_array_elements(outcome(q, true)::jsonb) e WHERE (e ->> 'counter_c')::int <> 2 * (e ->> 'counter_b')::int) AS torn FROM (VALUES
	('row_number cut', $q$SELECT p, counter_b, counter_c FROM (SELECT set_id + 0 AS p, counter_b, counter_c, row_number() OVER (PARTITION BY set_id + 0 ORDER BY ord, counter_b) rn FROM events) s WHERE rn <= 5$q$),
	('rank cut', $q$SELECT p, counter_b, counter_c FROM (SELECT set_id + 0 AS p, counter_b, counter_c, rank() OVER (PARTITION BY set_id + 0 ORDER BY ord) r FROM events) s WHERE r <= 1$q$),
	('dense_rank cut', $q$SELECT p, counter_b, counter_c FROM (SELECT set_id + 0 AS p, counter_b, counter_c, dense_rank() OVER (PARTITION BY set_id + 0 ORDER BY ord) r FROM events) s WHERE r <= 2$q$)
) v(label, q);
SELECT pushed($q$SELECT * FROM (SELECT set_id + 0 AS p, counter_b, counter_c, row_number() OVER (PARTITION BY set_id + 0 ORDER BY ord) rn FROM events) s WHERE rn <= 5$q$) AS cut_in_scan,
	pushed($q$SELECT * FROM (SELECT set_id + 0 AS p, counter_b, counter_c, row_number() OVER (PARTITION BY set_id + 0 ORDER BY ord) rn FROM events) s WHERE rn <= 300000000$q$) AS huge_cut_in_scan;

DROP TABLE events;
DROP FUNCTION ordered(text, bool), outcome(text, boolean), runs_in_scan(text), runq(text, boolean), pushed(text);
