-- A dictionary or inline text leaf read through the aggregate lane, with a selection that keeps most rows of the unit
-- (more than one eighth, so the reader does not compact). The rows must equal the heap. Format 1 stores the long texts inline.
SET sift.test_create_format1 = on;
SET max_parallel_workers_per_gather = 0;
SET cpu_tuple_cost = 0.5;

CREATE TABLE ld (id int, g int, s text);
INSERT INTO ld SELECT i, i % 5,
	CASE i % 7 WHEN 0 THEN NULL WHEN 1 THEN repeat('é', 150 + i % 40) || (i % 13) ELSE 'k' || i % 40 END
FROM generate_series(1, 8000) i;
CREATE INDEX ld_col ON ld USING sift_col (id, g, s);
VACUUM ANALYZE ld;
SELECT inline_chunks > 0 AS inline FROM sift.col_leaves('ld_col') WHERE leaf = 2;

\ir test/common/sql/agg/rows.sql

SELECT agg_pushed('SELECT s, count(*) FROM ld WHERE s IS NOT NULL GROUP BY s') AS pushed_all,
       agg_rows('SELECT s, count(*) FROM ld WHERE s IS NOT NULL GROUP BY s', true)
         IS NOT DISTINCT FROM agg_rows('SELECT s, count(*) FROM ld WHERE s IS NOT NULL GROUP BY s', false) AS same_all;
SELECT agg_pushed('SELECT s, count(*) FROM ld WHERE g <> 0 GROUP BY s') AS pushed_sel,
       agg_rows('SELECT s, count(*) FROM ld WHERE g <> 0 GROUP BY s', true)
         IS NOT DISTINCT FROM agg_rows('SELECT s, count(*) FROM ld WHERE g <> 0 GROUP BY s', false) AS same_sel;
SELECT agg_pushed('SELECT s, count(*) FROM ld WHERE id BETWEEN 31 AND 45 GROUP BY s') AS pushed_few,
       agg_rows('SELECT s, count(*) FROM ld WHERE id BETWEEN 31 AND 45 GROUP BY s', true)
         IS NOT DISTINCT FROM agg_rows('SELECT s, count(*) FROM ld WHERE id BETWEEN 31 AND 45 GROUP BY s', false) AS same_few;

DROP TABLE ld;
DROP FUNCTION agg_rows, agg_pushed;
