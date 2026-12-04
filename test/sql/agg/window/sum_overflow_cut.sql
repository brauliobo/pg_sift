-- The window functions of Sift Window and the rewrite of `rn <= N` into the groups' arrays answer as PostgreSQL does: a float8 SUM of finite rows past the range raises 22003 as
-- float8pl does (no Infinity), a SUM or an AVG of a numeric that meets a NaN is NaN, a SUM or an AVG of a numeric of more than 18 digits stays with PostgreSQL (two of them can
-- pass 128 bits), a text partition or order of a collation that is not C is the collation's even over parts sorted by it, and the columns a cut keeps of a row stay together and
-- keep their types when the order ties (one array of rows, not one array of each column). A cut of more rows than the parse location of the aggregate can carry stays with the
-- window. Every same column prints t.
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
	counter_b int, counter_c int, tag varchar(20), big numeric(38,0)) WITH (autovacuum_enabled = false);
INSERT INTO events SELECT i, i % 3, (i / 30) % 4, CASE WHEN i % 500 = 7 THEN 'NaN' ELSE (i % 97) / 4.0 END, CASE WHEN i % 2 = 0 THEN 1e308 ELSE i END,
	chr(97 + i % 3) || CASE WHEN i % 2 = 0 THEN 'X' ELSE 'x' END, i, 2 * i, 't' || i, CASE WHEN i % 700 = 11 THEN 'NaN' ELSE 9e37 - i END
FROM generate_series(1, 3000) i;
CREATE INDEX events_col ON events USING sift_col (set_id, id, ord, value_num, counter_a, label, counter_b, counter_c, tag, big);
-- the same rows over parts sorted by the text and by the set and the text, of a collation that is not C and of C
CREATE TABLE sorted_icu (id int, set_id int, label text COLLATE "en-x-icu") WITH (autovacuum_enabled = false);
INSERT INTO sorted_icu SELECT id, set_id, label FROM events;
CREATE INDEX sorted_icu_label ON sorted_icu USING sift_col (label, id, set_id) WITH (key_order = 'label, id');
CREATE INDEX sorted_icu_set ON sorted_icu USING sift_col (set_id, label, id) WITH (key_order = 'set_id, label');
CREATE TABLE sorted_c (id int, set_id int, label text COLLATE "C") WITH (autovacuum_enabled = false);
INSERT INTO sorted_c SELECT id, set_id, label FROM events;
CREATE INDEX sorted_c_label ON sorted_c USING sift_col (label, id, set_id) WITH (key_order = 'label, id');
CREATE INDEX sorted_c_set ON sorted_c USING sift_col (set_id, label, id) WITH (key_order = 'set_id, label');
VACUUM (FREEZE, ANALYZE) events, sorted_icu, sorted_c;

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
	('numeric avg and sum of NaN', $q$SELECT id, avg(value_num) OVER w, sum(value_num) OVER w FROM events WINDOW w AS (PARTITION BY set_id ORDER BY id)$q$),
	('numeric(38,0) sum past 128 bits', $q$SELECT id, sum(big) OVER w FROM events WHERE big <> 'NaN' WINDOW w AS (PARTITION BY set_id ORDER BY id)$q$),
	('numeric(38,0) sum and avg of NaN', $q$SELECT id, sum(big) OVER w, avg(big) OVER w FROM events WINDOW w AS (PARTITION BY set_id ORDER BY id)$q$),
	('numeric(38,0) max and min', $q$SELECT id, max(big) OVER w, min(big) OVER w FROM events WINDOW w AS (PARTITION BY set_id ORDER BY id)$q$)
) v(label, q);

