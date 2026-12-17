-- Wave 9 Track 1B (T1-11): Multi-dimension covered star joins on sift_preagg
-- (>= 2 ordinary lookup dimensions, INNER/LEFT combinations, and FILTER on dim).
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE t1b_dim_a (
    a_id   int4 PRIMARY KEY,
    a_grp  text NOT NULL,
    a_tier int4 NOT NULL
);

CREATE TEMP TABLE t1b_dim_b (
    b_id   int4 PRIMARY KEY,
    b_code text NOT NULL
);

CREATE TEMP TABLE t1b_dim_c (
    c_id   int4 PRIMARY KEY,
    c_lbl  text NOT NULL
);

INSERT INTO t1b_dim_a VALUES
    (1, 'g1', 1), (2, 'g1', 2), (3, 'g2', 1), (4, 'g2', 2), (5, 'g3', 1);
INSERT INTO t1b_dim_b VALUES
    (10, 'b_x'), (20, 'b_y'), (30, 'b_z');
INSERT INTO t1b_dim_c VALUES
    (100, 'c_lo'), (200, 'c_hi');

CREATE TEMP TABLE t1b_star_facts (
    id     int4 NOT NULL,
    a_id   int4 NOT NULL,
    b_id   int4 NOT NULL,
    c_id   int4 NOT NULL,
    val    int4 NOT NULL
);

INSERT INTO t1b_star_facts
SELECT g,
       (g % 6) + 1,
       ((g % 4) + 1) * 10,
       ((g % 2) + 1) * 100,
       (g * 13) % 100
FROM generate_series(1, 4096) g;

CREATE INDEX t1b_star_col ON t1b_star_facts
    USING sift_col (a_id, b_id, c_id, val);

CREATE INDEX t1b_star_pa ON t1b_star_facts
    USING sift_preagg (a_id, b_id, c_id) INCLUDE (val)
    WITH (measures = 'count(*), sum(val)', granularity = 'granule', base = 't1b_star_col');

VACUUM ANALYZE t1b_dim_a;
VACUUM ANALYZE t1b_dim_b;
VACUUM ANALYZE t1b_dim_c;
VACUUM ANALYZE t1b_star_facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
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

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 11a. Two INNER-joined lookup dimensions on preagg
SELECT pg_temp.check_parity($$
    SELECT a.a_grp, b.b_code, count(*), sum(f.val)
    FROM t1b_star_facts f
    JOIN t1b_dim_a a ON a.a_id = f.a_id
    JOIN t1b_dim_b b ON b.b_id = f.b_id
    GROUP BY 1, 2 ORDER BY 1, 2
$$) AS two_inner_parity;

SELECT (p ~ 'Sift.*Aggregate') AS uses_sift_agg,
       (p ~ '"Derived Index": "t1b_star_pa"') AS picks_star_pa,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_2dim
FROM (
    SELECT pg_temp.plan_json($$
        SELECT a.a_grp, b.b_code, count(*), sum(f.val)
        FROM t1b_star_facts f
        JOIN t1b_dim_a a ON a.a_id = f.a_id
        JOIN t1b_dim_b b ON b.b_id = f.b_id
        GROUP BY 1, 2
    $$) AS p
) q;

-- 11b. Three lookup dimensions (INNER + LEFT + INNER) with unmatched rows
SELECT pg_temp.check_parity($$
    SELECT a.a_grp, b.b_code, c.c_lbl, count(*), sum(f.val)
    FROM t1b_star_facts f
    JOIN t1b_dim_a a ON a.a_id = f.a_id
    LEFT JOIN t1b_dim_b b ON b.b_id = f.b_id
    JOIN t1b_dim_c c ON c.c_id = f.c_id
    GROUP BY 1, 2, 3 ORDER BY 1, 2 NULLS LAST, 3
$$) AS three_dim_left_parity;

SELECT (p ~ '"Derived Index": "t1b_star_pa"') AS picks_star_pa_3dim,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_3dim
FROM (
    SELECT pg_temp.plan_json($$
        SELECT a.a_grp, b.b_code, c.c_lbl, count(*), sum(f.val)
        FROM t1b_star_facts f
        JOIN t1b_dim_a a ON a.a_id = f.a_id
        LEFT JOIN t1b_dim_b b ON b.b_id = f.b_id
        JOIN t1b_dim_c c ON c.c_id = f.c_id
        GROUP BY 1, 2, 3
    $$) AS p
) q;

-- 11c. Multi-dim star join with FILTER over cube dimensions
SELECT pg_temp.check_parity($$
    SELECT a.a_grp, b.b_code,
           count(*) AS total_cnt,
           count(*) FILTER (WHERE f.c_id = 100) AS c100_cnt,
           sum(f.val) FILTER (WHERE f.c_id = 200) AS c200_sum
    FROM t1b_star_facts f
    JOIN t1b_dim_a a ON a.a_id = f.a_id
    JOIN t1b_dim_b b ON b.b_id = f.b_id
    GROUP BY 1, 2 ORDER BY 1, 2
$$) AS star_filter_parity;

SELECT (p ~ '"Derived Index": "t1b_star_pa"') AS picks_star_pa_flt,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_star_filter
FROM (
    SELECT pg_temp.plan_json($$
        SELECT a.a_grp, b.b_code,
               count(*) AS total_cnt,
               count(*) FILTER (WHERE f.c_id = 100) AS c100_cnt,
               sum(f.val) FILTER (WHERE f.c_id = 200) AS c200_sum
        FROM t1b_star_facts f
        JOIN t1b_dim_a a ON a.a_id = f.a_id
        JOIN t1b_dim_b b ON b.b_id = f.b_id
        GROUP BY 1, 2
    $$) AS p
) q;

DROP TABLE t1b_star_facts, t1b_dim_a, t1b_dim_b, t1b_dim_c;
DROP EXTENSION pg_sift;
