-- Regression test for spine uniqueness per outer group key on overlapping scopes:
--   1. Overlapping dual-scope spine where (scope_a, ent_id) is unique keeps
--      rewrite_dist_id and serves all 3 arms from stored preaggregate with 0
--      intermediate groups, 0 temp blocks, and 0 parity diffs.
--   2. Genuine duplicate (scope_a, ent_id) within the same outer group (both
--      non-null and NULL scope_a) disables rewrite_dist_id so count(DISTINCT id)
--      is never double-counted (0 parity diffs).

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    dt date NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO facts
SELECT
    g,
    1 + (g % 50),
    DATE '2025-01-01' + ((g - 1) / 250),
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'a' || (g % 5), 'k2', 'b' || (g % 4), 'tag', 't1', 'val', ((g % 10) + 1)::float8),
            jsonb_build_object('k1', 'a' || ((g + 1) % 5), 'k2', 'b' || ((g + 1) % 4), 'tag', 't2', 'val', (((g + 3) % 10) + 1)::float8)
        )
    )
FROM generate_series(1, 30000) g;
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX col_idx ON facts USING sift_col (dt, ent_id, id, doc)
    WITH (key_order = 'ent_id, dt', preagg = 'off',
          paths = 'doc.items[]{k1 astext, k2 astext, tag astext, val float8}');

CREATE INDEX by_month ON facts USING sift_preagg (ent_id, date_trunc('month', dt::timestamp))
    WITH (
        unnest = 'doc.items',
        dims = 'k1, k2',
        element_enum = 'tag',
        measures = 'avg(val), count(val), per_fact',
        granularity = 'granule',
        refresh = 'manual'
    );

CREATE TEMP TABLE mem1 (ent_id int NOT NULL);
CREATE TEMP TABLE mem2 (ent_id int NOT NULL);

CREATE FUNCTION check_overlap_case(
    scope1 text,
    scope2 text,
    OUT stored_arms int,
    OUT preagg_grans_ok boolean,
    OUT interm_groups bigint,
    OUT temp_blocks bigint,
    OUT parity_diffs bigint
) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH base AS NOT MATERIALIZED (
            SELECT f.id, f.ent_id, e.k1, e.k2, e.val
            FROM facts f
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS e(k1 text, k2 text, tag text, val float8)
            WHERE f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-05-01' AND e.val IS NOT NULL
        ),
        arms AS (
            SELECT id, ent_id, k1 AS out_k1, k2 AS out_k2, avg(val) AS val FROM base WHERE k1 IS NOT NULL AND k2 IS NOT NULL GROUP BY 1, 2, 3, 4
            UNION ALL
            SELECT id, ent_id, k1 AS out_k1, NULL::text AS out_k2, avg(val) AS val FROM base WHERE k1 IS NOT NULL GROUP BY 1, 2, 3
            UNION ALL
            SELECT id, ent_id, NULL::text AS out_k1, NULL::text AS out_k2, avg(val) AS val FROM base GROUP BY 1, 2
        ),
        scopes AS (
            SELECT %L::text AS scope_a, ent_id FROM mem1
            UNION ALL
            SELECT %L::text AS scope_a, ent_id FROM mem2
        )
        SELECT s.scope_a, a.out_k1, a.out_k2, count(DISTINCT a.id) AS cnt, round(avg(a.val)::numeric, 4) AS avg_v
        FROM arms a JOIN scopes s ON s.ent_id = a.ent_id
        GROUP BY s.scope_a, a.out_k1, a.out_k2
    $q$, scope1, scope2);
    p jsonb;
    n jsonb;
BEGIN
    DROP TABLE IF EXISTS _res_sift;
    DROP TABLE IF EXISTS _res_pg;
    EXECUTE 'CREATE TEMP TABLE _res_sift AS ' || q;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    EXECUTE 'CREATE TEMP TABLE _res_pg AS ' || q;
    RESET sift.enable_agg;
    RESET sift.enable_scan;

    SELECT count(*) INTO parity_diffs FROM (
        (SELECT * FROM _res_sift EXCEPT ALL SELECT * FROM _res_pg)
        UNION ALL
        (SELECT * FROM _res_pg EXCEPT ALL SELECT * FROM _res_sift)
    ) d;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO p;
    n := p->0->'Plan';
    stored_arms := COALESCE((n->>'Stored Preaggregate Arms')::int, 0);
    preagg_grans_ok := COALESCE((n->>'Pre-Aggregated Granules')::int, 0) >= 24;
    interm_groups := COALESCE((n->>'Intermediate Groups')::bigint, 0);
    temp_blocks := COALESCE((n->>'Temp Read Blocks')::bigint, 0)
                 + COALESCE((n->>'Temp Written Blocks')::bigint, 0);
END $$;

-- Case 1: overlapping scopes (1..30 and 21..50), (scope_a, ent_id) unique
INSERT INTO mem1 SELECT g FROM generate_series(1, 30) g;
INSERT INTO mem2 SELECT g FROM generate_series(21, 50) g;
ANALYZE mem1, mem2;
SELECT 'overlapping_unique' AS case_name, * FROM check_overlap_case('s1', 's2');

-- Case 2: genuine duplicate (scope_a, ent_id) within the same outer group
INSERT INTO mem1 VALUES (25);
ANALYZE mem1;
SELECT 'same_group_dup' AS case_name, stored_arms, parity_diffs FROM check_overlap_case('s1', 's2');

-- Case 3: overlapping NULL scope_a maps to the same outer group (NULL = NULL)
TRUNCATE mem1, mem2;
INSERT INTO mem1 SELECT g FROM generate_series(1, 30) g;
INSERT INTO mem2 SELECT g FROM generate_series(21, 50) g;
ANALYZE mem1, mem2;
SELECT 'null_scope_dup' AS case_name, stored_arms, parity_diffs FROM check_overlap_case(NULL, NULL);

DROP FUNCTION check_overlap_case(text, text);
DROP TABLE facts;
DROP EXTENSION pg_sift;
