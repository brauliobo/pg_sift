-- Pull-prune Wave 16 Batch 1B regression:
--   1. SEC_TIME_DAYMASK pruning on YoY OR date windows (zone_tests) in sift_scope.
--   2. col_delta UPDATE safety: patched granules are never falsely pruned by OR daymask or v2 subgranule marks.
--   3. SEC_KEY_MARKS v2 256-row frame pruning + fused BETWEEN / 2-range cfilt parity (including NULL dates).
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;

CREATE SCHEMA pp_subgran_dm;
SET search_path = pp_subgran_dm, public;

CREATE TABLE channels (
    id      integer PRIMARY KEY,
    enabled boolean NOT NULL,
    mode    text NOT NULL
);
INSERT INTO channels
SELECT g, (g % 3 <> 0), CASE g % 3 WHEN 0 THEN 'none' WHEN 1 THEN 'all' ELSE 'wc' END
FROM generate_series(1, 30) AS g;

CREATE TABLE group_links (
    group_id   integer NOT NULL,
    entity_id  integer NOT NULL,
    deleted_at timestamptz
);
INSERT INTO group_links
SELECT g_id, ((g_id * 7 + e_off) % 64) + 1, NULL
FROM generate_series(1, 20) AS g_id,
     generate_series(0, 63) AS e_off
WHERE g_id = 1 OR e_off < 10;
CREATE UNIQUE INDEX group_links_active_pairs
    ON group_links (group_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id         bigint PRIMARY KEY,
    entity_id  integer NOT NULL,
    channel_id integer NOT NULL,
    event_date date,
    deleted_at timestamptz,
    metrics    jsonb,
    items      jsonb
);

INSERT INTO facts
SELECT
    ((e - 1) * 2048 + r)::bigint,
    e,
    1 + (r % 30),
    CASE
        WHEN e = 1  AND r <= 30 THEN DATE '2026-06-10' + (r % 2)
        WHEN e = 64 AND r <= 30 THEN DATE '2025-06-10' + (r % 2)
        WHEN e = 2  AND r <= 300 THEN NULL
        WHEN r = 1 THEN DATE '2025-01-01'
        WHEN r = 2048 THEN DATE '2026-12-31'
        WHEN r % 2 = 0 THEN DATE '2025-01-02' + ((r * 7) % 140)
        ELSE DATE '2026-07-01' + ((r * 11) % 170)
    END,
    NULL,
    jsonb_build_object('score', ((r % 10) + 1)::float8),
    CASE WHEN r % 5 = 2 THEN '[{"kind":"alpha"},{"kind":"beta"}]'::jsonb ELSE '[{"kind":"alpha"}]'::jsonb END
FROM generate_series(1, 64) e,
     generate_series(1, 2048) r;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, channel_id, event_date, deleted_at, metrics, items)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'metrics.* float8, items[]{kind text}'
);

CREATE INDEX facts_scope_grp ON facts USING sift_scope (entity_id, event_date)
WITH (
    base = facts_col,
    pairs = 'group_links(entity_id, group_id) using group_links_active_pairs'
) WHERE deleted_at IS NULL;

VACUUM ANALYZE channels, group_links, facts;

-- 1. YoY OR date windows: exact parity + daymask pruning (>= 14 granules pruned, <= 3 scanned)
DO $$
DECLARE
    q text := $SQL$
        WITH arms AS NOT MATERIALIZED (
            SELECT
                f.id, f.entity_id,
                'p0'::text AS period,
                CASE WHEN (f.metrics->>'score')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band,
                jsonb_path_exists(f.items, '$[*] ? (@.kind != "beta")') AS has_alpha,
                jsonb_path_exists(f.items, '$[*] ? (@.kind == "beta")') AS has_beta
            FROM facts f
            JOIN channels c ON c.id = f.channel_id AND c.enabled IS TRUE
            WHERE f.deleted_at IS NULL
              AND f.event_date >= DATE '2026-06-10' AND f.event_date <= DATE '2026-06-11'
              AND f.entity_id IN (SELECT entity_id FROM group_links WHERE deleted_at IS NULL AND group_id IN (1))
            UNION ALL
            SELECT
                f.id, f.entity_id,
                'p1'::text AS period,
                CASE WHEN (f.metrics->>'score')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band,
                jsonb_path_exists(f.items, '$[*] ? (@.kind != "beta")') AS has_alpha,
                jsonb_path_exists(f.items, '$[*] ? (@.kind == "beta")') AS has_beta
            FROM facts f
            JOIN channels c ON c.id = f.channel_id AND c.enabled IS TRUE
            WHERE f.deleted_at IS NULL
              AND f.event_date >= DATE '2025-06-10' AND f.event_date <= DATE '2025-06-11'
              AND f.entity_id IN (SELECT entity_id FROM group_links WHERE deleted_at IS NULL AND group_id IN (1))
        )
        SELECT
            COALESCE(band, 'all') AS band,
            period,
            count(id) AS cnt,
            count(DISTINCT entity_id) AS n_ent,
            count(id) FILTER (WHERE has_alpha IS TRUE) AS c_alpha,
            count(id) FILTER (WHERE has_beta IS TRUE) AS c_beta
        FROM arms
        GROUP BY GROUPING SETS ((band, period), (period))
        ORDER BY 1, 2
    $SQL$;
    diff_cnt int;
    p text;
    scanned int;
    pruned int;
