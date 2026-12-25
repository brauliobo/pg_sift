-- Regression test: Sift Scope Summary cover_semi over a 2-leg UNION matching a
-- registered sift_scope must prove M(scope_b) subset M(scope_a) via direct
-- btree probes (O(1) via-rel fast path or O(|scope_b|) per-member probes)
-- without materializing a HashAggregate over all of scope_a, and must fall back
-- cleanly with exact MVCC parity when a member of scope_b is not covered.
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
SET work_mem = '64MB';
SET TimeZone = 'UTC';

CREATE SCHEMA cover_semi_union_probe;
SET search_path TO cover_semi_union_probe, public;

CREATE TABLE mem1 (
    ent_id int NOT NULL,
    k1 int NOT NULL,
    PRIMARY KEY (k1, ent_id)
) WITH (autovacuum_enabled = false);
CREATE INDEX mem1_ent_k1 ON mem1 (ent_id, k1);

CREATE TABLE mem2 (
    mid_id int NOT NULL,
    k1 int NOT NULL,
    PRIMARY KEY (k1, mid_id)
) WITH (autovacuum_enabled = false);
CREATE INDEX mem2_mid_k1 ON mem2 (mid_id, k1);

CREATE TABLE mem3 (
    mid_id int NOT NULL,
    ent_id int NOT NULL,
    PRIMARY KEY (mid_id, ent_id)
) WITH (autovacuum_enabled = false);
CREATE INDEX mem3_ent_mid ON mem3 (ent_id, mid_id);

CREATE TABLE facts (
    id int NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    d1 int NOT NULL,
    val double precision NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO mem1 (ent_id, k1)
SELECT g, 1 FROM generate_series(1, 300) g
UNION ALL
SELECT g, 2 + (g % 4) FROM generate_series(1, 600) g;

INSERT INTO mem2 (mid_id, k1)
SELECT m, 1 FROM generate_series(1, 80) m
UNION ALL
SELECT 80 + m, 2 + (m % 4) FROM generate_series(1, 120) m;

-- mid_id = 1 has 10 entities (1..10), covered by k1 = 1 via mem2(1, 1) AND mem1(1..10, 1).
-- mid_id = 2..200 have 100 entities each (~19,910 rows in mem3).
INSERT INTO mem3 (mid_id, ent_id)
SELECT 1, e FROM generate_series(1, 10) e
UNION ALL
SELECT m, 10 + (m - 2) * 100 + e
FROM generate_series(2, 200) m, generate_series(1, 100) e;

INSERT INTO facts (id, ent_id, dt, d1, val)
SELECT
    g,
    CASE WHEN g <= 100000 THEN 1 + (g % 10) ELSE 11 + (g % 15000) END,
    DATE '2025-01-01' + (g % 180),
    g % 8,
    (1 + (g % 50))::float8
FROM generate_series(1, 120000) g; -- 120k rows so scope_a summary is cheaper than scanning facts and the planner chooses cover_semi

VACUUM (FREEZE, ANALYZE) mem1, mem2, mem3, facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, d1, val)
WITH (key_order = 'ent_id, dt', preagg = 'off');

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
WITH (
    base = 'col_idx',
    pairs = 'mem1(ent_id, k1) | mem2(mid_id, k1) via mem3(mid_id, ent_id)',
    dims = 'd1',
    measures = 'val'
);

CREATE INDEX scope_b ON facts USING sift_scope (ent_id, dt)
WITH (
    base = 'col_idx',
    pairs = 'mem3(ent_id, mid_id)',
    dims = 'd1',
    measures = 'val'
);

