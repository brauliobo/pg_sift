-- Selective single-scope three-arm list-unnest aggregate with an entity
-- semi-join where member entity_ids exceed max(ents.id). Asserts the
-- two-level plan uses a stored preaggregate arm and keeps exact parity
-- (including distinct entity and fact counts) vs sift disabled.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET sift.progress_notices = off;
SET sift.explain_refusals = on;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TEMP TABLE ents (
    id int PRIMARY KEY,
    name text NOT NULL,
    region text NOT NULL,
    kind text NOT NULL
);
INSERT INTO ents
SELECT g, 'e' || g, CASE WHEN g <= 200 THEN 'R1' ELSE 'R2' END, 'k' || (g % 3)
FROM generate_series(1, 1000) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TEMP TABLE members (
    scope_id int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamptz
);
INSERT INTO members (scope_id, entity_id, deleted_at)
SELECT 1, g * 5, NULL::timestamptz FROM generate_series(1, 40) g
UNION ALL SELECT 1, 1, NULL::timestamptz
UNION ALL SELECT 1, 200 + g * 4, NULL::timestamptz FROM generate_series(1, 200) g
UNION ALL SELECT 1, 1000 + g, NULL::timestamptz FROM generate_series(1, 5000) g;

CREATE TEMP TABLE dim_map (
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    sub_ids int[]
);
INSERT INTO dim_map (id, kind, k1, k2, out_k1, out_k2, sub_ids)
SELECT row_number() OVER (), 'k' || k, 'a' || a, 'b' || b, 'ok1_' || a, 'ok2_' || b, '{}'::int[]
FROM generate_series(0, 2) k, generate_series(1, 3) a, generate_series(1, 3) b;
CREATE INDEX dim_map_col ON dim_map USING sift_col (id) WITH (track_changes = id);

CREATE TEMP TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    src_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    list_doc jsonb NOT NULL
);
INSERT INTO facts (id, entity_id, src_id, ts, deleted_at, list_doc)
SELECT
    g,
    ((g - 1) % 1000) + 1,
    (g % 4) + 1,
    date '2025-01-01' + ((g * 17) % 365),
    NULL,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'a' || ((g % 3) + 1), 'k2', 'b' || ((g % 3) + 1),
                               'tag', CASE g % 3 WHEN 0 THEN 't1' WHEN 1 THEN 't2' ELSE 't3' END,
                               'val', ((g % 10) + 1)::float8),
            jsonb_build_object('k1', 'a' || (((g + 1) % 3) + 1), 'k2', 'b' || (((g + 2) % 3) + 1),
                               'tag', CASE (g + 1) % 3 WHEN 0 THEN 't1' WHEN 1 THEN 't2' ELSE 't3' END,
                               'val', (((g + 3) % 10) + 1)::float8)
        )
    )
FROM generate_series(1, 60000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, list_doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'list_doc.fixed astext, list_doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX members_active_idx ON members (entity_id, scope_id) WHERE deleted_at IS NULL;
CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'members(entity_id, scope_id) using members_active_idx',
    dims = 'src_id'
) WHERE deleted_at IS NULL;

CREATE INDEX by_day ON facts USING sift_preagg (entity_id, ts, src_id)
WITH (
    base = facts_col, unnest = 'list_doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | dim_map(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(sub_ids, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass list_doc.fixed',
    granularity = granule
) WHERE deleted_at IS NULL;

ANALYZE ents, members, dim_map, facts;

CREATE FUNCTION pg_temp.check_three_arm(label text)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    q text;
    plan_j jsonb;
    plan_txt text;
    has_two boolean;
    stored_arms int;
    diff_cnt int;
