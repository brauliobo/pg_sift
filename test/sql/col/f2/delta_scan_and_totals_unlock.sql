-- Unmaintained col_delta handling across scan and raw-aggregate paths:
-- 1) col_delta.flags (time_cols[1] & time_cols[0]) in raw agg, index agg, TopN / ordered scan
-- 2) non-HOT TID remap + pend_del (no deleted-row resurrection)
-- 3) SEC_AGG_TOTALS stays on stored aggregates under disjoint col_delta
-- 4) sift_table sort-key point lookup parity under col_delta
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;

CREATE TABLE dsu_sift (
    k    int NOT NULL,
    t0   timestamptz NOT NULL,
    t1   timestamptz NOT NULL,
    grp  text NOT NULL,
    val  int NOT NULL,
    c1   int,
    c2   int,
    c3   int,
    c4   int,
    c5   int,
    c6   int,
    note text
) USING sift_table;
CREATE TABLE dsu_heap (LIKE dsu_sift);
CREATE TABLE dsu_idx_t (LIKE dsu_sift);

INSERT INTO dsu_sift
SELECT g,
       timestamptz '2024-01-01 00:00:00+00' + (g % 30) * interval '1 day',
       timestamptz '2024-01-01 00:00:00+00' + (g % 30) * interval '1 day',
       'g' || (g % 10),
       g % 100,
       g, g + 1, g + 2, g + 3, g + 4, g + 5,
       'base-' || g
FROM generate_series(1, 10000) g;
INSERT INTO dsu_heap SELECT * FROM dsu_sift;
INSERT INTO dsu_idx_t SELECT * FROM dsu_sift;

CREATE INDEX dsu_idx ON dsu_idx_t
    USING sift_col (k, t0, t1, grp, val, c1, c2, c3, c4, c5, c6, note)
    WITH (key_order = 'k');

SELECT busy FROM sift.table_maintain('dsu_sift');
SELECT sift.maintain('dsu_idx') IS NOT NULL AS maintained;
VACUUM (FREEZE, ANALYZE) dsu_heap, dsu_idx_t;
ANALYZE dsu_sift;

CREATE FUNCTION dsu_stored_agg_used(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE ln text; has_zero boolean := false; has_stored boolean := false;
BEGIN
    FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) ' || q LOOP
        IF ln LIKE '%Granules: 0 scanned%' THEN has_zero := true; END IF;
        IF ln LIKE '%answered from stored aggregates%' THEN has_stored := true; END IF;
    END LOOP;
    RETURN has_zero AND has_stored;
END $$;

-- 3) SEC_AGG_TOTALS before and after a disjoint col_delta UPDATE on `note`
SELECT dsu_stored_agg_used('SELECT count(*), sum(val) FROM dsu_sift') AS totals_before;
UPDATE dsu_sift SET note = 'touched' WHERE k = 1;
UPDATE dsu_heap SET note = 'touched' WHERE k = 1;
SELECT dsu_stored_agg_used('SELECT count(*), sum(val) FROM dsu_sift') AS totals_after_disjoint;

-- 4) sift_table sort-key point lookup under disjoint col_delta
SELECT count(*) AS diff_point_lookup FROM (
    (SELECT k, val, note FROM dsu_sift WHERE k = 5000 EXCEPT ALL
     SELECT k, val, note FROM dsu_heap WHERE k = 5000)
    UNION ALL
    (SELECT k, val, note FROM dsu_heap WHERE k = 5000 EXCEPT ALL
     SELECT k, val, note FROM dsu_sift WHERE k = 5000)
) d;

-- 1) Unmaintained UPDATE on second time column (t1), INSERT (L0), and DELETE (pend_del)
UPDATE dsu_sift  SET t1 = timestamptz '2026-06-15 12:00:00+00', val = val + 1000 WHERE k IN (10, 20, 30, 40, 50);
UPDATE dsu_heap  SET t1 = timestamptz '2026-06-15 12:00:00+00', val = val + 1000 WHERE k IN (10, 20, 30, 40, 50);
UPDATE dsu_idx_t SET t1 = timestamptz '2026-06-15 12:00:00+00', val = val + 1000 WHERE k IN (10, 20, 30, 40, 50);

