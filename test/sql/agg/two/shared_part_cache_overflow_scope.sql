-- Multi-arm Sift Two-Level Aggregate with MATERIALIZED CTE, Scope Route
-- (Once per matching key and member), and bucket FILTER aggregates across
-- >= 17 unmerged sift_col partitions (overflowing TwoSharedScan.part_cache[16]):
--   1. Detaching borrowed shared SiftDerivedListPart pointers on part_cache
--      overflow must not double-free or UAF across repeated EXPLAIN ANALYZE
--      and SELECT to_jsonb(_q) executions.
--   2. Non-shared SVEC_STRVIEW dims past part_cache[16] must not cache
--      per-arm payload_cx string views in TwoSharedScan.dim_cache.
--   3. Paired arm bails on rejecting granules must recompute active arms and
--      lead_idx cleanly with 0 parity diffs against stock PostgreSQL.

DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET enable_mergejoin = off;
SET jit = off;
SET timezone = 'UTC';

CREATE SCHEMA two_shared_part_cache_overflow;
SET search_path = two_shared_part_cache_overflow, public;

CREATE TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity SELECT i, 'k' || (i % 3) FROM generate_series(1, 64) i;

CREATE TABLE dim_group_members (
    gid int NOT NULL,
    entity_id int NOT NULL,
    PRIMARY KEY (gid, entity_id)
);
INSERT INTO dim_group_members SELECT 1, i FROM generate_series(1, 40) i;

CREATE TABLE dim_rules (
    id int PRIMARY KEY,
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text
);
INSERT INTO dim_rules
SELECT row_number() OVER (), k, t, c, 'L_' || t, 'B_' || c
FROM unnest(ARRAY['k0', 'k1', 'k2']) k
CROSS JOIN unnest(ARRAY['t1', 't2', 't3', 't4']) t
CROSS JOIN unnest(ARRAY['c1', 'c2']) c;
CREATE UNIQUE INDEX dim_rules_key ON dim_rules (kind, tag, code);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    inactive timestamp,
    doc jsonb NOT NULL
);

CREATE INDEX entity_log ON dim_entity USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
    WITH (key_order = 'entity_id, event_date', time_slice = '1 week', preagg = 'off',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, val float8}');
CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
    WITH (base = 'facts_col', pairs = 'dim_group_members(entity_id, gid) using dim_group_members_pkey')
    WHERE inactive IS NULL;
CREATE INDEX facts_pair_preagg ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label, band', granularity = part,
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed')
    WHERE inactive IS NULL;

-- Create 20 weekly partitions (> TwoSharedScan.part_cache[16]) plus a 21st
-- partition with a NULL band row that forces a paired-arm granule rejection.
DO $$
DECLARE w int;
BEGIN
    FOR w IN 0..19 LOOP
        INSERT INTO facts
        SELECT (w * 200 + i)::bigint,
               1 + (i % 40),
               DATE '2025-01-01' + w * 7 + (i % 7),
               NULL,
               jsonb_build_object('items', jsonb_build_array(
                   jsonb_build_object('tag', 't' || (1 + (i % 4)), 'code', 'c' || (1 + (i % 2)), 'val', (4 + (i % 6))::float8),
                   jsonb_build_object('tag', 't' || (1 + ((i + 1) % 4)), 'code', 'c' || (1 + ((i + 1) % 2)), 'val', (5 + (i % 5))::float8)
               ))
        FROM generate_series(1, 200) i;
        PERFORM sift.maintain('facts_col');
        PERFORM sift.maintain('facts_scope');
        PERFORM sift.maintain('facts_pair_preagg');
    END LOOP;

    INSERT INTO facts VALUES
        (999001, 1, DATE '2025-05-25', NULL, '{"fixed":true, "items":[{"tag":"t1", "val":7.0}]}'::jsonb);
    PERFORM sift.maintain('facts_col');
    PERFORM sift.maintain('facts_scope');
    PERFORM sift.maintain('facts_pair_preagg');