-- parts sorted by the text of a collation that is not C are not in its order: a node that runs over them sorts by the collation itself, and every answer is PostgreSQL's
SELECT label, t AS "table", runs_in_scan(format(q, t)) AS scan, ordered(format(q, t), true) = ordered(format(q, t), false) AS same FROM (VALUES
	('DISTINCT ON a text of a collation', $q$SELECT DISTINCT ON (label) label, id FROM %I ORDER BY label, id$q$),
	('the first text of a partition', $q$SELECT DISTINCT ON (set_id) set_id, label FROM %I ORDER BY set_id, label$q$),
	('a window partitioned by the text', $q$SELECT label, count(*) OVER (PARTITION BY label) FROM %I ORDER BY label, 2$q$),
	('the first rows by the text', $q$SELECT label, id FROM %I ORDER BY label, id LIMIT 7$q$)
) v(label, q), unnest(ARRAY['sorted_icu', 'sorted_c']) t ORDER BY 1, 2;

-- the columns of a row the cut keeps come from that row, whatever ties the order has: the rows of ord 0 tie, so which of them row_number keeps is not fixed
SELECT label, outcome(q, true) = outcome(q, false) AS same, (SELECT count(*) FROM jsonb_array_elements(outcome(q, true)::jsonb) e WHERE (e ->> 'counter_c')::int <> 2 * (e ->> 'counter_b')::int) AS torn FROM (VALUES
	('rank cut', $q$SELECT p, counter_b, counter_c FROM (SELECT set_id + 0 AS p, counter_b, counter_c, rank() OVER (PARTITION BY set_id + 0 ORDER BY ord) r FROM events) s WHERE r <= 1$q$),
	('dense_rank cut', $q$SELECT p, counter_b, counter_c FROM (SELECT set_id + 0 AS p, counter_b, counter_c, dense_rank() OVER (PARTITION BY set_id + 0 ORDER BY ord) r FROM events) s WHERE r <= 2$q$)
) v(label, q);
\set cut 'SELECT p, counter_b, counter_c, tag, value_num FROM (SELECT set_id + 0 AS p, counter_b, counter_c, tag, value_num, row_number() OVER (PARTITION BY set_id + 0 ORDER BY ord) rn FROM events) s WHERE rn <= 5'
SELECT pushed(:'cut') AS tied_cut_in_scan, (SELECT count(*) FROM jsonb_array_elements(outcome(:'cut', true)::jsonb) e WHERE (e ->> 'counter_c')::int <> 2 * (e ->> 'counter_b')::int OR
	e ->> 'tag' <> 't' || (e ->> 'counter_b')) AS torn, (SELECT count(*) FROM jsonb_array_elements(outcome(:'cut', true)::jsonb) e WHERE (e ->> 'counter_b')::int / 30 % 4 <> 0) AS past_the_ties,
	jsonb_array_length(outcome(:'cut', true)::jsonb) = jsonb_array_length(outcome(:'cut', false)::jsonb) AS same_count;
-- the columns of the cut keep their types: a varchar(20) and a numeric(18,2) among the fields of the array of rows
CREATE FUNCTION column_types(q text, agg bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', agg::text, true);
	EXECUTE 'CREATE TEMP TABLE cut_types AS ' || q;
	SELECT string_agg(format_type(atttypid, atttypmod), ', ' ORDER BY attnum) INTO r FROM pg_attribute WHERE attrelid = 'cut_types'::regclass AND attnum > 0;
	DROP TABLE cut_types;
	RETURN r;
END $$;
SELECT column_types(:'cut', true) AS types, column_types(:'cut', true) = column_types(:'cut', false) AS same;

SELECT pushed($q$SELECT * FROM (SELECT set_id + 0 AS p, counter_b, counter_c, row_number() OVER (PARTITION BY set_id + 0 ORDER BY ord) rn FROM events) s WHERE rn <= 5$q$) AS cut_in_scan,
	pushed($q$SELECT * FROM (SELECT set_id + 0 AS p, counter_b, counter_c, row_number() OVER (PARTITION BY set_id + 0 ORDER BY ord) rn FROM events) s WHERE rn <= 300000000$q$) AS huge_cut_in_scan;

DROP TABLE events, sorted_icu, sorted_c;
DROP FUNCTION column_types(text, bool), ordered(text, bool), outcome(text, boolean), runs_in_scan(text), runq(text, boolean), pushed(text);