-- 2) Non-HOT TID remap (wide note forces new heap block) followed by DELETE (pend_del)
UPDATE dsu_idx_t SET note = repeat('x', 2000), val = val + 777 WHERE k = 77;
UPDATE dsu_heap  SET note = repeat('x', 2000), val = val + 777 WHERE k = 77;
DELETE FROM dsu_idx_t WHERE k IN (50, 77);
DELETE FROM dsu_sift  WHERE k IN (50, 77);
DELETE FROM dsu_heap  WHERE k IN (50, 77);

INSERT INTO dsu_sift VALUES
    (10001, '2024-01-05+00', '2026-06-16 00:00:00+00', 'g1', 500, 1,2,3,4,5,6, 'l0-1'),
    (10002, '2024-01-06+00', '2026-06-17 00:00:00+00', 'g2', 600, 1,2,3,4,5,6, 'l0-2');
INSERT INTO dsu_heap VALUES
    (10001, '2024-01-05+00', '2026-06-16 00:00:00+00', 'g1', 500, 1,2,3,4,5,6, 'l0-1'),
    (10002, '2024-01-06+00', '2026-06-17 00:00:00+00', 'g2', 600, 1,2,3,4,5,6, 'l0-2');
INSERT INTO dsu_idx_t VALUES
    (10001, '2024-01-05+00', '2026-06-16 00:00:00+00', 'g1', 500, 1,2,3,4,5,6, 'l0-1'),
    (10002, '2024-01-06+00', '2026-06-17 00:00:00+00', 'g2', 600, 1,2,3,4,5,6, 'l0-2');

-- Parity on sift_table raw agg on t1
SELECT count(*) AS diff_sift_t1_agg FROM (
    (SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_sift WHERE t1 >= '2026-06-01+00' GROUP BY grp
     EXCEPT ALL
     SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_heap WHERE t1 >= '2026-06-01+00' GROUP BY grp)
    UNION ALL
    (SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_heap WHERE t1 >= '2026-06-01+00' GROUP BY grp
     EXCEPT ALL
     SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_sift WHERE t1 >= '2026-06-01+00' GROUP BY grp)
) d;

-- Force index paths on dsu_idx_t
SET enable_seqscan = off;

SELECT count(*) AS diff_idx_t1_agg FROM (
    (SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_idx_t WHERE t1 >= '2026-06-01+00' GROUP BY grp
     EXCEPT ALL
     SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_heap  WHERE t1 >= '2026-06-01+00' GROUP BY grp)
    UNION ALL
    (SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_heap  WHERE t1 >= '2026-06-01+00' GROUP BY grp
     EXCEPT ALL
     SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_idx_t WHERE t1 >= '2026-06-01+00' GROUP BY grp)
) d;

SELECT count(*) AS diff_idx_t0_agg FROM (
    (SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_idx_t WHERE t0 >= '2024-01-25+00' GROUP BY grp
     EXCEPT ALL
     SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_heap  WHERE t0 >= '2024-01-25+00' GROUP BY grp)
    UNION ALL
    (SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_heap  WHERE t0 >= '2024-01-25+00' GROUP BY grp
     EXCEPT ALL
     SELECT grp, count(*) AS c, sum(val) AS s FROM dsu_idx_t WHERE t0 >= '2024-01-25+00' GROUP BY grp)
) d;

SELECT count(*) AS diff_idx_topn_t1 FROM (
    (SELECT k, t1, val FROM (SELECT k, t1, val FROM dsu_idx_t WHERE t1 >= '2026-06-01+00' ORDER BY t1 DESC, k DESC LIMIT 5) a
     EXCEPT ALL
     SELECT k, t1, val FROM (SELECT k, t1, val FROM dsu_heap  WHERE t1 >= '2026-06-01+00' ORDER BY t1 DESC, k DESC LIMIT 5) b)
    UNION ALL
    (SELECT k, t1, val FROM (SELECT k, t1, val FROM dsu_heap  WHERE t1 >= '2026-06-01+00' ORDER BY t1 DESC, k DESC LIMIT 5) b
     EXCEPT ALL
     SELECT k, t1, val FROM (SELECT k, t1, val FROM dsu_idx_t WHERE t1 >= '2026-06-01+00' ORDER BY t1 DESC, k DESC LIMIT 5) a)
) d;

-- Verify non-HOT remapped + deleted row k=77 is not resurrected
SELECT count(*) AS resurrected_k77 FROM dsu_idx_t WHERE k = 77;

RESET enable_seqscan;
DROP FUNCTION dsu_stored_agg_used(text);
DROP TABLE dsu_idx_t, dsu_heap, dsu_sift;
DROP EXTENSION pg_sift;
