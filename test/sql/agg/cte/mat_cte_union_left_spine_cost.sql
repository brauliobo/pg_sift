-- Wave 13 Finding 04: underestimated MATERIALIZED entity CTE joined to a sift_col
-- fact table over a two-period UNION ALL (_sift_ub) inside a LEFT JOIN period spine
-- must execute Sift Aggregate instead of blowing up shared buffers in PG Nested Loop,
-- while genuinely tiny 1-row PK lookups keep using Nested Loop.
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA mat_cte_union_left_spine_cost;
SET search_path = mat_cte_union_left_spine_cost, public;

CREATE UNLOGGED TABLE ents (
    id int PRIMARY KEY,
    c1 text NOT NULL,
    c2 text NOT NULL
);
INSERT INTO ents (id, c1, c2)
SELECT g,
       CASE WHEN g <= 120 THEN 'A' ELSE 'B' END,
       CASE WHEN g <= 120 THEN 'X' ELSE 'Y' END
FROM generate_series(1, 3000) AS g;
CREATE INDEX ents_c1_c2_idx ON ents (c1, c2);

CREATE UNLOGGED TABLE scope_a (
    ent_id int NOT NULL,
    set_id int NOT NULL
);
INSERT INTO scope_a (ent_id, set_id)
SELECT g, 1 FROM generate_series(1, 200) AS g
UNION ALL
SELECT g, 2 FROM generate_series(201, 3000) AS g;
CREATE INDEX scope_a_idx ON scope_a (set_id, ent_id);

CREATE UNLOGGED TABLE facts (
    id         bigint PRIMARY KEY,
    ent_id     int NOT NULL,
    dt         date NOT NULL,
    deleted_at timestamptz,
    doc        jsonb NOT NULL
);
INSERT INTO facts (id, ent_id, dt, deleted_at, doc)
SELECT g,
       1 + ((g * 7919) % 3000),
       DATE '2024-01-01' + ((g % 730)::int),
       NULL,
       jsonb_build_object('k0', round((4.0 + (g % 7))::numeric, 1))
FROM generate_series(1, 120000) AS g; -- 120,000 rows so the materialized CTE union-spine cost dominates over the smaller branch
CREATE INDEX facts_ent_idx ON facts (ent_id);

VACUUM (FREEZE, ANALYZE) ents, scope_a, facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, deleted_at, doc)
    WITH (key_order = 'ent_id, dt', paths = 'doc.* float8', preagg = basic);

CREATE INDEX scope_idx ON facts USING sift_scope (ent_id, dt)
    WITH (base = col_idx, pairs = 'scope_a(ent_id, set_id) using scope_a_idx')
    WHERE deleted_at IS NULL;

ANALYZE facts;

CREATE TEMP TABLE spine_checks (
    ord        int PRIMARY KEY,
    variant    text,
    sift_loops int,
    fact_loops int,
    touches_ok boolean,
    rows_out   int,
    diff       int
);

CREATE PROCEDURE run_case(p_ord int, p_variant text, p_sql text, p_touch_cap int)
LANGUAGE plpgsql AS $$
DECLARE
    j          jsonb;
    p          jsonb;
    d          int;
    s_loops    int;
    f_loops    int;
    touches    int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || p_sql;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || p_sql INTO j;

    SELECT count(*) INTO d FROM (
        (TABLE wanted EXCEPT ALL TABLE got)
        UNION ALL
        (TABLE got EXCEPT ALL TABLE wanted)
    ) x;

    p := j#>'{0,Plan}';
    SELECT coalesce(sum((item->>'Actual Loops')::int), 0) INTO s_loops
    FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') item;
    SELECT coalesce(sum((item->>'Actual Loops')::int), 0) INTO f_loops
    FROM jsonb_path_query(p, 'strict $.** ? (@."Relation Name" == "facts")') item;
    touches := coalesce((p->>'Shared Hit Blocks')::int, 0) +
               coalesce((p->>'Shared Read Blocks')::int, 0);

    INSERT INTO spine_checks
    VALUES (
        p_ord,
        p_variant,
        s_loops,
        f_loops,
        touches <= p_touch_cap,
        (SELECT count(*) FROM got),
        d
    );
    DROP TABLE wanted, got;
END $$;

