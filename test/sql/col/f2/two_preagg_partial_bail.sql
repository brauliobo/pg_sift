-- Regression test: partial cohort bail in two-level stored preaggregate drops
-- uncovered granules of the surviving arm (src/agg/two/exec_cohort.c:286 checks
-- only sarms[0].needs_stream; src/col/f2/agg/two_preagg_shared_run.c:458,507-516
-- also keeps a stale lead UnRun* after sh.lead_idx switches).
--
-- Fails today (RED) on origin/6.0 (ee51f75cc5 / 6f10b66163) with default GUCs.

\set ON_ERROR_STOP on

DROP SCHEMA IF EXISTS two_preagg_partial_bail CASCADE;
CREATE SCHEMA two_preagg_partial_bail;
SET search_path = two_preagg_partial_bail, public;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL,
    region text NOT NULL,
    label text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE members (
    id serial PRIMARY KEY,
    scope_id int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX members_active_pairs
    ON members (scope_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE dim_map (
    id serial PRIMARY KEY,
    scope_ids int[],
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX dim_map_uq
    ON dim_map (COALESCE(scope_ids, '{}'::int[]), kind, k1, k2);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    attr_a int NOT NULL,
    attr_b text,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ents (id, kind, region, label)
SELECT g,
       CASE WHEN g % 2 = 0 THEN 't1' ELSE 't2' END,
       CASE WHEN g % 4 = 1 THEN 'R1' ELSE 'R2' END,
       'e_' || g
FROM generate_series(1, 320) g;

INSERT INTO members (scope_id, entity_id, deleted_at)
SELECT 1, g, NULL::timestamp FROM generate_series(1, 140) g
UNION ALL
SELECT 2 + (g % 8), g, NULL::timestamp FROM generate_series(141, 320) g;

-- Null out_k2 for k2='b1' triggers pair_disjoint_ecol gran_data_rejected on
-- the two detail arms (cohort[0], cohort[1]), while the rollup arm (cohort[2])
-- stays active on by_day.
INSERT INTO dim_map (scope_ids, kind, k1, k2, out_k1, out_k2)
SELECT '{}'::int[], k, 'a' || c, 'b' || s, 'm' || c,
       CASE WHEN s = 1 THEN NULL ELSE 'n' || s END
FROM (VALUES ('t1'), ('t2')) AS tk(k),
     generate_series(1, 5) c,
     generate_series(1, 3) s;

INSERT INTO facts (id, entity_id, attr_a, attr_b, ts, deleted_at, doc)
SELECT ((e - 1) * 120 + r)::bigint,
       e,
       1 + (r % 2),
       'x1',
       DATE '2026-07-15' + (r % 62),
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a' || (1 + (r % 5)), 'k2', 'b' || (1 + (r % 3)), 'tag', 'p', 'val', 9.0),
               jsonb_build_object('k1', 'a' || (1 + ((r + 1) % 5)), 'k2', 'b' || (1 + ((r + 1) % 3)), 'tag', 'q', 'val', 5.0)
           )
       )
FROM generate_series(1, 320) e,
     generate_series(1, 120) r;

CREATE INDEX ents_col ON ents USING sift_col (id, kind, region, label);
CREATE INDEX dim_map_col ON dim_map USING sift_col (id, scope_ids, kind, k1, k2, out_k1, out_k2);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, attr_a, attr_b, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = basic
);

CREATE INDEX by_day ON facts USING sift_preagg (entity_id, ts, attr_a, attr_b)
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | dim_map(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = granule
) WHERE (deleted_at IS NULL);

CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'members(entity_id, scope_id) using members_active_pairs'
) WHERE (deleted_at IS NULL);

-- Leave early routed granules (entities 1..60) clean so the rollup arm covers
-- them from by_day (any_covered = true), and dirty later routed granules
-- (entities 61..140) past live-subtract limits so they become uncovered
-- (any_uncovered = true, arms[2].needs_stream = true).
DELETE FROM facts WHERE entity_id BETWEEN 61 AND 140 AND id % 5 = 0;

ANALYZE ents, members, dim_map, facts;

BEGIN ISOLATION LEVEL REPEATABLE READ;

