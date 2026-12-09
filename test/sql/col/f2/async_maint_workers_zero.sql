\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
SET sift.async_maintenance = off;
\ir test/common/sql/col/f2/cow_workload.sql
\ir test/common/sql/col/f2/cow_parity.sql

CALL pg_temp.cow_churn(2000, 1000, 0);

SELECT a.total_blocks <= b.total_blocks * 2 + 256 AS growth_bounded,
       a.meta_blocks <= b.meta_blocks + 256 AS metadata_bounded,
       a.struct_pending_blocks <= 32 AS structural_bounded
FROM pg_temp.cow_space a CROSS JOIN cow_before b;
-- The private TAP node sets the server-level worker cap to zero.
SET sift.async_maintenance = on;
SELECT workers_max <> 0 OR EXISTS (
	SELECT FROM unnest(blocked_by) reason WHERE reason ~ 'max_maint_workers (is|=) 0([^0-9]|$)'
) AS worker_cap_reported
FROM sift.activity() CROSS JOIN sift.col_maintenance_status('cow_idx')
WHERE kind = 'summary';
SET sift.async_maintenance = off;
SELECT count(*) FROM sift.check('cow_idx', true);
SELECT * FROM pg_temp.cow_scan_check();

VACUUM cow_rows;
SELECT struct_pending_blocks = 0 AS structural_drained FROM sift.status('cow_idx');

DROP VIEW pg_temp.cow_space;
DROP TABLE cow_rows;
DROP EXTENSION pg_sift;
