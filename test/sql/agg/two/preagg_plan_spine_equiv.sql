-- Equivalence regression test for Consolidation 04:
-- Two-level aggregate preagg arm planning (including jexpr_cache across non-disjoint retry),
-- cohort sharing, spine LEFT JOIN + fold evaluation, and generic-agg fit/spill pricing.
-- Abstract names only; runs in < 3 s and verifies Sift Two-Level Aggregate plan + exact parity.

\set ON_ERROR_STOP on
\timing off

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (
    id      bigint NOT NULL,
    ent_id  integer NOT NULL,
    dt      date NOT NULL,
    doc     jsonb NOT NULL
);

CREATE TABLE spine_dim (
    k1      text NOT NULL,
    label   text NOT NULL
);

INSERT INTO spine_dim (k1, label)
SELECT 'c_' || g::text, 'lbl_' || g::text
FROM generate_series(0, 7) AS g;

INSERT INTO facts (id, ent_id, dt, doc)
SELECT
    g,
    1 + (g % 25),
    date '2025-01-01' + (g % 60),
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object('k1', 'c_' || (g % 6)::text, 'tag', CASE WHEN g % 3 = 0 THEN 'p' ELSE 'q' END, 'val', (g % 11) + 1),
            jsonb_build_object('k1', 'c_' || ((g + 2) % 6)::text, 'tag', CASE WHEN g % 2 = 0 THEN 'q' ELSE 'r' END, 'val', (g % 7) + 2)
        )
    )
FROM generate_series(1, 2000) AS g;

CREATE INDEX facts_col_idx ON facts USING sift_col (id, ent_id, dt, doc);
VACUUM (ANALYZE) facts, spine_dim;

DO $$
DECLARE
    q_name   text;
    q_sql    text;
    plan_txt text;
    plan_ln  text;
    n_diff   bigint;
    q_list   text[][] := ARRAY[
        -- 1. Single-arm two-level aggregate with spine LEFT JOIN (exercises spine.c + fold.c + hash.c)
        ARRAY['single_arm_spine_left', $Q$
            SELECT s.k1, s.label,
                   count(DISTINCT u.id) AS d_ids,
                   coalesce(sum(u.v), 0) AS s_v
            FROM spine_dim s
            LEFT JOIN (
                SELECT f.id, (e->>'k1') AS k1, sum((e->>'val')::int) AS v
                FROM facts f, jsonb_array_elements(f.doc->'items') AS e
                WHERE f.ent_id BETWEEN 1 AND 15
                GROUP BY f.id, (e->>'k1')
            ) u ON u.k1 = s.k1
            GROUP BY s.k1, s.label
            ORDER BY 1, 2
        $Q$],
        -- 2. Disjoint multi-arm UNION ALL two-level aggregate (exercises cohorts + arm_groups commit)
        ARRAY['disjoint_union_arms', $Q$
            SELECT u.k1, count(DISTINCT u.id) AS d_ids, sum(u.v) AS s_v
            FROM (
                SELECT f.id, (e->>'k1') AS k1, sum((e->>'val')::int) AS v
                FROM facts f, jsonb_array_elements(f.doc->'items') AS e
                WHERE f.dt < date '2025-02-01' AND (e->>'tag') = 'p'
                GROUP BY f.id, (e->>'k1')
                UNION ALL
                SELECT f.id, (e->>'k1') AS k1, sum((e->>'val')::int) AS v
                FROM facts f, jsonb_array_elements(f.doc->'items') AS e
                WHERE f.dt >= date '2025-02-01' AND (e->>'tag') = 'q'
                GROUP BY f.id, (e->>'k1')
            ) u
            GROUP BY u.k1
            ORDER BY 1
        $Q$],
        -- 3. Overlapping (non-disjoint) 3-arm UNION ALL with spine INNER JOIN and count(DISTINCT id)
        --    (exercises non-disjoint retry in two_run_preagg + spine join)
        ARRAY['overlapping_3arm_spine', $Q$
            SELECT s.label, u.k1, count(DISTINCT u.id) AS d_ids, sum(u.v) AS s_v
            FROM (
                SELECT f.id, (e->>'k1') AS k1, sum((e->>'val')::int) AS v
                FROM facts f, jsonb_array_elements(f.doc->'items') AS e
                WHERE f.ent_id <= 12 AND (e->>'tag') = 'p'
                GROUP BY f.id, (e->>'k1')
                UNION ALL
                SELECT f.id, (e->>'k1') AS k1, sum((e->>'val')::int) AS v
                FROM facts f, jsonb_array_elements(f.doc->'items') AS e
                WHERE f.ent_id BETWEEN 8 AND 20 AND (e->>'tag') = 'q'
                GROUP BY f.id, (e->>'k1')
                UNION ALL
                SELECT f.id, (e->>'k1') AS k1, sum((e->>'val')::int) AS v
                FROM facts f, jsonb_array_elements(f.doc->'items') AS e
                WHERE f.ent_id >= 15 AND (e->>'tag') = 'r'
                GROUP BY f.id, (e->>'k1')
            ) u
            JOIN spine_dim s ON s.k1 = u.k1
            GROUP BY s.label, u.k1
            ORDER BY 1, 2
        $Q$],
        -- 4. Two-level aggregate with generic numeric PG aggregate (exercises two_gen_can_spill / two_gen_fits)
        ARRAY['two_level_generic_agg', $Q$
            SELECT u.k1, count(DISTINCT u.id) AS d_ids,
                   sum(u.v::numeric) AS s_num, round(avg(u.v::numeric), 4) AS avg_num
            FROM (
                SELECT f.id, (e->>'k1') AS k1, sum((e->>'val')::int) AS v
                FROM facts f, jsonb_array_elements(f.doc->'items') AS e
                WHERE (e->>'tag') = 'p'
                GROUP BY f.id, (e->>'k1')
                UNION ALL
                SELECT f.id, (e->>'k1') AS k1, sum((e->>'val')::int) AS v
                FROM facts f, jsonb_array_elements(f.doc->'items') AS e
                WHERE (e->>'tag') = 'q'
                GROUP BY f.id, (e->>'k1')
            ) u
            GROUP BY u.k1
            ORDER BY 1
        $Q$]
    ];
    i int;
