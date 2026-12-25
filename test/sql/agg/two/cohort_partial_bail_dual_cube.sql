-- 3-arm two-level list-lookup cohort with both part-grain (by_month) and
-- granule-grain (by_day) cubes, element_enum, per_fact, buckets, filtered
-- counts, and dual scopes across calendar-month, rolling-31d, and rolling-62d
-- windows under post-build churn. When detail arms bail in the shared cohort
-- scan, surviving arm(s) must keep deferred boundary streaming active instead
-- of disabling it and falling back to raw unnest or bailing the entire cohort.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA cohort_dual_cube;
SET search_path = cohort_dual_cube, public;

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

CREATE TABLE members_b (
    id serial PRIMARY KEY,
    scope_id int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX members_b_active_pairs
    ON members_b (scope_id, entity_id) WHERE deleted_at IS NULL;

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

INSERT INTO members_b (scope_id, entity_id, deleted_at)
SELECT 10, g, NULL::timestamp FROM generate_series(1, 140) g
UNION ALL
SELECT 11 + (g % 8), g, NULL::timestamp FROM generate_series(141, 320) g;

INSERT INTO dim_map (scope_ids, kind, k1, k2, out_k1, out_k2)
SELECT '{}'::int[], k, 'a' || c, 'b' || s, 'm' || c, 'n' || s
FROM (VALUES ('t1'), ('t2')) AS tk(k),
     generate_series(1, 5) c,
     generate_series(1, 3) s;

-- 320 entities * 180 rows = 57,600 rows across May..Sep 2026 (15 granules).
INSERT INTO facts (id, entity_id, attr_a, attr_b, ts, deleted_at, doc)
SELECT ((e - 1) * 180 + r)::bigint,
       e,
       1 + (r % 2),
       'x1',
       DATE '2026-05-01' + (r % 153),
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a' || (1 + (r % 5)), 'k2', 'b' || (1 + (r % 3)), 'tag', 'p', 'val', 9.0),
               jsonb_build_object('k1', 'a' || (1 + ((r + 1) % 5)), 'k2', 'b' || (1 + ((r + 1) % 3)), 'tag', 'q', 'val', 5.0)
           )
       )
FROM generate_series(1, 320) e,
     generate_series(1, 180) r;

CREATE INDEX ents_col ON ents USING sift_col (id, kind, region, label);
CREATE INDEX dim_map_col ON dim_map USING sift_col (id, scope_ids, kind, k1, k2, out_k1, out_k2);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, attr_a, attr_b, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = off
);

CREATE INDEX by_month ON facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | dim_map(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = part
) WHERE (deleted_at IS NULL);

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

CREATE INDEX scope_b ON facts USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'members_b(entity_id, scope_id) using members_b_active_pairs'
) WHERE (deleted_at IS NULL);

CREATE TEMP TABLE check_results (
    win text PRIMARY KEY,
    stored_ok bool NOT NULL,
    streamed_ok bool NOT NULL,
    preagg_grans_ok bool NOT NULL,
    no_fallback bool NOT NULL,
    parity_ok bool NOT NULL
);

CREATE PROCEDURE pg_temp.run_win(wname text, s1 text, e1 text, s0 text, e0 text) LANGUAGE plpgsql AS $$
DECLARE
    q text;
    pj jsonb;
    n jsonb;
    stored_arms int;
    streamed_arms int;
    preagg_grans int;
    fb text;
    diff_cnt int;
