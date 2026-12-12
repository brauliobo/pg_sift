SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '8MB';
SET work_mem = '4MB';
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE daily (id int, vendor_id int, day date, amount int) WITH (parallel_workers = 2, autovacuum_enabled = off);
INSERT INTO daily SELECT i, i % 8, date '2025-01-01' + (i - 1) / 128, i % 97 FROM generate_series(1, 128 * :days) i;
VACUUM (FREEZE, ANALYZE) daily;
CREATE INDEX daily_col ON daily USING sift_col (day, id, vendor_id, amount)
	WITH (key_order = 'day, id', time_slice = '1 day', preagg = 'off');
SELECT 'daily source', count(*) = :days AND bool_and(level > 0 AND granules = 2 AND rows = 128 AND dead_rows = 0)
FROM sift.parts('daily_col');
SELECT 'SELECT vendor_id, count(*), sum(amount) FROM daily GROUP BY 1' AS daily_q \gset
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE native AS :daily_q;
SET sift.enable_agg = on;
SET sift.enable_scan = on;
