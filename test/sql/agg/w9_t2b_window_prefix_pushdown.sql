-- Wave 9 Track 2B (T2-10): Window pushdown with distinct/prefix-compatible
-- PARTITION BY / ORDER BY clauses and WindowAgg sort elision.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE w9_t2b_win (
    grp int NOT NULL,
    k1 int NOT NULL,
    k2 int NOT NULL,
    val int NOT NULL
);
INSERT INTO w9_t2b_win
SELECT g % 10,
       (g / 10) % 250,
       (g * 7) % 13,
       (g * 19) % 100
FROM generate_series(1, 5000) g;
CREATE INDEX w9_t2b_win_col ON w9_t2b_win USING sift_col (grp, k1, k2, val);
VACUUM (FREEZE, ANALYZE) w9_t2b_win;

CREATE FUNCTION pg_temp.check_win(q text)
RETURNS TABLE (uses_sift_win bool, uses_sift_agg bool, no_pg_sort bool, parity bool) LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    ptxt text;
    d bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO p;
    ptxt := p::text;
    uses_sift_win := (ptxt ~ '"Custom Plan Provider": "Sift Window"');
    uses_sift_agg := (ptxt ~ '"Custom Plan Provider": "Sift Aggregate"');
    no_pg_sort := NOT (ptxt ~ '"Node Type": "(Incremental )?Sort"');
    EXECUTE 'CREATE TEMP TABLE _w_sift ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = off;
    RESET enable_seqscan;
    EXECUTE 'CREATE TEMP TABLE _w_pg ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _w_sift EXCEPT ALL SELECT * FROM _w_pg)
        UNION ALL
        (SELECT * FROM _w_pg EXCEPT ALL SELECT * FROM _w_sift)
    ) x;
    parity := (d = 0);
    DROP TABLE _w_sift, _w_pg;
    RETURN NEXT;
END $$;

-- 1. Direct Sift Window pushdown with prefix-compatible ORDER BY (k1 vs k1, k2)
SELECT 'sift_win_prefix' AS tag, (pg_temp.check_win($q$
    SELECT grp, k1, k2, val,
           sum(val) OVER (PARTITION BY grp ORDER BY k1 ROWS BETWEEN 2 PRECEDING AND CURRENT ROW) AS roll_k1,
           sum(val) OVER (PARTITION BY grp ORDER BY k1, k2 ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS roll_k12
    FROM w9_t2b_win
    WHERE k2 = 0
$q$)).*;

-- 2. WindowAgg over Sift Aggregate with multiple prefix-compatible window clauses
-- (PARTITION BY grp, PARTITION BY grp ORDER BY k1, PARTITION BY grp ORDER BY k1, k2)
SELECT 'agg_multi_win_elide' AS tag, (pg_temp.check_win($q$
    SELECT grp, k1, k2, sum(val) AS tot,
           sum(sum(val)) OVER (PARTITION BY grp) AS part_tot,
           lag(sum(val)) OVER (PARTITION BY grp ORDER BY k1, k2) AS prev_tot
    FROM w9_t2b_win
    GROUP BY grp, k1, k2
$q$)).*;

-- 3. CTE containing WindowAgg over Sift Aggregate with outer ORDER BY matching
-- the window's (PARTITION BY, ORDER BY) — elides outer Sort via window_wants
SELECT 'cte_win_outer_match' AS tag, (pg_temp.check_win($q$
    WITH w AS (
        SELECT grp, k1, sum(val) AS tot,
               lag(sum(val)) OVER (PARTITION BY grp ORDER BY k1) AS prev_tot
        FROM w9_t2b_win
        GROUP BY grp, k1
    )
    SELECT grp, k1, tot, prev_tot
    FROM w
    ORDER BY grp, k1
$q$)).*;

-- 4. CTE containing WindowAgg over Sift Aggregate with outer ORDER BY extending
-- the window's (PARTITION BY, ORDER BY) with an extra group key
SELECT 'cte_win_outer_extend' AS tag, (pg_temp.check_win($q$
    WITH w AS (
        SELECT grp, k1, k2, sum(val) AS tot,
               sum(sum(val)) OVER (PARTITION BY grp ORDER BY k1) AS running_k1
        FROM w9_t2b_win
        GROUP BY grp, k1, k2
    )
    SELECT grp, k1, k2, tot, running_k1
    FROM w
    ORDER BY grp, k1, k2
$q$)).*;

-- 5. Safety check: peer-sensitive rank() on shorter ORDER BY k1 alongside ORDER BY k1, k2
-- must preserve exact PG parity (never collapse distinct peer definitions)
SELECT 'peer_rank_safety' AS tag, parity FROM pg_temp.check_win($q$
    SELECT grp, k1, k2,
           rank() OVER (PARTITION BY grp ORDER BY k1) AS rk1,
           sum(val) OVER (PARTITION BY grp ORDER BY k1, k2 ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS s12
    FROM w9_t2b_win
    WHERE grp < 3
    ORDER BY grp, k1, k2, val
$q$);

DROP TABLE w9_t2b_win;