BEGIN
    q := $q$
        WITH ents_cte AS MATERIALIZED (
          SELECT ents.*, jsonb_build_object('id', ents.id, 'name', ents.name) AS perset, 'base' AS set
          FROM ents
          WHERE ents.id IN (SELECT entity_id FROM members WHERE members.deleted_at IS NULL AND scope_id IN (1))
            AND ents.region IN ('R1')
        ),
        periods AS (
          SELECT * FROM (VALUES
            ('current',   daterange('2025-02-01', '2025-03-03', '[]'), CAST('0 day' AS interval)),
            ('current-1', daterange('2025-01-01', '2025-01-31', '[]'), CAST('31 day' AS interval))
          ) AS p(period, range, interval)
        ),
        all_dates AS (SELECT period, CAST(NULL AS date) AS date, CAST(NULL AS jsonb) AS season FROM periods),
        facts_win AS NOT MATERIALIZED (
          SELECT facts.id, facts.entity_id, facts.src_id, facts.list_doc,
                 CAST('current' AS text) AS bucket_period, ents_cte.set, ents_cte.kind AS ent_kind,
                 CAST(NULL AS date) AS bucket_date, CAST(NULL AS jsonb) AS bucket_season, CAST(NULL AS jsonb) AS dimension
          FROM facts INNER JOIN ents_cte ON ents_cte.id = facts.entity_id
          WHERE facts.deleted_at IS NULL AND facts.ts >= '2025-02-01' AND facts.ts <= '2025-03-03'
          UNION ALL (
          SELECT facts.id, facts.entity_id, facts.src_id, facts.list_doc,
                 CAST('current-1' AS text), ents_cte.set, ents_cte.kind,
                 CAST(NULL AS date), CAST(NULL AS jsonb), CAST(NULL AS jsonb)
          FROM facts INNER JOIN ents_cte ON ents_cte.id = facts.entity_id
          WHERE facts.deleted_at IS NULL AND facts.ts >= '2025-01-01' AND facts.ts <= '2025-01-31')
        ),
        mapped_item_rows AS NOT MATERIALIZED (
          SELECT facts_win.id, facts_win.entity_id, facts_win.bucket_date, facts_win.bucket_period,
                 facts_win.bucket_season, facts_win.dimension,
                 mapped_items.k1, mapped_items.k2, mapped_items.tag, mapped_items.val
          FROM facts_win
          INNER JOIN LATERAL (
            SELECT (CASE WHEN jsonb_exists(list_doc, 'fixed') THEN items.raw_k1 ELSE raw_map.out_k1 END) AS k1,
                   (CASE WHEN jsonb_exists(list_doc, 'fixed') THEN items.raw_k2 ELSE raw_map.out_k2 END) AS k2,
                   items.tag, items.val
            FROM LATERAL (
              SELECT k1 AS raw_k1, k2 AS raw_k2, tag, val
              FROM jsonb_to_recordset(list_doc['items']) AS items(k1 text, k2 text, tag text, val float)
              WHERE items.val IS NOT NULL
            ) AS items
            LEFT JOIN LATERAL (
              SELECT out_k1, out_k2 FROM dim_map
              WHERE COALESCE(sub_ids, '{}'::integer[]) = '{}'::integer[] AND out_k1 IS NOT NULL
                AND dim_map.kind = facts_win.ent_kind AND dim_map.k1 = items.raw_k1 AND dim_map.k2 = items.raw_k2
                AND dim_map.out_k1 IS NOT NULL AND NOT jsonb_exists(list_doc, 'fixed')
              LIMIT 1
            ) AS raw_map ON true
          ) AS mapped_items ON true
        ),
        per_fact AS (
          SELECT * FROM (
            SELECT * FROM (
              SELECT t.id, t.entity_id, t.bucket_date, t.bucket_period, t.bucket_season, t.dimension,
                     t.k1, t.k2, avg(val) AS val,
                     count(t.id) FILTER (WHERE tag = 't1') AS t1_cnt,
                     count(t.id) FILTER (WHERE tag = 't2') AS t2_cnt,
                     count(t.id) FILTER (WHERE tag = 't3') AS t3_cnt,
                     count(t.id) AS item_cnt
              FROM mapped_item_rows t WHERE t.k1 IS NOT NULL
              GROUP BY t.id, t.entity_id, t.bucket_date, t.bucket_period, t.bucket_season, t.dimension, t.k1, t.k2
              UNION ALL (
              SELECT t.id, t.entity_id, t.bucket_date, t.bucket_period, t.bucket_season, t.dimension,
                     t.k1, CAST(NULL AS text), avg(val),
                     count(t.id) FILTER (WHERE tag = 't1'),
                     count(t.id) FILTER (WHERE tag = 't2'),
                     count(t.id) FILTER (WHERE tag = 't3'),
                     count(t.id)
              FROM mapped_item_rows t WHERE t.k1 IS NOT NULL
              GROUP BY t.id, t.entity_id, t.bucket_date, t.bucket_period, t.bucket_season, t.dimension, t.k1)
            ) u1
            UNION ALL (
            SELECT t.id, t.entity_id, t.bucket_date, t.bucket_period, t.bucket_season, t.dimension,
                   CAST(NULL AS text), CAST(NULL AS text), avg(val),
                   count(t.id) FILTER (WHERE tag = 't1'),
                   count(t.id) FILTER (WHERE tag = 't2'),
                   count(t.id) FILTER (WHERE tag = 't3'),
                   count(t.id)
            FROM mapped_item_rows t
            GROUP BY t.id, t.entity_id, t.bucket_date, t.bucket_period, t.bucket_season, t.dimension)
          ) u2
        )
        SELECT coalesce(agg.k1, 'overall') AS k1, agg.k2, all_dates.period,
               round(agg.val::numeric, 6) AS val,
               coalesce(agg.t1_cnt, 0) AS t1_cnt,
               coalesce(agg.t2_cnt, 0) AS t2_cnt,
               coalesce(agg.t3_cnt, 0) AS t3_cnt,
               coalesce(agg.item_cnt, 0) AS item_cnt,
               coalesce(agg.fact_cnt, 0) AS fact_cnt,
               coalesce(agg.ent_cnt, 0) AS ent_cnt
        FROM all_dates
        LEFT JOIN (
          SELECT coalesce(k1, 'overall') AS k1, k2, bucket_period AS period,
                 avg(val) AS val,
                 CAST(sum(t1_cnt) AS int) AS t1_cnt,
                 CAST(sum(t2_cnt) AS int) AS t2_cnt,
                 CAST(sum(t3_cnt) AS int) AS t3_cnt,
                 CAST(sum(item_cnt) AS int) AS item_cnt,
                 coalesce(count(distinct(id)), 0) AS fact_cnt,
                 count(distinct(entity_id)) AS ent_cnt
          FROM per_fact
          GROUP BY k1, k2, bucket_period
        ) agg ON all_dates.period = agg.period
        ORDER BY 1, 2 NULLS FIRST, 3
    $q$;

    EXECUTE format('CREATE TEMP TABLE pg_temp.res_on ON COMMIT DROP AS %s', q);
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE format('CREATE TEMP TABLE pg_temp.res_off ON COMMIT DROP AS %s', q);
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.res_on EXCEPT ALL SELECT * FROM pg_temp.res_off)
        UNION ALL
        (SELECT * FROM pg_temp.res_off EXCEPT ALL SELECT * FROM pg_temp.res_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION '[%] PARITY MISMATCH: % differing rows', label, diff_cnt;
    END IF;
    DROP TABLE pg_temp.res_on, pg_temp.res_off;

    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON, SIFT) ' || q INTO plan_j;
    ELSE
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO plan_j;
    END IF;
    plan_txt := plan_j::text;
    has_two := position('Sift Two-Level Aggregate' in plan_txt) > 0;
    stored_arms := COALESCE((SELECT (regexp_match(plan_txt, '"Stored Preaggregate Arms": ([0-9]+)'))[1]::int), 0);

    IF NOT has_two OR stored_arms < 1 THEN
        RAISE EXCEPTION '[%] expected two-level with stored arm: has_two=%, stored_arms=%',
            label, has_two, stored_arms;
    END IF;
    RAISE NOTICE '[%] ok: has_two=%, stored_arms=%', label, has_two, stored_arms;
END;
$$;

SET client_min_messages = notice;
SELECT pg_temp.check_three_arm('selective_three_arm_list_two_level');

DROP TABLE facts, dim_map, members, ents;
DROP EXTENSION pg_sift;
