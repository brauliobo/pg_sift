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

-- A wider scalar delta crosses hundreds of tail pages with 4,000 transactions.
CALL pg_temp.cow_churn(1, 0, 0);
SELECT EXISTS (SELECT FROM sift.col_extents('cow_idx') WHERE what = 'col_delta') AS scalar_delta;
CALL pg_temp.cow_churn(3999, 0, 0, 2);

CALL pg_temp.cow_churn(0, 1, 0, 4001);
SELECT dirty_rows > 0 AS array_fallback FROM sift.status('cow_idx');
CALL pg_temp.cow_churn(0, 1999, 1000, 4002);

SELECT a.total_blocks <= b.total_blocks * 2 + 256 AS growth_bounded,
       a.pending_blocks <= 512 AS pending_bounded,
       a.struct_pending_blocks <= 32 AS structural_bounded,
       a.meta_blocks <= b.meta_blocks + 512 AS metadata_bounded,
       a.util_pct >= 50.0 AS utilization_ok,
       a.max_gen <= b.max_gen + 32 AS generations_bounded
FROM pg_temp.cow_space a CROSS JOIN cow_before b;
SELECT count(*) FROM sift.check('cow_idx', true);
SELECT * FROM pg_temp.cow_scan_check();

VACUUM cow_rows;
SELECT struct_pending_blocks = 0 AS structural_drained FROM sift.status('cow_idx');

DROP VIEW pg_temp.cow_space;
DROP TABLE cow_rows;
DROP EXTENSION pg_sift;
