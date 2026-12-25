-- Regression test: Sift Scope Union Semi-Probe row calibration + extra-dim
-- join probe charging so Sift Aggregate beats Nested Loop on dual-scope + dim
-- queries instead of suffering a 60x+ row underestimate and ~5x buffer blowup.
SET sift.test_create_format1 = off;
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;

CREATE SCHEMA union_semi_probe_rows_dim;
SET search_path TO union_semi_probe_rows_dim, public;

CREATE TABLE mem1 (
    id int NOT NULL PRIMARY KEY,
    k1 int NOT NULL,
    ent_id int,
    mid_id int
) WITH (autovacuum_enabled = false);
CREATE INDEX mem1_ent_k1 ON mem1 (ent_id, k1);
CREATE INDEX mem1_mid_k1 ON mem1 (mid_id, k1);

CREATE TABLE mem2 (
    mid_id int NOT NULL,
    ent_id int NOT NULL,
    PRIMARY KEY (mid_id, ent_id)
) WITH (autovacuum_enabled = false);
CREATE INDEX mem2_ent_mid ON mem2 (ent_id, mid_id);

CREATE TABLE dim1 (
    id int NOT NULL PRIMARY KEY,
    bkt int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
    id int NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    d1 int NOT NULL,
    val double precision NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO dim1 SELECT g, g % 4 FROM generate_series(0, 7) g;

INSERT INTO mem1 (id, k1, ent_id, mid_id)
SELECT 1, 1, 1, NULL
UNION ALL
SELECT 1 + m, 1, NULL, 100000 + m FROM generate_series(1, 12) m
UNION ALL
SELECT 100 + m, 2 + ((m - 1) / 12), NULL, 100012 + m FROM generate_series(1, 788) m;

INSERT INTO mem2 (mid_id, ent_id)
SELECT 100000 + m, 1000 + (m - 1) * 250 + e
FROM generate_series(1, 800) m, generate_series(1, 250) e;

INSERT INTO facts (id, ent_id, dt, d1, val)
SELECT
    g,
    1 + ((g - 1) % 4000),
    DATE '2025-01-01' + (g % 180),
    g % 8,
    (1 + (g % 50))::float8
FROM generate_series(1, 120000) g;

CREATE INDEX facts_ent_dt_idx ON facts (ent_id, dt);

VACUUM (FREEZE, ANALYZE) mem1, mem2, dim1, facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, d1, val)
WITH (key_order = 'ent_id, dt', preagg = 'off');

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
WITH (
    base = 'col_idx',
    pairs = 'mem1(ent_id, k1) | mem1(mid_id, k1) via mem2(mid_id, ent_id)',
    dims = 'd1',
    measures = 'val'
);

DO $$
DECLARE
    q_body text := $q$
        SELECT dim1.bkt, count(*) AS n, round(avg(f.val)::numeric, 6) AS avg_val
        FROM facts f
        JOIN dim1 ON dim1.id = f.d1
        WHERE f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-07-01'
          AND f.val > 0
          AND f.ent_id IN (
              SELECT ent_id FROM mem1 WHERE k1 = 1
              UNION
              SELECT m2.ent_id FROM mem1 m1 JOIN mem2 m2 ON m2.mid_id = m1.mid_id WHERE m1.k1 = 1
          )
          AND f.ent_id IN (SELECT ent_id FROM mem2 WHERE mid_id = 100001)
        GROUP BY dim1.bkt
    $q$;
    j_def             jsonb;
    j_agg             jsonb;
    v_def_blks        bigint;
    v_agg_blks        bigint;
    v_def_sift_agg    int;
    v_agg_sift_agg    int;
    v_probe_est_rows  numeric;
    v_probe_act_rows  numeric;
    v_rows            int;
    v_def_pg          int;
    v_pg_def          int;
    v_agg_pg          int;
    v_pg_agg          int;
BEGIN
    EXECUTE 'CREATE TEMP TABLE _res_def AS ' || q_body;
    PERFORM set_config('enable_nestloop', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _res_agg AS ' || q_body;
    PERFORM set_config('enable_nestloop', 'on', true);
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _res_pg AS ' || q_body;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO v_rows FROM _res_def;
    SELECT count(*) INTO v_def_pg FROM (TABLE _res_def EXCEPT ALL TABLE _res_pg) d;
    SELECT count(*) INTO v_pg_def FROM (TABLE _res_pg EXCEPT ALL TABLE _res_def) d;
    SELECT count(*) INTO v_agg_pg FROM (TABLE _res_agg EXCEPT ALL TABLE _res_pg) d;
    SELECT count(*) INTO v_pg_agg FROM (TABLE _res_pg EXCEPT ALL TABLE _res_agg) d;
    IF v_rows <> 4 OR v_def_pg <> 0 OR v_pg_def <> 0 OR v_agg_pg <> 0 OR v_pg_agg <> 0 THEN
        RAISE EXCEPTION 'parity fail: rows=% def_vs_pg=%/% agg_vs_pg=%/%',
            v_rows, v_def_pg, v_pg_def, v_agg_pg, v_pg_agg;
    END IF;
    DROP TABLE _res_def, _res_agg, _res_pg;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q_body INTO j_def;
    PERFORM set_config('enable_nestloop', 'off', true);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q_body INTO j_agg;
    PERFORM set_config('enable_nestloop', 'on', true);

    v_def_blks := COALESCE((j_def->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
                + COALESCE((j_def->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
    v_agg_blks := COALESCE((j_agg->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
                + COALESCE((j_agg->0->'Plan'->>'Shared Read Blocks')::bigint, 0);

    WITH RECURSIVE nodes(plan) AS (
        SELECT j_def->0->'Plan'
        UNION ALL
        SELECT elem
        FROM nodes n,
             LATERAL jsonb_array_elements(COALESCE(n.plan->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE plan->>'Custom Plan Provider' = 'Sift Aggregate'),
        COALESCE(min((plan->>'Plan Rows')::numeric) FILTER (
            WHERE plan->>'Custom Plan Provider' = 'Sift Scope Union Semi-Probe'
        ), -1),
        COALESCE(max((plan->>'Actual Rows')::numeric) FILTER (
            WHERE plan->>'Custom Plan Provider' = 'Sift Scope Union Semi-Probe'
        ), -1)
    INTO v_def_sift_agg, v_probe_est_rows, v_probe_act_rows
    FROM nodes;

    WITH RECURSIVE nodes(plan) AS (
        SELECT j_agg->0->'Plan'
        UNION ALL
        SELECT elem
        FROM nodes n,
             LATERAL jsonb_array_elements(COALESCE(n.plan->'Plans', '[]'::jsonb)) elem
    )
    SELECT count(*) FILTER (WHERE plan->>'Custom Plan Provider' = 'Sift Aggregate')
    INTO v_agg_sift_agg
    FROM nodes;

    IF v_agg_sift_agg < 1 THEN
        RAISE EXCEPTION 'baseline fail: enable_nestloop=off missed Sift Aggregate';
    END IF;
    IF v_def_sift_agg < 1 OR v_probe_est_rows < 50 OR v_def_blks > v_agg_blks * 2 THEN
        RAISE EXCEPTION 'plan fail: def_sift_agg=% probe_rows=%/% def_blks=% agg_blks=%',
            v_def_sift_agg, v_probe_est_rows, v_probe_act_rows, v_def_blks, v_agg_blks;
    END IF;

    RAISE NOTICE '[union_semi_probe_rows_dim] PASS: Sift Aggregate won with calibrated probe rows and 0/0 parity';
END $$;

DROP SCHEMA union_semi_probe_rows_dim CASCADE;