DO $$
DECLARE
    q text := $q$
        WITH ents_cte AS MATERIALIZED (
            SELECT e.*, jsonb_build_object('id', e.id, 'label', e.label) AS pset, 'base'::text AS set_name
            FROM ents e
            WHERE e.id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL AND scope_id IN (1))
              AND e.region IN ('R1')
        ),
        periods AS (
            SELECT * FROM (VALUES
                ('p1', daterange('2026-08-15', '2026-09-14', '[]'), INTERVAL '0 day'),
                ('p0', daterange('2026-07-15', '2026-08-14', '[]'), INTERVAL '31 day')
            ) AS p(period, rng, iv)
        ),
        all_dates AS (SELECT period, NULL::date AS dt FROM periods),
        base_facts AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.attr_a, f.doc, 'p1'::text AS bucket_period, e.kind AS ent_kind, NULL::date AS bucket_date
            FROM facts f INNER JOIN ents_cte e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= '2026-08-15' AND f.ts <= '2026-09-14'
            UNION ALL
            SELECT f.id, f.entity_id, f.attr_a, f.doc, 'p0'::text AS bucket_period, e.kind AS ent_kind, NULL::date AS bucket_date
            FROM facts f INNER JOIN ents_cte e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= '2026-07-15' AND f.ts <= '2026-08-14'
        ),
        mapped_items AS NOT MATERIALIZED (
            SELECT bf.id, bf.entity_id, bf.bucket_date, bf.bucket_period,
                   mi.out_k1, mi.out_k2, mi.tag, mi.val
            FROM base_facts bf
            INNER JOIN LATERAL (
                SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.raw_k1 ELSE rm.out_k1 END AS out_k1,
                       CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.raw_k2 ELSE rm.out_k2 END AS out_k2,
                       it.tag, it.val
                FROM LATERAL (
                    SELECT k1 AS raw_k1, k2 AS raw_k2, tag, val
                    FROM jsonb_to_recordset(bf.doc['items']) AS it(k1 text, k2 text, tag text, val float)
                    WHERE it.val IS NOT NULL
                ) AS it
                LEFT JOIN LATERAL (
                    SELECT out_k1, out_k2 FROM dim_map
                    WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[]
                      AND out_k1 IS NOT NULL
                      AND dim_map.kind = bf.ent_kind
                      AND dim_map.k1 = it.raw_k1
                      AND dim_map.k2 = it.raw_k2
                      AND NOT jsonb_exists(bf.doc, 'mapped')
                    LIMIT 1
                ) AS rm ON true
            ) AS mi ON true
        ),
        rolled AS (
            SELECT id, entity_id, bucket_date, bucket_period, out_k1, out_k2,
                   avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt,
                   count(id) FILTER (WHERE tag = 'q') AS q_cnt,
                   count(id) AS item_cnt
            FROM mapped_items
            WHERE out_k1 IS NOT NULL
            GROUP BY id, entity_id, bucket_date, bucket_period, out_k1, out_k2
            UNION ALL
            SELECT id, entity_id, bucket_date, bucket_period, out_k1, NULL::text AS out_k2,
                   avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt,
                   count(id) FILTER (WHERE tag = 'q') AS q_cnt,
                   count(id) AS item_cnt
            FROM mapped_items
            WHERE out_k1 IS NOT NULL
            GROUP BY id, entity_id, bucket_date, bucket_period, out_k1
            UNION ALL
            SELECT id, entity_id, bucket_date, bucket_period, NULL::text AS out_k1, NULL::text AS out_k2,
                   avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt,
                   count(id) FILTER (WHERE tag = 'q') AS q_cnt,
                   count(id) AS item_cnt
            FROM mapped_items
            GROUP BY id, entity_id, bucket_date, bucket_period
        )
        SELECT coalesce(out_k1, 'all') AS out_k1, out_k2, ad.period,
               round(avg(val)::numeric, 6) AS avg_val,
               sum(p_cnt) AS p_cnt,
               sum(q_cnt) AS q_cnt,
               sum(item_cnt) AS item_cnt,
               count(distinct id) AS fact_cnt,
               count(distinct entity_id) AS ent_cnt
        FROM all_dates ad LEFT JOIN rolled r ON ad.period = r.bucket_period
        GROUP BY out_k1, out_k2, ad.period
        ORDER BY 1, 2 NULLS FIRST, 3
    $q$;
    pj jsonb;
    agg_node jsonb;
    stored_arms int;
    streamed_arms int;
    preagg_grans int;
    kept_grans int;
    scope_route text;
    diff_cnt int;
    diff_sample text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;

    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO pj;
    SELECT n INTO agg_node
    FROM jsonb_path_query(pj, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') n
    LIMIT 1;

    IF agg_node IS NULL THEN
        RAISE EXCEPTION 'PLAN_MISS: Sift Two-Level Aggregate not chosen: %', pj;
    END IF;

    scope_route := agg_node ->> 'Scope Route';
    stored_arms := coalesce((agg_node ->> 'Stored Preaggregate Arms')::int, 0);
    streamed_arms := coalesce((agg_node ->> 'Streamed Arms')::int, 0);
    preagg_grans := coalesce((agg_node ->> 'Pre-Aggregated Granules')::int, 0);
    kept_grans := coalesce((agg_node ->> 'Scope Granules Kept')::int, 0);

    RAISE NOTICE 'PLAN: route=%, stored_arms=%, streamed_arms=%, preagg_grans=%/%',
        scope_route, stored_arms, streamed_arms, preagg_grans, kept_grans;

    IF scope_route IS DISTINCT FROM 'scope_a (_scope)' THEN
        RAISE EXCEPTION 'PLAN_SHAPE_MISS: expected scope_a (_scope), got route=%, stored=%, streamed=%, preagg=%/%',
            scope_route, stored_arms, streamed_arms, preagg_grans, kept_grans;
    END IF;

    EXECUTE 'CREATE TEMP TABLE got_on ON COMMIT DROP AS ' || q;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;

    EXECUTE 'CREATE TEMP TABLE got_off ON COMMIT DROP AS ' || q;

    WITH diffs AS (
        SELECT 'ON_ONLY' AS side, * FROM (TABLE got_on EXCEPT ALL TABLE got_off) a
        UNION ALL
        SELECT 'OFF_ONLY' AS side, * FROM (TABLE got_off EXCEPT ALL TABLE got_on) b
    )
    SELECT count(*), string_agg(to_jsonb(diffs)::text, E'\n' ORDER BY side, out_k1, out_k2 NULLS FIRST, period)
    INTO diff_cnt, diff_sample
    FROM diffs;

    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION E'PARITY_FAIL (% mismatched rows):\n%', diff_cnt, diff_sample;
    END IF;

    RAISE NOTICE 'PARITY_OK: 0 diffs';
END $$;

COMMIT;

DROP SCHEMA two_preagg_partial_bail CASCADE;