CREATE FUNCTION check_case(p_label text, p_expect_summary boolean) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    q text := $q$
        SELECT 'p1' AS period, d1, count(*) AS n, round(avg(val)::numeric, 6) AS avg_val
        FROM facts
        WHERE dt >= DATE '2025-01-01' AND dt < DATE '2025-04-01'
          AND ent_id IN (
              SELECT ent_id FROM mem1 WHERE k1 = 1
              UNION
              SELECT m3.ent_id FROM mem2 m2 JOIN mem3 m3 ON m3.mid_id = m2.mid_id WHERE m2.k1 = 1
          )
          AND ent_id IN (SELECT ent_id FROM mem3 WHERE mid_id = 1)
        GROUP BY d1
        UNION ALL
        SELECT 'p2' AS period, d1, count(*) AS n, round(avg(val)::numeric, 6) AS avg_val
        FROM facts
        WHERE dt >= DATE '2025-04-01' AND dt < DATE '2025-07-01'
          AND ent_id IN (
              SELECT ent_id FROM mem1 WHERE k1 = 1
              UNION
              SELECT m3.ent_id FROM mem2 m2 JOIN mem3 m3 ON m3.mid_id = m2.mid_id WHERE m2.k1 = 1
          )
          AND ent_id IN (SELECT ent_id FROM mem3 WHERE mid_id = 1)
        GROUP BY d1
    $q$;
    j jsonb;
    v_total_blks bigint;
    v_summary_nodes int;
    v_cover_ha_nodes int;
    v_cover_ha_rows bigint;
    v_diff bigint;
    v_rows int;
BEGIN
    EXECUTE 'CREATE TEMP TABLE t_sift ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE t_pg ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = on';

    SELECT count(*) INTO v_rows FROM t_sift;
    SELECT count(*) INTO v_diff FROM (
        (TABLE t_sift EXCEPT ALL TABLE t_pg)
        UNION ALL
        (TABLE t_pg EXCEPT ALL TABLE t_sift)
    ) d;
    IF v_rows <> 16 OR v_diff <> 0 THEN
        RAISE EXCEPTION '%: parity fail rows=% diff=%', p_label, v_rows, v_diff;
    END IF;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j;
    v_total_blks := COALESCE((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
                  + COALESCE((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0);

    WITH RECURSIVE nodes(plan, under_summary) AS (
        SELECT j->0->'Plan', false
        UNION ALL
        SELECT elem,
               n.under_summary OR (n.plan->>'Custom Plan Provider' = 'Sift Scope Summary')
        FROM nodes n,
             LATERAL jsonb_array_elements(COALESCE(n.plan->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE plan->>'Custom Plan Provider' = 'Sift Scope Summary'),
        count(*) FILTER (
            WHERE under_summary
              AND plan->>'Node Type' = 'Aggregate'
              AND plan->>'Strategy' = 'Hashed'
              AND COALESCE((plan->>'Actual Loops')::bigint, 0) > 0
        ),
        COALESCE(sum(((plan->>'Actual Rows')::numeric * (plan->>'Actual Loops')::numeric)::bigint) FILTER (
            WHERE under_summary
              AND plan->>'Node Type' = 'Aggregate'
              AND plan->>'Strategy' = 'Hashed'
              AND COALESCE((plan->>'Actual Loops')::bigint, 0) > 0
        ), 0)
    INTO v_summary_nodes, v_cover_ha_nodes, v_cover_ha_rows
    FROM nodes;

    IF v_summary_nodes < 2 THEN
        RAISE EXCEPTION '%: expected >=2 Sift Scope Summary nodes, got %', p_label, v_summary_nodes;
    END IF;
    IF p_expect_summary THEN
        IF v_cover_ha_nodes <> 0 OR v_cover_ha_rows <> 0 OR v_total_blks > 150 THEN
            RAISE EXCEPTION '%: unexpected cover_semi blowup: blks=%, ha_nodes=%, ha_rows=%',
                p_label, v_total_blks, v_cover_ha_nodes, v_cover_ha_rows;
        END IF;
    END IF;
END $$;

-- Case 1: O(1) via-rel fast path (mid_id=1 covered by mem2(1,1))
BEGIN;
SELECT check_case('via_fast_path', true);
COMMIT;

-- Case 2: O(|scope_b|) per-member probe (delete mem2(1,1), still covered via mem1(1..10,1))
BEGIN;
DELETE FROM mem2 WHERE k1 = 1 AND mid_id = 1;
SELECT check_case('per_member_probe', true);
ROLLBACK;

-- Case 3: non-subset MVCC fallback (ent_id=5 removed from both mem2 and mem1 -> must fall back cleanly)
BEGIN;
DELETE FROM mem2 WHERE k1 = 1 AND mid_id = 1;
DELETE FROM mem1 WHERE k1 = 1 AND ent_id = 5;
SELECT check_case('non_subset_fallback', false);
ROLLBACK;

DROP SCHEMA cover_semi_union_probe CASCADE;
