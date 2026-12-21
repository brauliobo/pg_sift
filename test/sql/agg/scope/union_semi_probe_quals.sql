-- Regression test for Sift Scope Union Semi-Probe targetlist, projection,
-- and residual join qualification handling.
SET sift.test_create_format1 = off;
\pset format unaligned
SET client_min_messages = warning;
SET work_mem = '256MB';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;

CREATE TABLE ents (
    id int PRIMARY KEY,
    tag text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO ents
SELECT i, 'tag_' || i FROM generate_series(1, 400) i;

CREATE TABLE mem2 (
    id serial PRIMARY KEY,
    k1 int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
INSERT INTO mem2 (k1, entity_id, deleted_at)
SELECT g, ((g * 17 + i) % 400) + 1, NULL
FROM generate_series(1, 20) g, generate_series(1, 300) i;
INSERT INTO mem2 (k1, entity_id, deleted_at)
SELECT 99, i, NULL FROM generate_series(1, 10) i;
DELETE FROM mem2 a USING mem2 b WHERE a.id > b.id AND a.k1 = b.k1 AND a.entity_id = b.entity_id;

CREATE UNIQUE INDEX mem2_active_pairs ON mem2 (k1, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX mem2_active_entity_idx ON mem2 (entity_id, k1) WHERE deleted_at IS NULL;

CREATE TABLE mem1 (
    id serial PRIMARY KEY,
    k2 int NOT NULL,
    entity_id int,
    k1 int,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
INSERT INTO mem1 (k2, entity_id, k1, deleted_at)
SELECT 100, NULL, g, NULL FROM generate_series(1, 20) g;
INSERT INTO mem1 (k2, entity_id, k1, deleted_at)
SELECT 100, 1, NULL, NULL;

CREATE INDEX mem1_active_entity_k2 ON mem1 (entity_id, k2) WHERE deleted_at IS NULL;
CREATE INDEX mem1_active_k1_k2 ON mem1 (k1, k2) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    val int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, ((i - 1) % 400) + 1, date '2026-01-01' + (i % 30), NULL, i % 10
FROM generate_series(1, 2000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, val)
    WITH (key_order = 'entity_id, ts', preagg = off);
CREATE INDEX facts_scope_b ON facts USING sift_scope (entity_id, ts)
    WITH (
        base = facts_col,
        pairs = 'mem1(entity_id, k2) using mem1_active_entity_k2 | mem1(k1, k2) using mem1_active_k1_k2 via mem2(k1, entity_id) using mem2_active_pairs'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE ents, mem2, mem1, facts;

DO $$
DECLARE
    union_subq text := $u$
        SELECT mem1.entity_id FROM mem1
        WHERE mem1.deleted_at IS NULL AND mem1.k2 IN (100) AND mem1.entity_id IS NOT NULL
        UNION
        SELECT gp.entity_id FROM mem1
        INNER JOIN mem2 AS gp ON gp.k1 = mem1.k1 AND gp.deleted_at IS NULL
        WHERE mem1.deleted_at IS NULL AND mem1.k2 IN (100)
    $u$;
    cases text[][];
    i int;
    cname text;
    q text;
    ref_json text;
    sift_json text;
    explain_opts text;
    plan_txt text;
    failures text := '';
BEGIN
    cases := ARRAY[
        ARRAY['count_star_unprojected_key', format($q$
            SELECT count(*) AS cnt
            FROM ents e
            WHERE e.id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = 99)
              AND e.id IN (%s)
        $q$, union_subq)],
        ARRAY['non_key_column_only', format($q$
            SELECT e.tag
            FROM ents e
            WHERE e.id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = 99)
              AND e.id IN (%s)
            ORDER BY e.tag
        $q$, union_subq)],
        ARRAY['cte_semi_join_unprojected_key', format($q$
            WITH matched AS MATERIALIZED (
                SELECT e.tag
                FROM ents e
                WHERE e.id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = 99)
                  AND e.id IN (%s)
            )
            SELECT count(*) AS cnt FROM matched
        $q$, union_subq)],
        ARRAY['inner_join_select_union_col', format($q$
            SELECT u.entity_id
            FROM ents e
            INNER JOIN (%s) u ON u.entity_id = e.id
            WHERE e.id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = 99)
            ORDER BY u.entity_id
        $q$, union_subq)],
        ARRAY['dropped_extra_join_qual', format($q$
            SELECT e.id
            FROM ents e
            INNER JOIN (%s) u ON u.entity_id = e.id AND (e.id + u.entity_id) < 0
            WHERE e.id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = 99)
            ORDER BY e.id
        $q$, union_subq)]
    ];

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    IF current_setting('server_version_num')::int >= 180000 THEN
        explain_opts := 'COSTS OFF, SIFT';
    ELSE
        explain_opts := 'COSTS OFF';
    END IF;
    plan_txt := '';
    FOR q IN EXECUTE format(
        'EXPLAIN (%s) SELECT e.id FROM ents e WHERE e.id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = 99) AND e.id IN (%s)',
        explain_opts, union_subq
    ) LOOP
        plan_txt := plan_txt || q || E'\n';
    END LOOP;
    IF position('Sift Scope Union Semi-Probe' IN plan_txt) = 0 THEN
        RAISE EXCEPTION 'PRECONDITION FAIL: control query did not choose Sift Scope Union Semi-Probe:%', E'\n' || plan_txt;
    END IF;

    FOR i IN 1 .. array_length(cases, 1) LOOP
        cname := cases[i][1];
        q := cases[i][2];

        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        DROP TABLE IF EXISTS _ref_rows;
        EXECUTE format('CREATE TEMP TABLE _ref_rows AS SELECT to_jsonb(t) AS r FROM (%s) t', q);
        SELECT coalesce(jsonb_agg(r ORDER BY r::text), '[]'::jsonb)::text INTO ref_json FROM _ref_rows;

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        BEGIN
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
        EXCEPTION WHEN OTHERS THEN
            failures := failures || format(E'\n[%s] PLANNER/EXEC ERROR: %s (%s)', cname, SQLERRM, SQLSTATE);
        END;
    END LOOP;

    IF failures <> '' THEN
        RAISE EXCEPTION '[union_semi_probe_quals] FAIL:%', failures;
    END IF;
    RAISE NOTICE '[union_semi_probe_quals] PASS: all 5 cases matched sift-off with zero errors';
END $$;

DROP TABLE facts, ents, mem1, mem2;