BEGIN
    q := format($q$
        WITH ents_cte AS MATERIALIZED (
            SELECT e.*, 'base'::text AS set_name
            FROM ents e
            WHERE e.id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL AND scope_id IN (1))
              AND e.id IN (SELECT entity_id FROM members_b WHERE deleted_at IS NULL AND scope_id IN (10))
              AND e.region IN ('R1')
        ),
        periods AS (
            SELECT * FROM (VALUES
                ('p1', daterange(%L, %L, '[]')),
                ('p0', daterange(%L, %L, '[]'))
            ) AS p(period, rng)
        ),
        all_dates AS (SELECT period, NULL::date AS dt FROM periods),
        base_facts AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.attr_a, f.doc, 'p1'::text AS bucket_period, e.kind AS ent_kind, NULL::date AS bucket_date
            FROM facts f INNER JOIN ents_cte e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= %L AND f.ts <= %L
            UNION ALL
            SELECT f.id, f.entity_id, f.attr_a, f.doc, 'p0'::text AS bucket_period, e.kind AS ent_kind, NULL::date AS bucket_date
            FROM facts f INNER JOIN ents_cte e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= %L AND f.ts <= %L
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
               count(distinct entity_id) AS ent_cnt,
               count(distinct id) FILTER (WHERE val >= 8) AS hi,
               count(distinct id) FILTER (WHERE val < 6) AS lo
        FROM all_dates ad LEFT JOIN rolled r ON ad.period = r.bucket_period
        GROUP BY out_k1, out_k2, ad.period
        ORDER BY 1, 2 NULLS FIRST, 3
    $q$, s1, e1, s0, e0, s1, e1, s0, e0);

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO pj;
    SELECT x INTO n
    FROM jsonb_path_query(pj, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') x
    LIMIT 1;
    IF n IS NULL THEN
        RAISE EXCEPTION 'Expected Sift Two-Level Aggregate for %', wname;
    END IF;
    stored_arms := coalesce((n->>'Stored Preaggregate Arms')::int, 0);
    streamed_arms := coalesce((n->>'Streamed Arms')::int, 0);
    preagg_grans := coalesce((n->>'Pre-Aggregated Granules')::int, 0);
    fb := n->>'Fallback Reason';

    EXECUTE 'CREATE TEMP TABLE got_on ON COMMIT DROP AS ' || q;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE got_off ON COMMIT DROP AS ' || q;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE got_on EXCEPT ALL TABLE got_off)
        UNION ALL
        (TABLE got_off EXCEPT ALL TABLE got_on)
    ) d;

    DROP TABLE got_on, got_off;

    INSERT INTO check_results VALUES (
        wname,
        stored_arms >= 1,
        streamed_arms < 3,
        preagg_grans > 0,
        fb IS NULL,
        diff_cnt = 0
    );
END $$;

-- Post-build churn: delete rows and maintain base + scopes + cubes.
DELETE FROM facts WHERE entity_id BETWEEN 1 AND 25 AND id % 10 = 0;
SELECT sift.maintain('facts_col') IS NOT NULL AS col_maint,
       sift.maintain('scope_a') IS NOT NULL AS scope_a_maint,
       sift.maintain('scope_b') IS NOT NULL AS scope_b_maint,
       sift.maintain('by_month') IS NOT NULL AS month_maint,
       sift.maintain('by_day') IS NOT NULL AS day_maint;
ANALYZE ents, members, members_b, dim_map, facts;

CALL pg_temp.run_win('cal_month', '2026-09-01', '2026-09-30', '2026-08-01', '2026-08-31');

-- Additional unmaintained churn in the first routed granule: surviving arm
-- keeps deferred boundary streaming active on rolling windows.
DELETE FROM facts WHERE entity_id BETWEEN 1 AND 25 AND id % 5 = 1;
ANALYZE facts;

CALL pg_temp.run_win('rolling_31d', '2026-08-31', '2026-09-30', '2026-07-31', '2026-08-30');
CALL pg_temp.run_win('rolling_62d', '2026-07-31', '2026-09-30', '2026-05-30', '2026-07-30');

SELECT win, stored_ok, streamed_ok, preagg_grans_ok, no_fallback, parity_ok
FROM check_results
ORDER BY win;

DROP PROCEDURE pg_temp.run_win(text, text, text, text, text);
DROP TABLE check_results;
DROP SCHEMA cohort_dual_cube CASCADE;
RESET search_path;
