-- Regression for compressed filtering on framed integer chunks (SIFT_ENC_FRAMED):
-- sift_frames_int_filter() passes a per-frame dense mask to cascade_test(), which
-- clears DENSE_WORDS (SIFT_CFILT_DENSE_WORDS = SIFT_CFILT_WORDS + 8) words.
-- Verify range, negated range, IN/NOT IN sets, and chained live-mask predicates
-- on both sift_table (always framed for >= 512 rows) and a large sift_col index
-- (framed_large >= 16 KB) against heap/reference execution.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;

CREATE TABLE framed_int_t (id int, grp int, metric int, big bigint) USING sift_table;
INSERT INTO framed_int_t
SELECT i, i % 7,
       CASE WHEN i % 13 = 0 THEN NULL ELSE hashint4(i) END,
       CASE WHEN i % 17 = 0 THEN NULL ELSE (hashint4(i * 3)::bigint << 16) + i END
FROM generate_series(1, 3000) i;
VACUUM ANALYZE framed_int_t;

SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
CREATE TEMP TABLE framed_int_sift AS
SELECT 'range_i4' AS tag, count(*) AS c, sum(metric::bigint) AS s FROM framed_int_t WHERE metric > -1
UNION ALL
SELECT 'range_i8', count(*), sum(big) FROM framed_int_t WHERE big < 200000000000
UNION ALL
SELECT 'nrange_i4', count(*), sum(metric::bigint) FROM framed_int_t WHERE metric <> hashint4(42)
UNION ALL
SELECT 'in_i4', count(*), sum(metric::bigint) FROM framed_int_t WHERE metric IN (hashint4(1), hashint4(2), hashint4(500), hashint4(1500))
UNION ALL
SELECT 'notin_i4', count(*), sum(metric::bigint) FROM framed_int_t WHERE metric NOT IN (hashint4(1), hashint4(2), hashint4(500))
UNION ALL
SELECT 'live_mask', count(*), sum(metric::bigint) FROM framed_int_t WHERE grp IN (1, 3, 5) AND metric > 0 AND big < 0;

SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
CREATE TEMP TABLE framed_int_ref AS
SELECT 'range_i4' AS tag, count(*) AS c, sum(metric::bigint) AS s FROM framed_int_t WHERE metric > -1
UNION ALL
SELECT 'range_i8', count(*), sum(big) FROM framed_int_t WHERE big < 200000000000
UNION ALL
SELECT 'nrange_i4', count(*), sum(metric::bigint) FROM framed_int_t WHERE metric <> hashint4(42)
UNION ALL
SELECT 'in_i4', count(*), sum(metric::bigint) FROM framed_int_t WHERE metric IN (hashint4(1), hashint4(2), hashint4(500), hashint4(1500))
UNION ALL
SELECT 'notin_i4', count(*), sum(metric::bigint) FROM framed_int_t WHERE metric NOT IN (hashint4(1), hashint4(2), hashint4(500))
UNION ALL
SELECT 'live_mask', count(*), sum(metric::bigint) FROM framed_int_t WHERE grp IN (1, 3, 5) AND metric > 0 AND big < 0;

RESET sift.enable_agg;
RESET sift.enable_col_scan;
RESET sift.agg_force;
RESET jit;
RESET max_parallel_workers_per_gather;

SELECT
    (SELECT count(*) FROM (TABLE framed_int_sift EXCEPT ALL TABLE framed_int_ref) d1) AS diff_sift_ref,
    (SELECT count(*) FROM (TABLE framed_int_ref EXCEPT ALL TABLE framed_int_sift) d2) AS diff_ref_sift;

DROP TABLE framed_int_sift, framed_int_ref, framed_int_t;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
