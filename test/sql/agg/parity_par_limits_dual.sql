\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 3;
SET jit = off;
SET work_mem = '64MB';
SET sift.agg_force = on;
SET enable_seqscan = off;

-- 132k rows (>16 granules of 8192 rows) trigger compute-thread parallel agg.
CREATE TABLE items (id int, k int);
SELECT format(
	'ALTER TABLE items %s',
	string_agg(format('ADD COLUMN c%s int', g), ', ' ORDER BY g)
) FROM generate_series(1, 66) g \gexec

INSERT INTO items
SELECT id, id % 17
-- 17 granules of 8192 rows (> SIFT_PAR_ITEMS_MIN = 16) trigger compute-thread parallel agg.
FROM generate_series(1, 132000) id;
SELECT format(
	'UPDATE items SET %s',
	string_agg(format('c%s = CASE WHEN id %% %s = 0 THEN NULL ELSE (id + %s) %% 23 END', g, g + 10, g), ', ' ORDER BY g)
) FROM generate_series(1, 66) g \gexec

CREATE TABLE items_tbl (LIKE items) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('items_tbl'::regclass, 'preagg', 'off');
INSERT INTO items_tbl SELECT * FROM items;
VACUUM (FREEZE, ANALYZE) items_tbl;

CREATE TABLE events (id int, ts timestamptz, k int);
INSERT INTO events
SELECT id, timestamptz '2025-01-01 00:00:00+00' + (id % 500) * interval '1 minute', id % 19
-- 17 granules of 8192 rows trigger compute-thread tseries_run parallel agg.
FROM generate_series(1, 132000) id;
CREATE INDEX events_col ON events USING sift_col (id, ts, k) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) events;

CREATE FUNCTION pg_temp.par_same(q text) RETURNS TABLE (matching boolean, nonempty boolean) LANGUAGE plpgsql AS $$
DECLARE want text; got text;
BEGIN
	SET LOCAL sift.enable_agg = off;
	want := sift_helpers.sorted_rows(q);
	SET LOCAL sift.enable_agg = on;
	got := sift_helpers.sorted_rows(q);
	RETURN QUERY SELECT got IS NOT DISTINCT FROM want, want IS NOT NULL AND want <> '';
END $$;

-- 49 count(*) (> PAR_GROUP_AGGS_MAX = 48) and 48 count(*) at the limit.
SELECT format(
	'SELECT k, %s FROM items_tbl GROUP BY k',
	string_agg(format('count(*) AS c%s', g), ', ' ORDER BY g)
) AS q48 FROM generate_series(1, 48) g \gset
SELECT format(
	'SELECT k, %s FROM items_tbl GROUP BY k',
	string_agg(format('count(*) AS c%s', g), ', ' ORDER BY g)
) AS q49 FROM generate_series(1, 49) g \gset

-- 66 count(c1..c66) (> PAR_LEAVES_MAX = 63).
SELECT format(
	'SELECT k, %s FROM items_tbl GROUP BY k',
	string_agg(format('count(c%s) AS c%s', g, g), ', ' ORDER BY g)
) AS q66 FROM generate_series(1, 66) g \gset

-- 18 date_bin count(*) (> SIFT_PAR_WORD_AGGS = 16) and 16 at the limit.
SELECT format(
	'SELECT date_bin(''1 hour'', ts, timestamptz ''2025-01-01 00:00:00+00'') AS b, %s FROM events GROUP BY 1',
	string_agg(format('count(*) AS c%s', g), ', ' ORDER BY g)
) AS q16 FROM generate_series(1, 16) g \gset
SELECT format(
	'SELECT date_bin(''1 hour'', ts, timestamptz ''2025-01-01 00:00:00+00'') AS b, %s FROM events GROUP BY 1',
	string_agg(format('count(*) AS c%s', g), ', ' ORDER BY g)
) AS q18 FROM generate_series(1, 18) g \gset

SELECT 'group 48 count(*)' AS case_name, * FROM pg_temp.par_same(:'q48')
UNION ALL
SELECT 'group 49 count(*)', * FROM pg_temp.par_same(:'q49')
UNION ALL
SELECT 'group 66 count(c1..c66)', * FROM pg_temp.par_same(:'q66')
UNION ALL
SELECT 'tseries 16 count(*)', * FROM pg_temp.par_same(:'q16')
UNION ALL
SELECT 'tseries 18 count(*)', * FROM pg_temp.par_same(:'q18')
ORDER BY case_name;

DROP TABLE items_tbl, items, events;
DROP EXTENSION pg_sift_helpers, pg_sift;
