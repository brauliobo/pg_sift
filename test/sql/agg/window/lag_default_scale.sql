-- LAG and LEAD with a numeric default return the default as it was written where no row is in reach: 0 stays 0 next to a numeric(10,2) column, as PostgreSQL shows it, and a default
-- written at the column's scale (0.00) is still answered by Sift Window. Every answer is compared with the heap's.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
CREATE TABLE wh (id int PRIMARY KEY, k int NOT NULL, price numeric(10, 2)) WITH (autovacuum_enabled = false);
INSERT INTO wh SELECT i, i % 3, (i % 500) / 4.0 FROM generate_series(1, 3000) i;
CREATE TABLE wc (LIKE wh INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO wc SELECT * FROM wh;
CREATE INDEX wc_sift ON wc USING sift_col (k, id, price);
VACUUM ANALYZE wc;
CREATE TABLE wt (LIKE wh) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO wt SELECT * FROM wh;
ANALYZE wt;
RESET client_min_messages;
EXPLAIN (COSTS OFF) SELECT id, lag(price, 1, 0.00) OVER (PARTITION BY k ORDER BY id) FROM wc;
EXPLAIN (COSTS OFF) SELECT id, lag(price, 1, 0.00) OVER (PARTITION BY k ORDER BY id) FROM wt;
SELECT r, d, string_agg(v, ' ' ORDER BY id) FROM (
	SELECT 'heap' r, '0' d, id, (lag(price, 1, 0::numeric) OVER w)::text v FROM wh WINDOW w AS (PARTITION BY k ORDER BY id)
	UNION ALL SELECT 'sift_col', '0', id, (lag(price, 1, 0::numeric) OVER w)::text FROM wc WINDOW w AS (PARTITION BY k ORDER BY id)
	UNION ALL SELECT 'sift_table', '0', id, (lag(price, 1, 0::numeric) OVER w)::text FROM wt WINDOW w AS (PARTITION BY k ORDER BY id)
	UNION ALL SELECT 'heap', '0.00 lead', id, (lead(price, 2, 0.00) OVER w)::text FROM wh WINDOW w AS (PARTITION BY k ORDER BY id)
	UNION ALL SELECT 'sift_col', '0.00 lead', id, (lead(price, 2, 0.00) OVER w)::text FROM wc WINDOW w AS (PARTITION BY k ORDER BY id)
	UNION ALL SELECT 'sift_table', '0.00 lead', id, (lead(price, 2, 0.00) OVER w)::text FROM wt WINDOW w AS (PARTITION BY k ORDER BY id)
) s WHERE id <= 4 OR id > 2994 GROUP BY r, d ORDER BY d, r;
DROP TABLE wh, wc, wt;
