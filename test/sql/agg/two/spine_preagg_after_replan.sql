-- Verify spine preagg survives a non-disjoint arm re-plan (jexpr_cache preserved).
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

-- Non-disjoint 2-arm UNION ALL with spine INNER JOIN and count(DISTINCT id)
-- triggers the !has_pair re-plan path when rewrite_dist_id != 0.
DO $$
DECLARE
    q_sql    text := $Q$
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
        ) u
        JOIN spine_dim s ON s.k1 = u.k1
        GROUP BY s.label, u.k1
        ORDER BY 1, 2
    $Q$;
    plan_txt text := '';
    plan_ln  text;
    n_diff   bigint;
BEGIN
    CREATE TEMP TABLE _ref (r text) ON COMMIT DROP;
    CREATE TEMP TABLE _sft (r text) ON COMMIT DROP;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'INSERT INTO _ref SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    FOR plan_ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q_sql LOOP
        plan_txt := plan_txt || plan_ln || E'\n';
    END LOOP;
    IF plan_txt !~ 'Sift Two-Level Aggregate' THEN
        RAISE EXCEPTION 'expected Sift Two-Level Aggregate in plan:%', E'\n' || plan_txt;
    END IF;
    EXECUTE 'INSERT INTO _sft SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';

    SELECT count(*) INTO n_diff FROM (
        (SELECT r FROM _ref EXCEPT ALL SELECT r FROM _sft)
        UNION ALL
        (SELECT r FROM _sft EXCEPT ALL SELECT r FROM _ref)
    ) d;
    IF n_diff <> 0 THEN
        RAISE EXCEPTION 'PARITY MISMATCH (% differing rows)', n_diff;
    END IF;
    RAISE NOTICE 'spine_preagg_after_replan PASS (% rows)', (SELECT count(*) FROM _sft);
END $$;

DROP TABLE facts, spine_dim;
DROP EXTENSION pg_sift;