BEGIN
    CREATE TEMP TABLE _ref (r text) ON COMMIT DROP;
    CREATE TEMP TABLE _sft (r text) ON COMMIT DROP;

    FOR i IN 1 .. array_length(q_list, 1) LOOP
        q_name := q_list[i][1];
        q_sql  := q_list[i][2];

        TRUNCATE _ref, _sft;

        EXECUTE 'SET LOCAL sift.enable_agg = off';
        EXECUTE 'SET LOCAL sift.enable_scan = off';
        EXECUTE 'SET LOCAL sift.enable_col_scan = off';
        EXECUTE 'INSERT INTO _ref SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';

        EXECUTE 'SET LOCAL sift.enable_agg = on';
        EXECUTE 'SET LOCAL sift.enable_scan = on';
        EXECUTE 'SET LOCAL sift.enable_col_scan = on';

        plan_txt := '';
        FOR plan_ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q_sql LOOP
            plan_txt := plan_txt || plan_ln || E'\n';
        END LOOP;
        IF plan_txt !~ 'Sift Two-Level Aggregate' THEN
            RAISE EXCEPTION '[04-agg-two-preagg-plan-spine:%] expected Sift Two-Level Aggregate in plan:%', q_name, E'\n' || plan_txt;
        END IF;

        EXECUTE 'INSERT INTO _sft SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';

        SELECT count(*) INTO n_diff FROM (
            (SELECT r FROM _ref EXCEPT ALL SELECT r FROM _sft)
            UNION ALL
            (SELECT r FROM _sft EXCEPT ALL SELECT r FROM _ref)
        ) d;

        IF n_diff <> 0 THEN
            RAISE EXCEPTION '[04-agg-two-preagg-plan-spine:%] PARITY MISMATCH (% differing rows)', q_name, n_diff;
        END IF;

        RAISE NOTICE '[04-agg-two-preagg-plan-spine:%] PASS (% rows)', q_name, (SELECT count(*) FROM _sft);
    END LOOP;
END $$;

DROP TABLE facts, spine_dim;
DROP EXTENSION pg_sift;
