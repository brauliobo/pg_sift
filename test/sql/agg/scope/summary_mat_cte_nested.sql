-- Sift Scope Summary coverage for:
--   1. MATERIALIZED entity-scope CTEs referenced at nested query levels (ctelevelsup = 0, 1, 2),
--      sibling CTEs, derived tables, and filtered CTEs (runtime fallback parity).
--   2. Dual-scope MATERIALIZED entity CTEs (scope_b subset scope_a -> summary hit;
--      partial overlap -> runtime fallback with exact parity).
--   3. Covering 2-path UNION semi-join (RTE_SUBQUERY) folded into has_member_subset
--      (subset -> summary hit; partial overlap -> runtime fallback with exact parity).
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
SET work_mem = '64MB';
SET TimeZone = 'UTC';

CREATE TABLE ents (
    id int PRIMARY KEY,
    c1 text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE mem1 (
    scope_id int NOT NULL,
    ent_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (scope_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE mem2 (
    scope_id int NOT NULL,
    ent_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX mem2_active_pairs ON mem2 (scope_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE mem3 (
    scope_id int NOT NULL,
    ent_id int,
    grp_id int,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX mem3_ent_pairs ON mem3 (scope_id, ent_id) WHERE deleted_at IS NULL AND ent_id IS NOT NULL;
CREATE UNIQUE INDEX mem3_grp_pairs ON mem3 (scope_id, grp_id) WHERE deleted_at IS NULL AND grp_id IS NOT NULL;

CREATE TABLE facts (
    id bigint NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    c1 int NOT NULL,
    val float8 NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO ents
SELECT g, 'g' || (g % 4)
FROM generate_series(1, 200) g;

-- mem1 scope 1: ents 1..150
INSERT INTO mem1 SELECT 1, g, NULL FROM generate_series(1, 150) g;

-- mem2 scope 10: ents 1..50 (subset of mem1 scope 1)
INSERT INTO mem2 SELECT 10, g, NULL FROM generate_series(1, 50) g;
-- mem2 scope 11: ents 121..180 (partial overlap with mem1 scope 1: 151..180 not in mem1)
INSERT INTO mem2 SELECT 11, g, NULL FROM generate_series(121, 180) g;
-- mem2 scope 20: ents 51..150 (indirect group for mem3)
INSERT INTO mem2 SELECT 20, g, NULL FROM generate_series(51, 150) g;

-- mem3 scope 1: direct ents 1..50 + via grp_id 20 (51..150) => ents 1..150
INSERT INTO mem3 SELECT 1, g, NULL, NULL FROM generate_series(1, 50) g;
INSERT INTO mem3 VALUES (1, NULL, 20, NULL);

INSERT INTO facts
SELECT
    g,
    1 + ((g - 1) % 200),
    DATE '2025-01-01' + ((g - 1) % 90),
    (g % 4),
    ((g % 10) + 1)::float8,
    NULL
FROM generate_series(1, 40000) g;

VACUUM (FREEZE, ANALYZE) ents, mem1, mem2, mem3, facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, c1, val, deleted_at)
    WITH (key_order = 'dt, ent_id', preagg = 'off')
    WHERE deleted_at IS NULL;

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
    WITH (base = col_idx, pairs = 'mem1(ent_id, scope_id) using mem1_active_pairs', dims = 'c1', measures = 'val')
    WHERE deleted_at IS NULL;

CREATE INDEX scope_b ON facts USING sift_scope (ent_id, dt)
    WITH (base = col_idx, pairs = 'mem2(ent_id, scope_id) using mem2_active_pairs', dims = 'c1', measures = 'val')
    WHERE deleted_at IS NULL;

CREATE OR REPLACE FUNCTION pg_temp.check_case(
    label text,
    q text,
    expect_summary bool
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    n_summary int;
    n_stored int;
    n_gran int;
    diff_cnt bigint;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off';
    EXECUTE 'CREATE TEMP TABLE exp_t ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on';
    EXECUTE 'CREATE TEMP TABLE act_t ON COMMIT DROP AS ' || q;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM exp_t EXCEPT ALL SELECT * FROM act_t)
        UNION ALL
        (SELECT * FROM act_t EXCEPT ALL SELECT * FROM exp_t)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION '%: parity mismatch diff=%', label, diff_cnt;
    END IF;
    DROP TABLE exp_t, act_t;

    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO p;
    WITH RECURSIVE nodes(n) AS (
        SELECT p->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE n->>'Custom Plan Provider' = 'Sift Scope Summary'),
        COALESCE(sum((n->>'Stored Summaries Read')::int), 0),
        COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Scanned')::int, (n->'Granules'->>'Scanned')::int, 0)), 0)
    INTO n_summary, n_stored, n_gran
    FROM nodes;

    IF expect_summary THEN
        IF n_summary < 1 OR n_stored < 1 OR n_gran <> 0 THEN
            RAISE EXCEPTION '%: expected summary hit, got summary=% stored=% gran=%',
                label, n_summary, n_stored, n_gran;
        END IF;
        RETURN format('%s: ok (summary=%s stored=%s gran=%s)', label, n_summary, n_stored, n_gran);
    ELSE
        IF n_stored <> 0 THEN
            RAISE EXCEPTION '%: expected runtime fallback (stored=0), got summary=% stored=% gran=%',
                label, n_summary, n_stored, n_gran;
        END IF;
        RETURN format('%s: ok (fallback stored=%s)', label, n_stored);
    END IF;
END $$;

-- 1a. ctelevelsup = 0 (top-level MATERIALIZED entity CTE)
SELECT pg_temp.check_case('mat_cte_lvl0', $q$
    WITH ents_f AS MATERIALIZED (
        SELECT id FROM ents
        WHERE id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
    )
    SELECT c1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
    FROM facts JOIN ents_f ON ents_f.id = facts.ent_id
    WHERE facts.deleted_at IS NULL AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-04-01'
    GROUP BY c1 ORDER BY c1
$q$, true);

-- 1b. ctelevelsup = 1 (sibling MATERIALIZED CTE)
SELECT pg_temp.check_case('mat_cte_lvl1_sibling', $q$
    WITH ents_f AS MATERIALIZED (
        SELECT id FROM ents
        WHERE id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
    ),
    agg AS MATERIALIZED (
        SELECT c1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
        FROM facts JOIN ents_f ON ents_f.id = facts.ent_id
        WHERE facts.deleted_at IS NULL AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-04-01'
        GROUP BY c1
    )
    SELECT c1, cnt, avg_v FROM agg ORDER BY c1
$q$, true);

-- 1c. ctelevelsup = 1 (non-flattened derived table)
SELECT pg_temp.check_case('mat_cte_lvl1_derived', $q$
    WITH ents_f AS MATERIALIZED (
        SELECT id FROM ents
        WHERE id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
    )
    SELECT c1, cnt, avg_v FROM (
        SELECT c1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
        FROM facts JOIN ents_f ON ents_f.id = facts.ent_id
        WHERE facts.deleted_at IS NULL AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-04-01'
        GROUP BY c1
        OFFSET 0
    ) s ORDER BY c1
$q$, true);

-- 1d. ctelevelsup = 2 (nested derived table inside sibling CTE)
SELECT pg_temp.check_case('mat_cte_lvl2_nested', $q$
    WITH ents_f AS MATERIALIZED (
        SELECT id FROM ents
        WHERE id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
    ),
    outer_c AS MATERIALIZED (
        SELECT c1, cnt, avg_v FROM (
            SELECT c1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
            FROM facts JOIN ents_f ON ents_f.id = facts.ent_id
            WHERE facts.deleted_at IS NULL AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-04-01'
            GROUP BY c1
            OFFSET 0
        ) inner_s
    )
    SELECT c1, cnt, avg_v FROM outer_c ORDER BY c1
$q$, true);

-- 1e. Filtered MATERIALIZED CTE at ctelevelsup = 1 (strict subset -> entity_month summary hit, exact parity)
SELECT pg_temp.check_case('mat_cte_lvl1_filtered_fb', $q$
    WITH ents_f AS MATERIALIZED (
        SELECT id FROM ents
        WHERE id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
          AND c1 = 'g0'
    ),
    agg AS MATERIALIZED (
        SELECT c1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
        FROM facts JOIN ents_f ON ents_f.id = facts.ent_id
        WHERE facts.deleted_at IS NULL AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-04-01'
        GROUP BY c1
    )
    SELECT c1, cnt, avg_v FROM agg ORDER BY c1
$q$, true);

-- 2a. Dual-scope MATERIALIZED CTE (scope_b subset scope_a -> hits scope_b summary)
SELECT pg_temp.check_case('mat_cte_dual_subset', $q$
    WITH ents_f AS MATERIALIZED (
        SELECT id FROM ents
        WHERE id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
          AND id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND scope_id = 10)
    )
    SELECT c1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
    FROM facts JOIN ents_f ON ents_f.id = facts.ent_id
    WHERE facts.deleted_at IS NULL AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-04-01'
    GROUP BY c1 ORDER BY c1
$q$, true);

-- 2b. Dual-scope MATERIALIZED CTE at ctelevelsup = 1
SELECT pg_temp.check_case('mat_cte_dual_subset_lvl1', $q$
    WITH ents_f AS MATERIALIZED (
        SELECT id FROM ents
        WHERE id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
          AND id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND scope_id = 10)
    ),
    agg AS MATERIALIZED (
        SELECT c1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
        FROM facts JOIN ents_f ON ents_f.id = facts.ent_id
        WHERE facts.deleted_at IS NULL AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-04-01'
        GROUP BY c1
    )
    SELECT c1, cnt, avg_v FROM agg ORDER BY c1
$q$, true);

-- 2c. Dual-scope MATERIALIZED CTE partial overlap (strict subset -> entity_month summary hit, exact parity)
SELECT pg_temp.check_case('mat_cte_dual_partial_fb', $q$
    WITH ents_f AS MATERIALIZED (
        SELECT id FROM ents
        WHERE id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
          AND id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND scope_id = 11)
    )
    SELECT c1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
    FROM facts JOIN ents_f ON ents_f.id = facts.ent_id
    WHERE facts.deleted_at IS NULL AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-04-01'
    GROUP BY c1 ORDER BY c1
$q$, true);

-- 3a. Covering 2-path UNION semi-join (RTE_SUBQUERY) + scope_b (subset -> summary hit)
SELECT pg_temp.check_case('cover_semi_union_subset', $q$
    SELECT c1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
    FROM facts
    WHERE facts.deleted_at IS NULL
      AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-04-01'
      AND facts.ent_id IN (
          SELECT ent_id FROM mem3 WHERE deleted_at IS NULL AND scope_id = 1 AND ent_id IS NOT NULL
          UNION
          SELECT m2.ent_id FROM mem3 INNER JOIN mem2 m2 ON m2.scope_id = mem3.grp_id AND m2.deleted_at IS NULL
          WHERE mem3.deleted_at IS NULL AND mem3.scope_id = 1
      )
      AND facts.ent_id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND scope_id = 10)
    GROUP BY c1 ORDER BY c1
$q$, true);

-- 3b. Covering 2-path UNION semi-join partial overlap (not subset -> fallback, exact parity)
SELECT pg_temp.check_case('cover_semi_union_partial_fb', $q$
    SELECT c1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
    FROM facts
    WHERE facts.deleted_at IS NULL
      AND facts.dt >= DATE '2025-01-01' AND facts.dt < DATE '2025-04-01'
      AND facts.ent_id IN (
          SELECT ent_id FROM mem3 WHERE deleted_at IS NULL AND scope_id = 1 AND ent_id IS NOT NULL
          UNION
          SELECT m2.ent_id FROM mem3 INNER JOIN mem2 m2 ON m2.scope_id = mem3.grp_id AND m2.deleted_at IS NULL
          WHERE mem3.deleted_at IS NULL AND mem3.scope_id = 1
      )
      AND facts.ent_id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND scope_id = 11)
    GROUP BY c1 ORDER BY c1
$q$, false);

DROP TABLE facts, mem3, mem2, mem1, ents;
