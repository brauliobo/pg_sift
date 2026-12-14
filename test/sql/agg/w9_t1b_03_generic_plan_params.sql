-- Wave 9 Track 1B (T1-9): Parameterized predicates in generic plans
-- (PREPARE + SET plan_cache_mode = force_generic_plan) activating sift_preagg.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE t1b_param (
    id        int4 NOT NULL,
    grp_id    int4 NOT NULL,
    tag       text NOT NULL,
    ev_date   date NOT NULL,
    val       int4 NOT NULL,
    active    bool NOT NULL
);

INSERT INTO t1b_param
SELECT g,
       (g % 8) + 1,
       (ARRAY['a', 'b', 'c', 'd'])[(g % 4) + 1],
       DATE '2025-01-01' + (g % 120),
       (g * 11) % 100,
       (g % 5 <> 0)
FROM generate_series(1, 8192) g;

CREATE INDEX t1b_param_col ON t1b_param
    USING sift_col (grp_id, tag, ev_date, val, active)
    WITH (key_order = 'ev_date');

CREATE INDEX t1b_param_pa ON t1b_param
    USING sift_preagg (grp_id, tag, ev_date) INCLUDE (val)
    WITH (measures = 'count(*), sum(val)', granularity = 'granule', base = 't1b_param_col')
    WHERE active;

VACUUM ANALYZE t1b_param;

SET plan_cache_mode = force_generic_plan;
SET enable_seqscan = off;

PREPARE q_eq_range(int4, date, date) AS
    SELECT grp_id, tag, count(*) AS cnt, sum(val) AS tot
    FROM t1b_param
    WHERE active AND grp_id = $1 AND ev_date >= $2 AND ev_date < $3
    GROUP BY 1, 2 ORDER BY 1, 2;

PREPARE q_any_arr(int4[], text) AS
    SELECT grp_id, count(*) AS cnt, sum(val) AS tot
    FROM t1b_param
    WHERE active AND grp_id = ANY($1) AND tag = $2
    GROUP BY 1 ORDER BY 1;

CREATE OR REPLACE FUNCTION pg_temp.exec_plan_uses_preagg(stmt text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || stmt INTO j;
    RETURN (j::text ~ '"Derived Index": "t1b_param_pa"') AND (j::text ~ '"Answered From Stored Aggregates": [1-9]');
END $$;

CREATE OR REPLACE FUNCTION pg_temp.check_exec_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

-- 9a. Generic plan uses preagg for scalar equality + date range params
SELECT pg_temp.exec_plan_uses_preagg($$EXECUTE q_eq_range(2, DATE '2025-01-15', DATE '2025-04-01')$$) AS generic_eq_range_preagg;
SELECT pg_temp.exec_plan_uses_preagg($$EXECUTE q_eq_range(5, DATE '2025-02-01', DATE '2025-04-20')$$) AS generic_eq_range_preagg_2;

-- 9b. Generic plan uses preagg for = ANY($1) array param + text param
SELECT pg_temp.exec_plan_uses_preagg($$EXECUTE q_any_arr(ARRAY[1, 3, 5], 'a')$$) AS generic_any_arr_preagg;

-- 9c. Exact parity of EXECUTE vs sift.enable_agg = off
SET sift.enable_agg = on;
CREATE TEMP TABLE _e1 AS EXECUTE q_eq_range(2, DATE '2025-01-15', DATE '2025-04-01');
CREATE TEMP TABLE _e2 AS EXECUTE q_any_arr(ARRAY[1, 3, 5], 'a');
SET sift.enable_agg = off;
CREATE TEMP TABLE _r1 AS EXECUTE q_eq_range(2, DATE '2025-01-15', DATE '2025-04-01');
CREATE TEMP TABLE _r2 AS EXECUTE q_any_arr(ARRAY[1, 3, 5], 'a');
RESET sift.enable_agg;

SELECT count(*) AS diff_eq_range FROM (
    (SELECT * FROM _e1 EXCEPT ALL SELECT * FROM _r1)
    UNION ALL
    (SELECT * FROM _r1 EXCEPT ALL SELECT * FROM _e1)
) x;

SELECT count(*) AS diff_any_arr FROM (
    (SELECT * FROM _e2 EXCEPT ALL SELECT * FROM _r2)
    UNION ALL
    (SELECT * FROM _r2 EXCEPT ALL SELECT * FROM _e2)
) x;

DEALLOCATE q_eq_range;
DEALLOCATE q_any_arr;
RESET plan_cache_mode;
RESET enable_seqscan;

DROP TABLE _e1, _e2, _r1, _r2, t1b_param;
DROP EXTENSION pg_sift;