-- 1. Underestimated MATERIALIZED CTE (actual 120 rows) + UNION ALL inside LEFT JOIN period spine
CALL run_case(1, 'union_left_spine_underest_cte', $q$
    WITH sel_ents AS MATERIALIZED (
        SELECT e.id
        FROM ents e
        WHERE e.c1 = 'A' AND e.c2 = 'X'
          AND e.id IN (SELECT ent_id FROM scope_a WHERE set_id = 1)
    ),
    periods AS (
        SELECT * FROM (VALUES ('p1'::text), ('p2'::text)) AS p(period)
    ),
    base_rows AS NOT MATERIALIZED (
        SELECT f.id, f.ent_id, f.doc, 'p1'::text AS period
        FROM facts f
        INNER JOIN sel_ents e ON e.id = f.ent_id
        WHERE f.deleted_at IS NULL AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
        UNION ALL
        SELECT f.id, f.ent_id, f.doc, 'p2'::text AS period
        FROM facts f
        INNER JOIN sel_ents e ON e.id = f.ent_id
        WHERE f.deleted_at IS NULL AND f.dt >= DATE '2024-11-15' AND f.dt <= DATE '2024-12-15'
    )
    SELECT p.period,
           round(agg.avg_v::numeric, 6) AS avg_v,
           agg.cnt_v,
           agg.cnt_ent,
           agg.hi_cnt
    FROM periods p
    LEFT JOIN (
        SELECT period,
               avg((doc ->> 'k0')::float8) AS avg_v,
               count((doc ->> 'k0')::float8) AS cnt_v,
               count(DISTINCT ent_id) FILTER (WHERE (doc ->> 'k0')::float8 IS NOT NULL) AS cnt_ent,
               count(id) FILTER (WHERE (doc ->> 'k0')::float8 >= 8.0) AS hi_cnt
        FROM base_rows
        GROUP BY period
    ) agg ON p.period = agg.period
    ORDER BY p.period
$q$, 1000);

-- 2. Direct VALUES bucket join (collapsed shape) inside LEFT JOIN period spine
CALL run_case(2, 'direct_values_left_spine_underest_cte', $q$
    WITH sel_ents AS MATERIALIZED (
        SELECT e.id
        FROM ents e
        WHERE e.c1 = 'A' AND e.c2 = 'X'
          AND e.id IN (SELECT ent_id FROM scope_a WHERE set_id = 1)
    ),
    periods AS (
        SELECT * FROM (VALUES ('p1'::text), ('p2'::text)) AS p(period)
    ),
    buckets(period, d1, d2) AS (
        VALUES ('p1'::text, DATE '2025-11-15', DATE '2025-12-15'),
               ('p2'::text, DATE '2024-11-15', DATE '2024-12-15')
    )
    SELECT p.period,
           round(agg.avg_v::numeric, 6) AS avg_v,
           agg.cnt_v,
           agg.cnt_ent,
           agg.hi_cnt
    FROM periods p
    LEFT JOIN (
        SELECT u.period,
               avg((f.doc ->> 'k0')::float8) AS avg_v,
               count((f.doc ->> 'k0')::float8) AS cnt_v,
               count(DISTINCT f.ent_id) FILTER (WHERE (f.doc ->> 'k0')::float8 IS NOT NULL) AS cnt_ent,
               count(f.id) FILTER (WHERE (f.doc ->> 'k0')::float8 >= 8.0) AS hi_cnt
        FROM facts f
        INNER JOIN sel_ents e ON e.id = f.ent_id
        INNER JOIN buckets u ON f.dt >= u.d1 AND f.dt <= u.d2
        WHERE f.deleted_at IS NULL
          AND ((f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15')
            OR (f.dt >= DATE '2024-11-15' AND f.dt <= DATE '2024-12-15'))
        GROUP BY u.period
    ) agg ON p.period = agg.period
    ORDER BY p.period
$q$, 1000);

-- 3. Genuinely tiny 1-row PK lookup in MATERIALIZED CTE keeps using Nested Loop
CALL run_case(3, 'union_left_spine_tiny_pk_cte', $q$
    WITH sel_ents AS MATERIALIZED (
        SELECT e.id
        FROM ents e
        WHERE e.id = 42
    ),
    periods AS (
        SELECT * FROM (VALUES ('p1'::text), ('p2'::text)) AS p(period)
    ),
    base_rows AS NOT MATERIALIZED (
        SELECT f.id, f.ent_id, f.doc, 'p1'::text AS period
        FROM facts f
        INNER JOIN sel_ents e ON e.id = f.ent_id
        WHERE f.deleted_at IS NULL AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
        UNION ALL
        SELECT f.id, f.ent_id, f.doc, 'p2'::text AS period
        FROM facts f
        INNER JOIN sel_ents e ON e.id = f.ent_id
        WHERE f.deleted_at IS NULL AND f.dt >= DATE '2024-11-15' AND f.dt <= DATE '2024-12-15'
    )
    SELECT p.period,
           round(agg.avg_v::numeric, 6) AS avg_v,
           agg.cnt_v,
           agg.cnt_ent,
           agg.hi_cnt
    FROM periods p
    LEFT JOIN (
        SELECT period,
               avg((doc ->> 'k0')::float8) AS avg_v,
               count((doc ->> 'k0')::float8) AS cnt_v,
               count(DISTINCT ent_id) FILTER (WHERE (doc ->> 'k0')::float8 IS NOT NULL) AS cnt_ent,
               count(id) FILTER (WHERE (doc ->> 'k0')::float8 >= 8.0) AS hi_cnt
        FROM base_rows
        GROUP BY period
    ) agg ON p.period = agg.period
    ORDER BY p.period
$q$, 200);

SELECT variant, sift_loops, fact_loops, touches_ok, rows_out, diff
FROM spine_checks
ORDER BY ord;

DROP TABLE spine_checks;
DROP SCHEMA mat_cte_union_left_spine_cost CASCADE;

RESET search_path;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET sift.async_maintenance;
RESET client_min_messages;
