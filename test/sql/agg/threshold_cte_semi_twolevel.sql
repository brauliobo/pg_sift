-- Wave 10 Lane w10-c2 (C6-C12): threshold CTEs, semi/anti two-level joins,
-- grouped/bounded CTE error proofs, materialized CTE chains, heterogeneous
-- UNION ALL arms, unified partial aggregation, and ordered/bounded arms.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 100;
SET random_page_cost = 100;

CREATE TABLE w10_fact (
    id       int4 PRIMARY KEY,
    grp_id   int4,
    cat_id   int4 NOT NULL,
    flag     int4 NOT NULL,
    val_num  int4 NOT NULL,
    denom    int4 NOT NULL,
    fval     float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w10_fact
SELECT g,
       CASE WHEN g % 17 = 0 THEN NULL ELSE (g % 12) + 1 END,
       (g % 4) + 1,
       g % 3,
       (g % 25) + 1,
       (g % 5) + 1,
       ((g % 20) + 1) * 0.5
FROM generate_series(1, 2400) g;

CREATE INDEX w10_fact_col ON w10_fact USING sift_col (id, grp_id, cat_id, flag, val_num, denom, fval);

CREATE TABLE w10_other (
    id       int4 PRIMARY KEY,
    grp_id   int4,
    cat_id   int4 NOT NULL,
    score    int4 NOT NULL,
    val_num  int4 NOT NULL,
    fval     float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w10_other
SELECT g,
       (g % 10) + 1,
       (g % 4) + 1,
       (g % 100),
       (g % 15) + 2,
       ((g % 10) + 1) * 1.25
FROM generate_series(1, 1200) g;

CREATE INDEX w10_other_col ON w10_other USING sift_col (id, grp_id, cat_id, score, val_num, fval);

CREATE TABLE w10_heap (
    id       int4 PRIMARY KEY,
    grp_id   int4 NOT NULL,
    val_num  int4 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w10_heap
SELECT g, (g % 8) + 1, (g % 10) + 5
FROM generate_series(1, 120) g;

-- Dimension table with duplicate keys and NULLs for semi/anti tests
CREATE TABLE w10_dim (
    dim_id   int4 PRIMARY KEY,
    grp_id   int4,
    weight   int4 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w10_dim VALUES
    (1, 1, 10), (2, 1, 20), (3, 2, 15), (4, 3, 5), (5, 3, 25),
    (6, 5, 30), (7, 6, 8), (8, NULL, 12), (9, 8, 40), (10, 8, 50);

-- Dimension without NULLs for IS NOT DISTINCT FROM anti-join contrast
CREATE TABLE w10_dim_nn (
    dim_id   int4 PRIMARY KEY,
    grp_id   int4 NOT NULL,
    weight   int4 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w10_dim_nn VALUES
    (1, 2, 10), (2, 4, 20), (3, 6, 30), (4, 8, 40);

VACUUM ANALYZE w10_fact, w10_other, w10_heap, w10_dim, w10_dim_nn;

CREATE FUNCTION w10_plan(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j json;
BEGIN
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || sql INTO j;
    RETURN j::text;
END $$;

CREATE FUNCTION w10_parity(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE n_a int; n_b int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE _w10_on ON COMMIT DROP AS ' || sql;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _w10_off ON COMMIT DROP AS ' || sql;
    SELECT count(*) INTO n_a FROM (SELECT * FROM _w10_on EXCEPT ALL SELECT * FROM _w10_off) d;
    SELECT count(*) INTO n_b FROM (SELECT * FROM _w10_off EXCEPT ALL SELECT * FROM _w10_on) d;
    DROP TABLE _w10_on, _w10_off;
    IF n_a <> 0 OR n_b <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: on-off=% off-on=%', n_a, n_b;
    END IF;
    RETURN 'OK';
END $$;

CREATE FUNCTION w10_err(sql text, enable_agg bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
    PERFORM set_config('sift.enable_agg', CASE WHEN enable_agg THEN 'on' ELSE 'off' END, true);
    EXECUTE sql INTO r;
    RETURN 'OK:' || COALESCE(r, 'null');
EXCEPTION WHEN OTHERS THEN
    RETURN 'ERR:' || SQLSTATE;
END $$;

-- C6a: Two aggregate inputs (primary aggregate joined to threshold aggregate CTE)
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH primary_agg AS (
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_fact
        WHERE grp_id IS NOT NULL
        GROUP BY grp_id, cat_id
    ),
    thresh AS (
        SELECT grp_id, sum(val_num) AS tot
        FROM w10_other
        GROUP BY grp_id
        HAVING sum(val_num) > 400
    )
    SELECT p.cat_id, count(*) AS cnt, sum(p.s) AS total_s, max(t.tot) AS max_tot
    FROM primary_agg p
    JOIN thresh t ON t.grp_id = p.grp_id
    GROUP BY p.cat_id
    ORDER BY p.cat_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C6b: Two aggregate inputs with LEFT JOIN
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH a1 AS (
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_fact
        GROUP BY grp_id, cat_id
    ),
    a2 AS (
        SELECT grp_id, count(*) AS c
        FROM w10_other
        GROUP BY grp_id
        HAVING count(*) > 55
    )
    SELECT a1.cat_id, count(*) AS cnt, sum(COALESCE(a2.c, 0)) AS sum_c
    FROM a1
    LEFT JOIN a2 ON a2.grp_id = a1.grp_id
    GROUP BY a1.cat_id
    ORDER BY a1.cat_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C7a: Two-level SEMI join (EXISTS with duplicates in dim and NULL keys in fact)
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH cells AS (
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_fact
        GROUP BY grp_id, cat_id
        UNION ALL
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_other
        GROUP BY grp_id, cat_id
    )
    SELECT c.cat_id, count(*) AS cnt, count(DISTINCT c.grp_id) AS dcnt, sum(c.s) AS total_s
    FROM cells c
    WHERE EXISTS (
        SELECT 1 FROM w10_dim d
        WHERE d.grp_id = c.grp_id AND d.weight >= 10
    )
    GROUP BY c.cat_id
    ORDER BY c.cat_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C7b: Two-level ANTI join (NOT EXISTS with NULLs in fact and dim)
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH cells AS (
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_fact
        GROUP BY grp_id, cat_id
        UNION ALL
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_other
        GROUP BY grp_id, cat_id
    )
    SELECT c.cat_id, count(*) AS cnt, sum(c.s) AS total_s
    FROM cells c
    WHERE NOT EXISTS (
        SELECT 1 FROM w10_dim d
        WHERE d.grp_id = c.grp_id AND d.weight >= 15
    )
    GROUP BY c.cat_id
    ORDER BY c.cat_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C7c: Two-level ANTI join with IS NOT DISTINCT FROM (NULL matches NULL in dim)
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH cells AS (
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_fact
        GROUP BY grp_id, cat_id
        UNION ALL
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_other
        GROUP BY grp_id, cat_id
    )
    SELECT c.cat_id, count(*) AS cnt, sum(c.s) AS total_s
    FROM cells c
    WHERE NOT EXISTS (
        SELECT 1 FROM w10_dim d
        WHERE d.grp_id IS NOT DISTINCT FROM c.grp_id
    )
    GROUP BY c.cat_id
    ORDER BY c.cat_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C7d: Combined SEMI + ANTI two-level joins
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH cells AS (
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_fact
        GROUP BY grp_id, cat_id
        UNION ALL
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_other
        GROUP BY grp_id, cat_id
    )
    SELECT c.cat_id, count(*) AS cnt, count(DISTINCT c.grp_id) AS dcnt, sum(c.s) AS total_s
    FROM cells c
    WHERE EXISTS (SELECT 1 FROM w10_dim d WHERE d.grp_id = c.grp_id)
      AND NOT EXISTS (SELECT 1 FROM w10_dim_nn n WHERE n.grp_id = c.grp_id)
    GROUP BY c.cat_id
    ORDER BY c.cat_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C8a: Shared MATERIALIZED CTE with raising WHERE read by grouped + bounded readers
SELECT (p ~ 'Sift.*Aggregate') AS pushed, NOT (p ~ 'CTE Scan') AS inlined, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH base AS MATERIALIZED (
        SELECT grp_id, cat_id, val_num
        FROM w10_fact
        WHERE 100 / denom > 0
    ),
    r1 AS (
        SELECT cat_id AS k, sum(val_num) AS v
        FROM base
        GROUP BY cat_id
        HAVING sum(val_num) > 0
        ORDER BY v DESC, cat_id
        LIMIT 3 OFFSET 1
    ),
    r2 AS (
        SELECT grp_id AS k, count(*) AS v
        FROM base
        GROUP BY grp_id
        HAVING count(*) > 5
        ORDER BY v DESC, grp_id
        LIMIT 5
    )
    SELECT 1 AS arm, k, v FROM r1
    UNION ALL
    SELECT 2 AS arm, k, v FROM r2
    ORDER BY 1, 2
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C8b: Error-order safety: LIMIT 0 on grouped reader must preserve CTE raise
SELECT w10_err(q, true) = w10_err(q, false) AS raise_parity, w10_err(q, true) AS err_code
FROM (VALUES ($$
    WITH base AS MATERIALIZED (
        SELECT grp_id, val_num
        FROM w10_fact
        WHERE 100 / (id % 5) > 0
    ),
    r1 AS (SELECT grp_id, sum(val_num) AS s FROM base GROUP BY grp_id ORDER BY s DESC LIMIT 0),
    r2 AS (SELECT grp_id, count(*) AS c FROM base GROUP BY grp_id ORDER BY c DESC LIMIT 0)
    SELECT (COALESCE((SELECT sum(s) FROM r1), 0) + COALESCE((SELECT sum(c) FROM r2), 0))::text
$$)) AS t(q);

-- C8c: Error-order safety: CTE WHERE raise fires before post-agg HAVING raise
SELECT w10_err(q, true) = w10_err(q, false) AS raise_parity, w10_err(q, true) AS err_code
FROM (VALUES ($$
    WITH base AS MATERIALIZED (
        SELECT grp_id, val_num
        FROM w10_fact
        WHERE 100 / (id % 5) > 0
    ),
    r1 AS (SELECT grp_id, sum(val_num) AS s FROM base GROUP BY grp_id HAVING sum(val_num) > 0 ORDER BY s DESC LIMIT 3),
    r2 AS (SELECT grp_id, sum(val_num) AS s FROM base GROUP BY grp_id HAVING sum(val_num) > 0 ORDER BY s ASC LIMIT 3)
    SELECT (COALESCE((SELECT sum(s) FROM r1), 0) + COALESCE((SELECT sum(s) FROM r2), 0))::text
$$)) AS t(q);

-- C9: Materialized aggregate producer in CTE chain does not poison dependent CTEs
SELECT (p ~ 'Sift.*Aggregate') AS pushed, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH agg_prod AS MATERIALIZED (
        SELECT grp_id, avg(fval) AS avg_f, sum(val_num) AS sum_v
        FROM w10_other
        GROUP BY grp_id
    ),
    enriched AS (
        SELECT f.grp_id, f.cat_id, f.val_num, a.sum_v
        FROM w10_fact f
        JOIN agg_prod a ON a.grp_id = f.grp_id
    )
    SELECT 1 AS arm, cat_id, sum(val_num) AS s FROM enriched GROUP BY cat_id
    UNION ALL
    SELECT 2 AS arm, cat_id, max(sum_v) AS s FROM enriched GROUP BY cat_id
    ORDER BY 1, 2
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C10a: Two-level aggregate over heterogeneous UNION ALL arms (different Sift tables)
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH u AS (
        SELECT grp_id, sum(val_num) AS s FROM w10_fact WHERE grp_id IS NOT NULL GROUP BY grp_id
        UNION ALL
        SELECT grp_id, sum(val_num) AS s FROM w10_other WHERE grp_id IS NOT NULL GROUP BY grp_id
    )
    SELECT grp_id, count(*) AS n_arms, sum(s) AS total_s
    FROM u
    GROUP BY grp_id
    ORDER BY grp_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C10b: Two-level aggregate over mixed Sift + plain heap table UNION ALL arms
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH u AS (
        SELECT grp_id, sum(val_num) AS s FROM w10_fact WHERE grp_id IS NOT NULL GROUP BY grp_id
        UNION ALL
        SELECT grp_id, sum(val_num) AS s FROM w10_heap GROUP BY grp_id
    )
    SELECT count(*) AS n_arms, sum(s) AS total_s
    FROM u
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C11: Unified partial aggregation on UNION ALL CTE with branch-specific filters + disjoint float/distinct aggs
SELECT (p ~ 'Sift.*Aggregate') AS pushed, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH u AS (
        SELECT 'a'::text AS tag, cat_id, val_num, fval FROM w10_fact WHERE flag = 1
        UNION ALL
        SELECT 'b'::text AS tag, cat_id, val_num, fval FROM w10_other WHERE score >= 40
    )
    SELECT tag, cat_id,
           count(*) AS cnt,
           sum(val_num) AS sum_v,
           sum(DISTINCT val_num) AS sum_dv,
           round(avg(fval)::numeric, 4) AS avg_f
    FROM u
    WHERE val_num >= 5
    GROUP BY tag, cat_id
    ORDER BY tag, cat_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C12a: Bounded & ordered aggregate arm (ORDER BY + LIMIT + OFFSET) in two-level planner
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH top_grps AS (
        SELECT grp_id, cat_id, sum(val_num) AS s
        FROM w10_fact
        WHERE grp_id IS NOT NULL
        GROUP BY grp_id, cat_id
        ORDER BY s DESC, grp_id, cat_id
        LIMIT 8 OFFSET 2
    )
    SELECT cat_id, count(*) AS cnt, sum(s) AS total_s
    FROM top_grps
    GROUP BY cat_id
    ORDER BY cat_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C12b: Bounded aggregate arm with FETCH FIRST ... WITH TIES
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH tied_grps AS (
        SELECT grp_id, cat_id, count(*) AS c
        FROM w10_fact
        WHERE grp_id IS NOT NULL
        GROUP BY grp_id, cat_id
        ORDER BY c DESC
        FETCH FIRST 4 ROWS WITH TIES
    )
    SELECT cat_id, count(*) AS cnt, sum(c) AS total_c
    FROM tied_grps
    GROUP BY cat_id
    ORDER BY cat_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

-- C12c: UNION ALL of two bounded/ordered aggregate arms in two-level planner
SELECT (p ~ 'Sift Two-Level Aggregate') AS two_level, w10_parity(q) AS parity
FROM (VALUES ($$
    WITH top_u AS (
        (SELECT grp_id, sum(val_num) AS s FROM w10_fact WHERE grp_id IS NOT NULL GROUP BY grp_id ORDER BY s DESC, grp_id LIMIT 5)
        UNION ALL
        (SELECT grp_id, sum(val_num) AS s FROM w10_other WHERE grp_id IS NOT NULL GROUP BY grp_id ORDER BY s DESC, grp_id LIMIT 5)
    )
    SELECT grp_id, count(*) AS n_arms, sum(s) AS total_s
    FROM top_u
    GROUP BY grp_id
    ORDER BY grp_id
$$)) AS t(q), LATERAL (SELECT w10_plan(q) AS p) pl;

DROP FUNCTION w10_err(text, bool);
DROP FUNCTION w10_parity(text);
DROP FUNCTION w10_plan(text);
DROP TABLE w10_dim_nn, w10_dim, w10_heap, w10_other, w10_fact;
