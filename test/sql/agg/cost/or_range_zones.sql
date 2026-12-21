-- OR-of-AND range predicates over a sift_col index must be priced by their
-- zone-pruned granule share (the union of granules each OR arm keeps), not as
-- a full scan.
\set ON_ERROR_STOP on
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '128MB';
SET sift.explain_refusals = off;

DROP TABLE IF EXISTS or_range_facts CASCADE;

CREATE TABLE or_range_facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    dim1        int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    val         float8 NOT NULL,
    pad         text NOT NULL
);

INSERT INTO or_range_facts (id, entity_id, dim1, ts, deleted_at, val, pad)
SELECT
    g,
    1 + ((g - 1) % 500),
    1 + ((g - 1) % 10),
    DATE '2016-01-01' + (((g::bigint * 7919) % 3650)::int),
    NULL::timestamp,
    (g % 100)::float8 / 10.0,
    repeat('x', 200)
FROM generate_series(1, 200000) AS g; -- 200k rows populate enough granules for OR-of-AND zone pruning to drop most of the table

CREATE INDEX or_range_facts_ts_idx ON or_range_facts (ts);
SET client_min_messages = warning;
CREATE INDEX or_range_facts_col ON or_range_facts USING sift_col (id, entity_id, dim1, ts, deleted_at, val)
WITH (key_order = 'ts, entity_id');
RESET client_min_messages;

VACUUM ANALYZE or_range_facts;

DO $$
DECLARE
    q text := $q$
        SELECT dim1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
        FROM or_range_facts
        WHERE deleted_at IS NULL
          AND (
              (ts >= DATE '2025-01-10' AND ts <= DATE '2025-01-11')
           OR (ts >= DATE '2024-01-10' AND ts <= DATE '2024-01-11')
          )
        GROUP BY dim1
        ORDER BY dim1
    $q$;
    off_rows    jsonb;
    on_rows     jsonb;
    def_json    jsonb;
    def_sift    boolean;
    why_rec     record;
    pg_ver      int := current_setting('server_version_num')::int;
    frc_text    text;
    pruned_m    text[];
    considered  int;
    scanned     int;
    pruned      int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q) INTO off_rows;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q) INTO on_rows;

    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'Parity mismatch: off=% on=%', off_rows, on_rows;
    END IF;

    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO def_json;
    def_sift := position('Sift Aggregate' IN def_json::text) > 0;
    IF NOT def_sift THEN
        RAISE EXCEPTION 'Expected Sift Aggregate to be chosen for OR-of-AND range query';
    END IF;

    SELECT used, slug, scan_cost, normal_cost
    INTO why_rec
    FROM sift.explain_why(q)
    WHERE arm = 'single';

    IF NOT why_rec.used OR why_rec.scan_cost >= why_rec.normal_cost THEN
        RAISE EXCEPTION 'Expected arm=single used=t with scan_cost < normal_cost, got used=% slug=% scan_cost=% normal_cost=%',
            why_rec.used, why_rec.slug, why_rec.scan_cost, why_rec.normal_cost;
    END IF;

    IF pg_ver >= 180000 THEN
        SET LOCAL enable_bitmapscan = off;
        SET LOCAL enable_indexscan = off;
        SET LOCAL enable_indexonlyscan = off;
        EXECUTE 'CREATE OR REPLACE FUNCTION pg_temp.get_plan(s text) RETURNS SETOF text LANGUAGE plpgsql AS $f$ BEGIN RETURN QUERY EXECUTE ''EXPLAIN (ANALYZE, BUFFERS, SIFT) '' || s; END; $f$';
        SELECT string_agg(l, E'\n') INTO frc_text FROM pg_temp.get_plan(q) AS l;
        pruned_m := regexp_match(frc_text, 'Granules: ([0-9]+) considered, ([0-9]+) scanned, ([0-9]+) pruned by zone map');
        considered := pruned_m[1]::int;
        scanned := pruned_m[2]::int;
        pruned := pruned_m[3]::int;
        IF pruned * 100 / GREATEST(considered, 1) < 80 THEN
            RAISE EXCEPTION 'Expected >= 80%% zone-map pruning, got %/%', pruned, considered;
        END IF;
    END IF;
    RAISE NOTICE 'ok: parity, sift_chosen=t';
END;
$$;

DROP TABLE or_range_facts;
