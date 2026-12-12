SET sift.test_par_workers = 0;
SET max_parallel_maintenance_workers = :planned;
SET max_parallel_workers = :available;
CREATE INDEX daily_pa ON daily USING sift_preagg (vendor_id)
	WITH (granularity = 'granule', measures = 'count(*), sum(amount)');
SELECT 'daily build', workers_launched, current_setting('sift.test_par_workers'), parts_written, ambuild_temp_bytes
FROM sift._test_build_stats();
CREATE TEMP TABLE actual AS :daily_q;
SELECT 'daily output', count(*) = :days AND sum(granules) = 2 * :days,
	pg_temp.derived_uses(pg_temp.derived_plan(:'daily_q'), 'daily_pa'),
	NOT EXISTS ((TABLE actual EXCEPT ALL TABLE native) UNION ALL (TABLE native EXCEPT ALL TABLE actual)),
	pg_temp.derived_clean('daily_pa', 'daily_col')
FROM sift.parts('daily_pa');
DROP TABLE actual;
DROP INDEX daily_pa;
