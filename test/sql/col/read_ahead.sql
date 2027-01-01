-- A scan whose pages are not in shared buffers reads the heads of the units it will read next through a ReadStream (sift_sr_ahead), across the
-- few units a morsel holds. sift.test_ahead_cold makes every reader behave as one that missed, so the stream runs here: the rows must be those of the
-- normal plan whether the scan keeps all units, a few far apart (the ranges below skip most of them) or only some rows of each, serially or with workers,
-- and with a second segment in the index.
CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION pg_sift_test;
SET sift.test_create_format1 = on;

SET sift.agg_force = on;
SET sift.test_ahead_cold = on;

CREATE TABLE ev (id int PRIMARY KEY, grp int, amount int, pad text) WITH (fillfactor = 10, autovacuum_enabled = false);
INSERT INTO ev SELECT i, i % 7, (i * 31) % 1000, 'p' FROM generate_series(1, 40000) i;
SET client_min_messages = warning;
CREATE INDEX ev_col ON ev USING sift_col (id, grp, amount);
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) ev;

CREATE FUNCTION same(q text) RETURNS TABLE (result_rows bigint, vs_normal_plan bigint) LANGUAGE sql AS $$ SELECT * FROM sift_helpers.agg_rows_and_vs_normal_in_session(q) $$;

CREATE TABLE q (name text, q text);
INSERT INTO q VALUES
	('all units', 'SELECT grp, count(*), sum(amount) FROM ev GROUP BY 1'),
	('one range', 'SELECT grp, count(*), sum(amount) FROM ev WHERE id BETWEEN 5000 AND 9000 GROUP BY 1'),
	('ranges far apart', 'SELECT grp, count(*), sum(amount) FROM ev WHERE id BETWEEN 100 AND 300 OR id BETWEEN 12000 AND 12200 OR id BETWEEN 25000 AND 25300 OR id > 39800 GROUP BY 1'),
	('filter on a measure', 'SELECT grp, count(*), sum(amount) FROM ev WHERE amount < 40 GROUP BY 1');

SELECT name, (same(q)).* FROM q ORDER BY name;

SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SELECT name, (same(q)).* FROM q ORDER BY name;
RESET max_parallel_workers_per_gather;

-- a second segment
INSERT INTO ev SELECT i, i % 7, (i * 31) % 1000, 'p' FROM generate_series(40001, 60000) i;
VACUUM ev;
SELECT name, (same(q)).* FROM q ORDER BY name;

-- a move to another tablespace leaves no page in shared buffers: the units far apart come from the storage ahead of the scan
SET max_parallel_workers_per_gather = 0;
SET allow_in_place_tablespaces = on;
CREATE TABLESPACE read_ahead_ts LOCATION '';
ALTER INDEX ev_col SET TABLESPACE read_ahead_ts;
SELECT q AS far_apart FROM q WHERE name = 'ranges far apart' \gset
SELECT FROM sift._test_segment_reads(true);
SELECT count(*) AS result_rows FROM (:far_apart) r;
SELECT ahead_blocks > 0 AS read_ahead FROM sift._test_segment_reads();

DROP FUNCTION same(text);
DROP TABLE q, ev;
DROP TABLESPACE read_ahead_ts;
DROP EXTENSION pg_sift_helpers, pg_sift_test;
