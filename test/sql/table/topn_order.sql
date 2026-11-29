-- The top-N of a text column of a sift_table in byte order (COLLATE "C") reads the codes of the dictionary a granule keeps of the column, which lists its strings in that
-- order: a row whose code cannot beat the worst row of the heap is left out without a look at its string, and the rows are those of the normal plan, also for the rows a
-- write buffer, an update or a NULL adds. The codes are those of Format 2.0, whose granules hold the dictionaries.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE tn (id int, k text) USING sift_table;
INSERT INTO tn SELECT i, md5((i % 2000)::text) FROM generate_series(1, 30000) i;
VACUUM (FREEZE, ANALYZE) tn;

CREATE FUNCTION coded_out(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	PERFORM sift_helpers.set_arm(true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l LIKE '%Rows Skipped Using Encoded Sort Keys: %' THEN RETURN split_part(l, ': ', 2)::int > 0; END IF;
	END LOOP;
	RETURN false;
END $$;
CREATE FUNCTION top_rows(q text, push bool) RETURNS text LANGUAGE sql AS $$ SELECT sift_helpers.rows_agg(q, push) $$;
CREATE TABLE tn_q (tag text PRIMARY KEY, q text NOT NULL);
INSERT INTO tn_q VALUES
	('asc',       'SELECT k FROM tn ORDER BY k COLLATE "C" LIMIT 5'),
	('desc',      'SELECT k FROM tn ORDER BY k COLLATE "C" DESC LIMIT 5'),
	('ties',      'SELECT k, id FROM tn ORDER BY k COLLATE "C", id LIMIT 25'),
	('ties_desc', 'SELECT k, id FROM tn ORDER BY k COLLATE "C" DESC, id DESC LIMIT 25'),
	('nulls',     'SELECT k, id FROM tn ORDER BY k COLLATE "C" NULLS FIRST, id LIMIT 25'),
	('filtered',  'SELECT k, id FROM tn WHERE id % 7 = 3 ORDER BY k COLLATE "C" DESC, id LIMIT 25');
CREATE FUNCTION tn_stage() RETURNS TABLE (tag text, by_order bool, same bool) LANGUAGE sql AS $$
	SELECT tag, coded_out(q), top_rows(q, true) = top_rows(q, false) FROM tn_q ORDER BY tag $$;

SELECT * FROM tn_stage();
-- rows in the write buffer, a NULL, and updated rows whose column deltas the codes do not hold: their strings are read
INSERT INTO tn SELECT 30000 + i, CASE WHEN i % 5 = 0 THEN NULL ELSE md5((i % 300)::text) END FROM generate_series(1, 2000) i;
UPDATE tn SET k = '0' || k WHERE id % 1000 = 1;
SELECT * FROM tn_stage();
VACUUM tn;
SELECT * FROM tn_stage();

DROP FUNCTION coded_out(text), top_rows(text, bool), tn_stage();
DROP TABLE tn, tn_q;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift;