END $$;
VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE FUNCTION pg_temp.check_panel(
    label text,
    lo date,
    hi date,
    OUT case_name text,
    OUT two_level_ok bool,
    OUT scope_route_ok bool,
    OUT preagg_over_16 bool,
    OUT to_jsonb_rows int,
    OUT parity_ok bool
) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH chosen AS MATERIALIZED (
            SELECT e.id, e.kind FROM dim_entity e
            WHERE e.id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ),
        active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p1'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE f.inactive IS NULL AND f.event_date >= %L::date AND f.event_date <= %L::date
        ),
        expanded AS NOT MATERIALIZED (
            SELECT a.id, a.entity_id, a.slot,
                   CASE WHEN jsonb_exists(a.doc, 'fixed') THEN it.tag ELSE r.label END AS label,
                   CASE WHEN jsonb_exists(a.doc, 'fixed') THEN it.code ELSE r.band END AS band,
                   it.val
            FROM active a
            CROSS JOIN LATERAL jsonb_to_recordset(a.doc['items']) AS it(tag text, code text, val float8)
            LEFT JOIN LATERAL (
                SELECT m.label, m.band FROM dim_rules m
                WHERE m.label IS NOT NULL AND m.kind = a.kind AND m.tag = it.tag AND m.code = it.code
                  AND NOT jsonb_exists(a.doc, 'fixed')
                LIMIT 1
            ) r ON true
            WHERE it.val IS NOT NULL
        ),
        cells AS (
            SELECT id, entity_id, slot, label, band, avg(val) AS v, count(id) AS n
            FROM expanded WHERE label IS NOT NULL AND band IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT id, entity_id, slot, label, NULL::text AS band, avg(val) AS v, count(id) AS n
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
        )
        SELECT slot, label, band, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn,
               count(DISTINCT id) AS nf,
               count(DISTINCT id) FILTER (WHERE v >= 8.0) AS hi,
               count(DISTINCT id) FILTER (WHERE v < 6.0) AS lo
        FROM cells
        GROUP BY 1, 2, 3
        ORDER BY 1, 2 NULLS LAST, 3 NULLS LAST
    $q$, lo, hi);
    p1 jsonb;
    p2 jsonb;
    sn jsonb;
    diffs bigint;
BEGIN
    case_name := label;
    -- Run EXPLAIN (ANALYZE, BUFFERS) twice, then SELECT to_jsonb(_q) in the same session.
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO p1;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO p2;
    sn := jsonb_path_query_first(p2, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    two_level_ok := sn IS NOT NULL;
    scope_route_ok := coalesce(sn->>'Scope Row Matching', '') = 'Once per matching key and member';
    preagg_over_16 := coalesce((sn->>'Pre-Aggregated Granules')::int, 0) > 32;

    EXECUTE 'CREATE TEMP TABLE _sift_j ON COMMIT DROP AS SELECT to_jsonb(_q) AS j FROM (' || q || ') _q';
    SELECT count(*) INTO to_jsonb_rows FROM _sift_j WHERE j IS NOT NULL;

    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _pg_j ON COMMIT DROP AS SELECT to_jsonb(_q) AS j FROM (' || q || ') _q';
    RESET sift.enable_agg;

    SELECT count(*) INTO diffs FROM (
        (TABLE _sift_j EXCEPT ALL TABLE _pg_j)
        UNION ALL
        (TABLE _pg_j EXCEPT ALL TABLE _sift_j)
    ) d;
    parity_ok := (diffs = 0);
    DROP TABLE _sift_j, _pg_j;
END $$;

SELECT * FROM pg_temp.check_panel('full_months_21_parts_with_reject', DATE '2025-01-01', DATE '2025-05-31');
SELECT * FROM pg_temp.check_panel('hybrid_window_21_parts_with_reject', DATE '2025-01-15', DATE '2025-05-28');

RESET search_path;
DROP SCHEMA two_shared_part_cache_overflow CASCADE;
