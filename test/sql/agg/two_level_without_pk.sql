-- Wave 9 Track 2B (T2-9): Two-stage aggregation without unique row identifiers.
-- Verifies Sift Two-Level Aggregate activation and exact PG parity when arm
-- sub-selects have no primary key or unique index.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE w9_t2b_items (
    grp int NOT NULL,
    sub int NOT NULL,
    flag int NOT NULL,
    val int,
    amt numeric(10, 2)
);
INSERT INTO w9_t2b_items
SELECT g % 12,
       g % 47,
       1 + (g % 3),
       CASE WHEN g % 19 = 0 THEN NULL ELSE (g * 17) % 500 END,
       CASE WHEN g % 23 = 0 THEN NULL ELSE ((g * 13) % 1000) / 10.0 END
FROM generate_series(1, 6000) g;
CREATE INDEX w9_t2b_items_col ON w9_t2b_items USING sift_col (grp, sub, flag, val, amt);
VACUUM (FREEZE, ANALYZE) w9_t2b_items;

CREATE FUNCTION pg_temp.check_two(q text)
RETURNS TABLE (uses_two bool, parity bool) LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    d bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO p;
    uses_two := jsonb_path_exists(p, 'lax $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    EXECUTE 'CREATE TEMP TABLE _t2_sift ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = off;
    RESET enable_seqscan;
    EXECUTE 'CREATE TEMP TABLE _t2_pg ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _t2_sift EXCEPT ALL SELECT * FROM _t2_pg)
        UNION ALL
        (SELECT * FROM _t2_pg EXCEPT ALL SELECT * FROM _t2_sift)
    ) x;
    parity := (d = 0);
    DROP TABLE _t2_sift, _t2_pg;
    RETURN NEXT;
END $$;

-- 1. Single sub-select without any unique key / PK
SELECT 'single_sub' AS tag, (pg_temp.check_two($q$
    SELECT grp, count(*) AS cells, sum(cnt) AS total_rows, sum(tot) AS total_val,
           count(DISTINCT sub) AS distinct_sub
    FROM (
        SELECT grp, sub, count(*) AS cnt, sum(val) AS tot
        FROM w9_t2b_items
        GROUP BY grp, sub
    ) s
    GROUP BY grp
    ORDER BY grp
$q$)).*;

-- 2. Multi-arm UNION ALL over same table without unique key / PK
SELECT 'union_arms' AS tag, (pg_temp.check_two($q$
    SELECT grp, sum(cnt) AS total_rows, max(hi) AS max_val, min(lo) AS min_val
    FROM (
        SELECT grp, sub, count(*) AS cnt, max(val) AS hi, min(val) AS lo
        FROM w9_t2b_items WHERE flag = 1
        GROUP BY grp, sub
        UNION ALL
        SELECT grp, sub, count(*) AS cnt, max(val) AS hi, min(val) AS lo
        FROM w9_t2b_items WHERE flag = 2
        GROUP BY grp, sub
    ) u
    GROUP BY grp
    HAVING sum(cnt) > 100
    ORDER BY grp
$q$)).*;

-- 3. Grouped aggregate over UNION ALL rewritten via union_partial into two-level
SELECT 'union_partial_grouped' AS tag, (pg_temp.check_two($q$
    SELECT grp, count(*) AS n, sum(val) AS s, avg(amt) AS a
    FROM (
        SELECT grp, val, amt FROM w9_t2b_items WHERE flag = 1
        UNION ALL
        SELECT grp, val, amt FROM w9_t2b_items WHERE flag = 3
    ) u
    GROUP BY grp
    ORDER BY grp
$q$)).*;

-- 4. Ungrouped aggregate over UNION ALL without unique key
SELECT 'union_partial_ungrouped' AS tag, (pg_temp.check_two($q$
    SELECT count(*) AS n, sum(val) AS s, min(val) AS lo, max(val) AS hi
    FROM (
        SELECT val FROM w9_t2b_items WHERE flag = 1
        UNION ALL
        SELECT val FROM w9_t2b_items WHERE flag = 2
    ) u
$q$)).*;

-- 5. GROUPING SETS over single sub-select without unique key
SELECT 'grouping_sets' AS tag, (pg_temp.check_two($q$
    SELECT grp, flag, grouping(grp, flag) AS gmask, sum(cnt) AS rows_sum
    FROM (
        SELECT grp, flag, sub, count(*) AS cnt
        FROM w9_t2b_items
        GROUP BY grp, flag, sub
    ) s
    GROUP BY GROUPING SETS ((grp, flag), (grp), ())
$q$)).*;

DROP TABLE w9_t2b_items;
