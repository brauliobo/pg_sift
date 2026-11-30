-- The directory of a table holds a limited number of segments. A load in many transactions closes a write buffer about every 2 MB and
-- promotes it into a column segment: the writers merge those as they go, so the load does not stop at the limit (it was 126 segments, VACUUM
-- the only merge). The limit is lowered here (a testing setting) to reach it with a few dozen segments.
CREATE EXTENSION pg_sift;
-- Format 1: the segment directory of a table, its write buffers and backpressure are those of Format 1 tables
SET sift.test_create_format1 = on;
SET sift.test_limits = 'tbl_wbuf_min_kb=32';
SET sift.table_max_segments = 12;
CREATE TABLE cap (id int, v text) USING sift_table;
SELECT sift.table_set_option('cap', 'write_buffer_limit', '512');
CREATE PROCEDURE load_cap(t regclass, batches int) LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN 1 .. batches LOOP
		EXECUTE format('INSERT INTO %s SELECT g, repeat(''x'', 1000) || g FROM generate_series(%s, %s) g', t, (i - 1) * 650 + 1, i * 650);
		COMMIT;
	END LOOP;
END $$;
CALL load_cap('cap', 24);
SELECT count(*), sum(length(v)) FROM cap;
SELECT count(*) < 12 AS within_the_limit, count(*) FILTER (WHERE kind = 'columns') > 0 AS promoted FROM sift.table_segments('cap');
-- the rows are the loaded ones
SELECT count(*) AS wrong FROM cap WHERE v <> repeat('x', 1000) || id;
-- one transaction does not stop at the limit either: the write buffers that one command wrote become column groups that carry their
-- writer while it runs (tbl_bigtx)
CREATE TABLE cap_one (id int, v text) USING sift_table;
SELECT sift.table_set_option('cap_one', 'write_buffer_limit', '512');
INSERT INTO cap_one SELECT g, repeat('x', 1000) || g FROM generate_series(1, 24 * 650) g;
SELECT count(*), sum(length(v)) FROM cap_one;
-- the rows of many commands wait for the transaction in groups that carry the version of each row: the loop writes all of it
CREATE TABLE cap_cmds (id int, v text) USING sift_table;
SELECT sift.table_set_option('cap_cmds', 'write_buffer_limit', '512');
DO $$
BEGIN
	FOR i IN 1 .. 24 * 650 LOOP
		INSERT INTO cap_cmds VALUES (i, repeat('x', 1000) || i);
	END LOOP;
END $$;
SELECT count(*), sum(id) FROM cap_cmds;
-- sift.table_backpressure is 0 (off) or a percent above 50 of the directory, from which a writer waits for the maintenance lock and merges
-- before it opens another write buffer: loads that need no wait give the same rows
CREATE TABLE cap_bp (id int, v text) USING sift_table;
SELECT sift.table_set_option('cap_bp', 'write_buffer_limit', '512');
SELECT sift.table_set_option('cap_bp', 'backpressure', '40');
SELECT sift.table_set_option('cap_bp', 'backpressure', '75');
CALL load_cap('cap_bp', 24);
INSERT INTO cap_bp SELECT g, repeat('x', 1000) || g FROM generate_series(15601, 31200) g;
SELECT count(*), sum(id) FROM cap_bp;
SELECT count(*) < 12 AS within_the_limit FROM sift.table_segments('cap_bp');
SELECT count(*) AS wrong FROM cap_bp WHERE v <> repeat('x', 1000) || id;
DROP TABLE cap, cap_one, cap_cmds, cap_bp;
DROP PROCEDURE load_cap;
DROP EXTENSION pg_sift;
