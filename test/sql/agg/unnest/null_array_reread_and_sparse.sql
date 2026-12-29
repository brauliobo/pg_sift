-- Regression: F2 CUnRun NULL-array heap reread fix (zero heap rereads on SQL NULL arrays,
-- preserving non-array JSONB error semantics) and wide-granule sparse-decode + map-key load_elems.
SET sift.test_create_format1 = off;
\pset format unaligned
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;

CREATE SCHEMA unnest_null_sparse;
SET search_path TO unnest_null_sparse, public;

-- Part 1: CUnRun NULL-array heap reread (0 rereads on SQL NULL, error preserved on non-array)
CREATE TABLE events (
    id         bigint PRIMARY KEY,
    entity_id  integer NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamptz,
    metrics    jsonb,
    items      jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO events (id, entity_id, event_date, deleted_at, metrics, items)
SELECT
    g,
    1 + (g % 60),
    DATE '2025-01-01' + ((g * 7) % 730),
    NULL,
    jsonb_build_object('score', ((g % 10) + 1)::float8, 'aux', (g % 5)::float8),
    CASE
        WHEN g % 5 IN (0, 1) THEN NULL
        WHEN g % 5 = 2 THEN '[{"kind":"alpha"},{"kind":"beta"}]'::jsonb
        WHEN g % 5 = 3 THEN '[{"kind":"beta"}]'::jsonb
        ELSE '[]'::jsonb
    END
FROM generate_series(1, 12000) AS g;

-- Add one non-array JSONB row in a separate entity_id = 99 to verify error semantics
INSERT INTO events (id, entity_id, event_date, deleted_at, metrics, items)
VALUES (12001, 99, DATE '2026-12-01', NULL, '{"score": 8}'::jsonb, '{"not_an_array": true}'::jsonb);

CREATE INDEX events_col ON events USING sift_col (id, entity_id, event_date, deleted_at, metrics, items)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'metrics.* float8, items[]{kind text}'
);
VACUUM ANALYZE events;

DO $$
DECLARE
    q text := $SQL$
        SELECT
            CASE WHEN (metrics->>'score')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band,
            count(id) AS cnt,
            count(id) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "beta")')) AS with_beta,
            count(id) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind != "beta")')) AS with_other,
            count(id) FILTER (WHERE jsonb_array_length(items) != 0) AS non_empty
        FROM events
        WHERE deleted_at IS NULL
          AND entity_id BETWEEN 1 AND 15
          AND ((event_date >= DATE '2026-11-15' AND event_date <= DATE '2026-12-15')
            OR (event_date >= DATE '2025-11-15' AND event_date <= DATE '2025-12-15'))
        GROUP BY 1
        ORDER BY 1
    $SQL$;
    diff_cnt bigint;
    plan_txt text;
    rereads  bigint;
BEGIN
    CREATE TEMP TABLE _sift_rows ON COMMIT DROP AS
        SELECT NULL::text AS band, NULL::bigint AS cnt, NULL::bigint AS with_beta,
               NULL::bigint AS with_other, NULL::bigint AS non_empty WHERE false;
    CREATE TEMP TABLE _pg_rows ON COMMIT DROP AS SELECT * FROM _sift_rows WHERE false;

    EXECUTE 'INSERT INTO _sift_rows ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'INSERT INTO _pg_rows ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _sift_rows EXCEPT ALL SELECT * FROM _pg_rows)
        UNION ALL
        (SELECT * FROM _pg_rows EXCEPT ALL SELECT * FROM _sift_rows)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'null_array parity mismatch: %', diff_cnt;
    END IF;

    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO plan_txt;
    IF position('Sift Aggregate' IN plan_txt) = 0 THEN
        RAISE EXCEPTION 'expected Sift Aggregate';
    END IF;
    rereads := COALESCE((regexp_match(plan_txt, '"Rows Reread From Heap":\s*(\d+)'))[1]::bigint, 0);
    IF rereads <> 0 THEN
        RAISE EXCEPTION 'expected 0 heap rereads on NULL arrays, got %', rereads;
    END IF;
END $$;

SELECT 'null_array_zero_rereads_ok' AS check1;

-- Non-array JSONB must still raise the exact PostgreSQL error
SELECT
    count(id) FILTER (WHERE jsonb_path_exists(items, '$[*] ? (@.kind == "beta")')) AS with_beta,
    count(id) FILTER (WHERE jsonb_array_length(items) != 0) AS non_empty
FROM events
WHERE deleted_at IS NULL AND entity_id = 99;

-- Part 2: Wide-granule sparse decode + map-key load_elems + shared_batch multi-arm parity
CREATE TABLE records (
    id         bigint PRIMARY KEY,
    entity_id  integer NOT NULL,
    event_date date NOT NULL,
    val        bigint NOT NULL,
    deleted_at timestamptz,
    metrics    jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO records (id, entity_id, event_date, val, deleted_at, metrics)
SELECT
    g,
    1 + (g % 20),
    DATE '2025-01-01' + ((g * 3) % 730),
    g * 3,
    NULL,
    jsonb_build_object(
        'k0', ((g % 10) + 1)::float8,
        'k1', ((g % 7) + 1)::float8,
        'k2', ((g % 5) + 1)::float8,
        'k3', ((g % 9) + 1)::float8,
        'k4', ((g % 4) + 1)::float8,
        'k5', ((g % 6) + 1)::float8
    )
FROM generate_series(1, 20000) AS g;

CREATE INDEX records_col ON records USING sift_col (id, entity_id, event_date, val, deleted_at, metrics)
WITH (key_order = 'entity_id, event_date', paths = 'metrics.* float8');
VACUUM ANALYZE records;

DO $$
DECLARE
    q text := $SQL$
        SELECT
            1 AS arm,
            CASE WHEN (metrics->>'k0')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band,
            count(id) AS cnt,
            sum(val) AS sv
        FROM records
        WHERE deleted_at IS NULL
          AND entity_id IN (1, 2, 3)
          AND event_date >= DATE '2026-11-15' AND event_date <= DATE '2026-12-15'
        GROUP BY 2
        UNION ALL
        SELECT
            2 AS arm,
            CASE WHEN (metrics->>'k1')::float8 > 4 THEN 'hi' ELSE 'lo' END AS band,
            count(id) AS cnt,
            sum(val) AS sv
        FROM records
        WHERE deleted_at IS NULL
          AND entity_id IN (4, 5)
          AND event_date >= DATE '2025-11-15' AND event_date <= DATE '2025-12-15'
        GROUP BY 2
        ORDER BY 1, 2
    $SQL$;
    diff_cnt bigint;
BEGIN
    CREATE TEMP TABLE _s2 ON COMMIT DROP AS
        SELECT NULL::int AS arm, NULL::text AS band, NULL::bigint AS cnt, NULL::numeric AS sv WHERE false;
    CREATE TEMP TABLE _p2 ON COMMIT DROP AS SELECT * FROM _s2 WHERE false;

    EXECUTE 'INSERT INTO _s2 ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'INSERT INTO _p2 ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _s2 EXCEPT ALL SELECT * FROM _p2)
        UNION ALL
        (SELECT * FROM _p2 EXCEPT ALL SELECT * FROM _s2)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'wide_sparse parity mismatch: %', diff_cnt;
    END IF;
END $$;

SELECT 'wide_sparse_parity_ok' AS check2;

DROP SCHEMA unnest_null_sparse CASCADE;