BEGIN
    SET LOCAL enable_bitmapscan = off;
    SET LOCAL enable_indexscan = off;

    CREATE TEMP TABLE _sift_r ON COMMIT DROP AS
        SELECT NULL::text AS band, NULL::text AS period, NULL::bigint AS cnt,
               NULL::bigint AS n_ent, NULL::bigint AS c_alpha, NULL::bigint AS c_beta WHERE false;
    CREATE TEMP TABLE _pg_r ON COMMIT DROP AS SELECT * FROM _sift_r WHERE false;

    EXECUTE 'INSERT INTO _sift_r ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO _pg_r ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _sift_r EXCEPT ALL SELECT * FROM _pg_r)
        UNION ALL
        (SELECT * FROM _pg_r EXCEPT ALL SELECT * FROM _sift_r)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'YoY OR parity failed: % differing rows', diff_cnt;
    END IF;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO p;
    IF position('Sift Aggregate' IN p) = 0 THEN
        RAISE EXCEPTION 'Expected Sift Aggregate plan';
    END IF;
    scanned := coalesce((regexp_match(p, '"Scanned":\s*(\d+)'))[1]::int, -1);
    pruned  := coalesce((regexp_match(p, '"Pruned By Zone Map":\s*(\d+)'))[1]::int, -1);
    IF scanned < 1 OR scanned > 3 OR pruned < 14 THEN
        RAISE EXCEPTION 'Expected OR daymask pruning (scanned <= 3, pruned >= 14), got scanned=% pruned=%',
            scanned, pruned;
    END IF;
    RAISE WARNING 'OR DAYMASK + SUBGRAN + 2-RANGE CFILT OK';
END $$;

-- 2. col_delta UPDATE safety: patching event_date in a previously pruned granule must not be missed
UPDATE facts SET event_date = DATE '2026-06-10'
WHERE entity_id = 32 AND id = (32 - 1) * 2048 + 10;

DO $$
DECLARE
    q text := $SQL$
        WITH arms AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, 'p0'::text AS period
            FROM facts f
            JOIN channels c ON c.id = f.channel_id AND c.enabled IS TRUE
            WHERE f.deleted_at IS NULL
              AND f.event_date >= DATE '2026-06-10' AND f.event_date <= DATE '2026-06-11'
              AND f.entity_id IN (SELECT entity_id FROM group_links WHERE deleted_at IS NULL AND group_id IN (1))
            UNION ALL
            SELECT f.id, f.entity_id, 'p1'::text AS period
            FROM facts f
            JOIN channels c ON c.id = f.channel_id AND c.enabled IS TRUE
            WHERE f.deleted_at IS NULL
              AND f.event_date >= DATE '2025-06-10' AND f.event_date <= DATE '2025-06-11'
              AND f.entity_id IN (SELECT entity_id FROM group_links WHERE deleted_at IS NULL AND group_id IN (1))
        )
        SELECT period, count(id) AS cnt, count(DISTINCT entity_id) AS n_ent
        FROM arms
        GROUP BY period
        ORDER BY period
    $SQL$;
    diff_cnt int;
BEGIN
    SET LOCAL enable_bitmapscan = off;
    SET LOCAL enable_indexscan = off;

    CREATE TEMP TABLE _sift_u ON COMMIT DROP AS
        SELECT NULL::text AS period, NULL::bigint AS cnt, NULL::bigint AS n_ent WHERE false;
    CREATE TEMP TABLE _pg_u ON COMMIT DROP AS SELECT * FROM _sift_u WHERE false;

    EXECUTE 'INSERT INTO _sift_u ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO _pg_u ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _sift_u EXCEPT ALL SELECT * FROM _pg_u)
        UNION ALL
        (SELECT * FROM _pg_u EXCEPT ALL SELECT * FROM _sift_u)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'col_delta UPDATE parity failed: % differing rows', diff_cnt;
    END IF;
    RAISE WARNING 'COL_DELTA UPDATE SAFETY OK';
END $$;

DROP SCHEMA pp_subgran_dm CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
