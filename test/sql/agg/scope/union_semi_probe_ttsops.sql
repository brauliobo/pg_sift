-- Regression test for TTSOpsVirtual slot materialization in Sift Scope Union Semi-Probe
-- (covers CteScan / Result / text columns with both ps_ProjInfo == NULL and != NULL).
SET sift.test_create_format1 = off;
\pset format unaligned
SET client_min_messages = warning;
SET work_mem = '64MB';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;

CREATE TABLE ents (
    id int PRIMARY KEY,
    name text,
    k1 text,
    k2 text,
    k3 text,
    k4 text
) WITH (autovacuum_enabled = false);

CREATE TABLE links_a (
    id int PRIMARY KEY,
    sub_id int,
    ent_id int,
    grp_id int,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE INDEX links_a_active_ent_sub ON links_a (ent_id, sub_id)
    WHERE deleted_at IS NULL AND ent_id IS NOT NULL;
CREATE INDEX links_a_active_grp_sub ON links_a (grp_id, sub_id)
    WHERE deleted_at IS NULL AND grp_id IS NOT NULL;

CREATE TABLE links_b (
    id int PRIMARY KEY,
    grp_id int,
    ent_id int,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE INDEX links_b_active_pairs ON links_b (ent_id, grp_id)
    WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id int PRIMARY KEY,
    ent_id int NOT NULL,
    dt date NOT NULL,
    deleted_at timestamptz,
    val float8
) WITH (autovacuum_enabled = false);
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, deleted_at, val)
    WITH (key_order = 'ent_id, dt');
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
    WITH (
        base = col_idx,
        pairs = 'links_a(ent_id, sub_id) using links_a_active_ent_sub | links_a(grp_id, sub_id) using links_a_active_grp_sub via links_b(grp_id, ent_id) using links_b_active_pairs'
    )
    WHERE deleted_at IS NULL;

INSERT INTO ents VALUES
    (1, 'e1', 't1', NULL, 'c1', 'x1'),
    (2, 'e2', 't2', NULL, 'c1', 'x2'),
    (3, 'e3', 't1', NULL, 'c2', 'x3');

INSERT INTO links_b VALUES
    (1, 10, 2, NULL),
    (2, 10, 3, NULL);

INSERT INTO links_a VALUES
    (1, 1, 1, NULL, NULL),
    (2, 1, NULL, 10, NULL);

INSERT INTO facts VALUES
    (1, 1, '2026-12-17', NULL, 9.0),
    (2, 2, '2026-12-17', NULL, 8.0),
    (3, 3, '2026-12-17', NULL, 7.0);

VACUUM ANALYZE ents, links_a, links_b, facts;

DO $$
DECLARE
    union_subq text := $u$
        SELECT links_a.ent_id
        FROM links_a
        WHERE links_a.deleted_at IS NULL AND links_a.sub_id = 1 AND links_a.ent_id IS NOT NULL
        UNION
        SELECT lb.ent_id
        FROM links_a
        INNER JOIN links_b AS lb ON lb.grp_id = links_a.grp_id AND lb.deleted_at IS NULL
        WHERE links_a.deleted_at IS NULL AND links_a.sub_id = 1
    $u$;
    cases text[][];
    i int;
    cname text;
    q text;
    plan_txt text;
    line text;
    ref_json text;
    sift_json text;
    failures text := '';
BEGIN
    cases := ARRAY[
        -- ps_ProjInfo == NULL under Result + MATERIALIZED CteScan (original SIGSEGV repro)
        ARRAY['cte_result_star', format($q$
            WITH ents_cte AS MATERIALIZED (
                SELECT ents.*, jsonb_build_object('id', ents.id, 'name', ents.name) AS meta, 'base'::text AS tag
                FROM ents
                WHERE ents.k3 = 'c1'
                  AND ents.id IN (%s)
            )
            SELECT id, name, k1, k2, k3, k4, meta, tag FROM ents_cte ORDER BY id
        $q$, union_subq)],
        -- ps_ProjInfo == NULL feeding directly into Sort + text columns
        ARRAY['direct_star_sort', format($q$
            SELECT ents.*
            FROM ents
            WHERE ents.k3 = 'c1'
              AND ents.id IN (%s)
            ORDER BY ents.k4, ents.id
        $q$, union_subq)],
        -- ps_ProjInfo != NULL projecting trailing text columns inside CustomScan
        ARRAY['proj_text_expr', format($q$
            SELECT ents.k4, ents.name || ':' || ents.k1 AS label, coalesce(ents.k2, 'nil') AS k2_val
            FROM ents
            WHERE ents.k3 = 'c1'
              AND ents.id IN (%s)
            ORDER BY ents.k4
        $q$, union_subq)],
        -- ps_ProjInfo != NULL feeding MATERIALIZED CteScan
        ARRAY['cte_proj_text', format($q$
            WITH ents_cte AS MATERIALIZED (
                SELECT ents.name, ents.k4, length(ents.k4) AS k4_len
                FROM ents
                WHERE ents.k3 = 'c1'
                  AND ents.id IN (%s)
            )
            SELECT name, k4, k4_len FROM ents_cte ORDER BY k4
        $q$, union_subq)]
    ];

    FOR i IN 1 .. array_length(cases, 1) LOOP
        cname := cases[i][1];
        q := cases[i][2];

        SET LOCAL sift.enable_agg = on;
        plan_txt := '';
        FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
            plan_txt := plan_txt || line || E'\n';
        END LOOP;
        IF position('Sift Scope Union Semi-Probe' IN plan_txt) = 0 THEN
            RAISE EXCEPTION 'PRECONDITION FAIL [%]: expected Sift Scope Union Semi-Probe:%', cname, E'\n' || plan_txt;
        END IF;

        SET LOCAL sift.enable_agg = off;
        DROP TABLE IF EXISTS _ref_rows;
        EXECUTE format('CREATE TEMP TABLE _ref_rows AS SELECT to_jsonb(t) AS r FROM (%s) t', q);
        SELECT coalesce(jsonb_agg(r ORDER BY r::text), '[]'::jsonb)::text INTO ref_json FROM _ref_rows;

        SET LOCAL sift.enable_agg = on;
        DROP TABLE IF EXISTS _sift_rows;
        EXECUTE format('CREATE TEMP TABLE _sift_rows AS SELECT to_jsonb(t) AS r FROM (%s) t', q);
        SELECT coalesce(jsonb_agg(r ORDER BY r::text), '[]'::jsonb)::text INTO sift_json FROM _sift_rows;

        IF EXISTS (
            SELECT 1 FROM (
                (SELECT r FROM _ref_rows EXCEPT ALL SELECT r FROM _sift_rows)
                UNION ALL
                (SELECT r FROM _sift_rows EXCEPT ALL SELECT r FROM _ref_rows)
            ) diff
        ) THEN
            failures := failures || format(E'\n[%s] WRONG ANSWER: sift=%s vs pg=%s', cname, sift_json, ref_json);
        END IF;
    END LOOP;

    IF failures <> '' THEN
        RAISE EXCEPTION '[union_semi_probe_ttsops] FAIL:%', failures;
    END IF;
    RAISE NOTICE '[union_semi_probe_ttsops] PASS: all % cases matched sift-off', array_length(cases, 1);
END $$;

DROP TABLE facts, ents, links_a, links_b;
