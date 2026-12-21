-- Derived single-column non-volatile, non-raising filters on a stored
-- SIFT_PDIM_DICT32 preagg dimension (e.g. lower(attr) IN (...)) are answered
-- directly from the cube by evaluating the predicate once per dictionary entry.
-- Raising expressions are not accepted and keep PG error parity.
LOAD 'pg_sift';
SET client_min_messages = warning;
SET work_mem = '256MB';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE dddf_facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    k2 int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    attr text,
    doc_m jsonb NOT NULL
);

INSERT INTO dddf_facts (id, k1, k2, ts, deleted_at, attr, doc_m)
SELECT i,
       1 + ((i - 1) % 30),
       1 + (i % 2),
       date '2026-08-01' + (i % 28),
       NULL,
       CASE (i % 5)
           WHEN 0 THEN 'v1'
           WHEN 1 THEN 'V1'
           WHEN 2 THEN 'v2'
           WHEN 3 THEN 'v3'
           ELSE 'v4'
       END,
       jsonb_build_object('a', ((i % 10) + 1)::float8, 'b', ((i % 8) + 2)::float8)
FROM generate_series(1, 16000) i;

CREATE INDEX dddf_col ON dddf_facts USING sift_col (id, k1, k2, ts, deleted_at, attr, doc_m)
    WITH (key_order = 'k1, ts', paths = 'doc_m.* float8', preagg = off);

CREATE INDEX dddf_preagg ON dddf_facts USING sift_preagg (k1, date_trunc('month', ts::timestamp), k2, attr)
    WITH (
        base = dddf_col,
        unnest = 'doc_m.*',
        measures = 'avg(value), count(distinct id), count(distinct k1), buckets(value, 6.0, 8.0), per_fact',
        granularity = granule
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE dddf_facts;

DO $$
DECLARE
    q_exact text := $q$
        SELECT j.key, round(avg((j.value #>> '{}')::float8)::numeric, 6) AS av, count(DISTINCT f.id) AS rc
        FROM dddf_facts f
        CROSS JOIN LATERAL jsonb_each(f.doc_m) AS j(key, value)
        WHERE f.deleted_at IS NULL
          AND f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31'
          AND f.attr IN ('v1', 'v2')
        GROUP BY 1
        ORDER BY 1
    $q$;
    q_lower text := $q$
        SELECT j.key, round(avg((j.value #>> '{}')::float8)::numeric, 6) AS av, count(DISTINCT f.id) AS rc
        FROM dddf_facts f
        CROSS JOIN LATERAL jsonb_each(f.doc_m) AS j(key, value)
        WHERE f.deleted_at IS NULL
          AND f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31'
          AND lower(f.attr) IN ('v1', 'v2')
        GROUP BY 1
        ORDER BY 1
    $q$;
    q_raise text := $q$
        SELECT j.key, count(DISTINCT f.id) AS rc
        FROM dddf_facts f
        CROSS JOIN LATERAL jsonb_each(f.doc_m) AS j(key, value)
        WHERE f.deleted_at IS NULL
          AND f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31'
          AND (lower(f.attr) || (1 / CASE WHEN f.attr = 'v3' THEN 0 ELSE 1 END)::text) IN ('v11')
        GROUP BY 1
        ORDER BY 1
    $q$;
    has_sift_explain boolean := current_setting('server_version_num')::int >= 180000;
    line text;
    ctrl_plan text := '';
    lower_plan text := '';
    ctrl_n bigint;
    lower_n bigint;
    pg_err text := '';
    sift_err text := '';
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    DROP TABLE IF EXISTS _dddf_ref;
    EXECUTE format('CREATE TEMP TABLE _dddf_ref AS SELECT to_jsonb(t) AS r FROM (%s) t', q_lower);

    BEGIN
        EXECUTE q_raise;
    EXCEPTION WHEN division_by_zero THEN
        pg_err := 'division_by_zero';
    END;
    IF pg_err <> 'division_by_zero' THEN
        RAISE EXCEPTION 'expected PG division_by_zero, got %', pg_err;
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    DROP TABLE IF EXISTS _dddf_sift;
    EXECUTE format('CREATE TEMP TABLE _dddf_sift AS SELECT to_jsonb(t) AS r FROM (%s) t', q_lower);

    IF EXISTS (
        SELECT 1 FROM (
            (SELECT r FROM _dddf_ref EXCEPT ALL SELECT r FROM _dddf_sift)
            UNION ALL
            (SELECT r FROM _dddf_sift EXCEPT ALL SELECT r FROM _dddf_ref)
        ) diff
    ) THEN
        RAISE EXCEPTION 'lower(attr) IN (...) parity mismatch';
    END IF;

    BEGIN
        EXECUTE q_raise;
    EXCEPTION WHEN division_by_zero THEN
        sift_err := 'division_by_zero';
    END;
    IF sift_err <> pg_err THEN
        RAISE EXCEPTION 'raising expr error mismatch: pg=% sift=%', pg_err, sift_err;
    END IF;

    IF has_sift_explain THEN
        SET LOCAL sift.explain_refusals = on;
        FOR line IN EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SIFT) ' || q_exact LOOP
            ctrl_plan := ctrl_plan || line || E'\n';
        END LOOP;
        ctrl_n := coalesce((regexp_match(ctrl_plan, '(\d+) answered from stored aggregates'))[1]::bigint, 0);
        IF ctrl_n < 1 THEN
            RAISE EXCEPTION 'control attr IN (...) missed preagg (stored=%)', ctrl_n;
        END IF;

        FOR line IN EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SIFT) ' || q_lower LOOP
            lower_plan := lower_plan || line || E'\n';
        END LOOP;
        lower_n := coalesce((regexp_match(lower_plan, '(\d+) answered from stored aggregates'))[1]::bigint, 0);
        IF lower_n < 1 THEN
            RAISE EXCEPTION 'lower(attr) IN (...) missed preagg (stored=%, ctrl=%)', lower_n, ctrl_n;
        END IF;
        RAISE NOTICE 'dict_derived_dim_filter ok: ctrl_stored=%, lower_stored=%', ctrl_n, lower_n;
    END IF;
END $$;

DROP TABLE dddf_facts;
DROP EXTENSION pg_sift;
