LOAD 'pg_sift';
SET client_min_messages = warning;
SET work_mem = '256MB';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL,
    tag text NOT NULL
);
INSERT INTO ents
SELECT i, 'k' || (i % 3), CASE WHEN i <= 20 THEN 't1' ELSE 't2' END
FROM generate_series(1, 200) i;

CREATE TABLE facts_map (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    flag int NOT NULL DEFAULT 0,
    doc jsonb NOT NULL
);
INSERT INTO facts_map (id, entity_id, ts, flag, doc)
SELECT i,
       1 + ((i - 1) % 200),
       CASE WHEN i <= 10000 THEN date '2025-01-01' + (i % 20)
            ELSE date '2026-08-01' + (i % 28) END,
       0,
       CASE WHEN i <= 10000 THEN '{}'::jsonb
            ELSE jsonb_build_object('k1', ((i % 10) + 1)::float8, 'k2', 5.0) END
FROM generate_series(1, 30000) i;

CREATE INDEX facts_map_col ON facts_map USING sift_col (id, entity_id, ts, flag, doc)
    WITH (key_order = 'ts, entity_id', paths = 'doc.* float8', preagg = off);

CREATE TABLE facts_scalar (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    flag int NOT NULL DEFAULT 0,
    doc jsonb NOT NULL
);
INSERT INTO facts_scalar (id, entity_id, ts, flag, doc)
SELECT i,
       1 + ((i - 1) % 200),
       date '2026-08-01' + (i % 28),
       0,
       jsonb_build_object('k1', ((i % 10) + 1)::float8)
FROM generate_series(1, 20000) i;

CREATE INDEX facts_scalar_col ON facts_scalar USING sift_col (id, entity_id, ts, flag, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.k1 float8', preagg = off);

UPDATE facts_scalar SET flag = 1 WHERE id = 1;

ANALYZE ents;
ANALYZE facts_map;
ANALYZE facts_scalar;

DO $$
DECLARE
    q_map_avg text := $q$
        SELECT e.kind, count(f.id) AS cnt, round(avg((f.doc ->> 'k1')::float8)::numeric, 6) AS av
        FROM facts_map f
        INNER JOIN ents e ON e.id = f.entity_id
        WHERE f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31' AND e.tag = 't1'
        GROUP BY e.kind
        ORDER BY e.kind
    $q$;
    q_map_sum text := $q$
        SELECT e.kind, count(f.id) AS cnt, round(sum((f.doc ->> 'k1')::float8)::numeric, 6) AS sm
        FROM facts_map f
        INNER JOIN ents e ON e.id = f.entity_id
        WHERE f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31' AND e.tag = 't1'
        GROUP BY e.kind
        ORDER BY e.kind
    $q$;
    q_scalar_avg text := $q$
        SELECT e.kind, count(f.id) AS cnt, round(avg((f.doc ->> 'k1')::float8)::numeric, 6) AS av
        FROM facts_scalar f
        INNER JOIN ents e ON e.id = f.entity_id
        WHERE f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31' AND e.tag = 't1'
        GROUP BY e.kind
        ORDER BY e.kind
    $q$;
    cases text[][];
    i int;
    cname text;
    q text;
    line text;
    plan_txt text;
    ctrl_plan text;
    failures text := '';
    has_sift_explain boolean := current_setting('server_version_num')::int >= 180000;
BEGIN
    IF has_sift_explain THEN
        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        ctrl_plan := '';
        FOR line IN EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SIFT) ' || q_map_sum LOOP
            ctrl_plan := ctrl_plan || line || E'\n';
        END LOOP;
        IF position('Custom Scan (Sift Aggregate)' IN ctrl_plan) = 0
           OR position('Aggregate Source: PostgreSQL' IN ctrl_plan) > 0 THEN
            RAISE EXCEPTION 'PRECONDITION FAIL: sum() control did not run natively in Sift Aggregate:%', E'\n' || ctrl_plan;
        END IF;
    END IF;

    cases := ARRAY[
        ARRAY['wildcard_map_empty_granule', q_map_avg],
        ARRAY['scalar_unrelated_col_delta', q_scalar_avg]
    ];

    FOR i IN 1 .. array_length(cases, 1) LOOP
        cname := cases[i][1];
        q := cases[i][2];

        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        DROP TABLE IF EXISTS _ref_rows;
        EXECUTE format('CREATE TEMP TABLE _ref_rows AS SELECT to_jsonb(t) AS r FROM (%s) t', q);

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        IF has_sift_explain THEN
            plan_txt := '';
            FOR line IN EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SIFT) ' || q LOOP
                plan_txt := plan_txt || line || E'\n';
            END LOOP;
        END IF;
        DROP TABLE IF EXISTS _sift_rows;
        EXECUTE format('CREATE TEMP TABLE _sift_rows AS SELECT to_jsonb(t) AS r FROM (%s) t', q);

        IF EXISTS (
            SELECT 1 FROM (
                (SELECT r FROM _ref_rows EXCEPT ALL SELECT r FROM _sift_rows)
                UNION ALL
                (SELECT r FROM _sift_rows EXCEPT ALL SELECT r FROM _ref_rows)
            ) diff
        ) THEN
            failures := failures || format(E'\n[%s] PARITY MISMATCH', cname);
        END IF;

        IF has_sift_explain AND (
            position('Custom Scan (Sift Aggregate)' IN plan_txt) = 0
            OR position('Aggregate Source: PostgreSQL' IN plan_txt) > 0
        ) THEN
            failures := failures || format(
                E'\n[%s] BAILED TO Aggregate Source: PostgreSQL (plan=%s)',
                cname,
                (SELECT string_agg(l, ' | ') FROM unnest(string_to_array(plan_txt, E'\n')) l WHERE l ~ '(Custom Scan|Aggregate Source|Index:|Granules:)')
            );
        END IF;
    END LOOP;

    IF failures <> '' THEN
        RAISE EXCEPTION '[path_avg_map_col_delta] FAIL:%', failures;
    END IF;
    RAISE NOTICE '[path_avg_map_col_delta] PASS';
END $$;

DROP TABLE facts_scalar;
DROP TABLE facts_map;
DROP TABLE ents;
