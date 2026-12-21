\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';

DROP TABLE IF EXISTS maps, ents, facts CASCADE;

CREATE TABLE ents (
    id      int PRIMARY KEY,
    kind    text NOT NULL
);

CREATE TABLE maps (
    id          serial PRIMARY KEY,
    kind        text NOT NULL,
    raw_k1      text NOT NULL,
    raw_k2      text NOT NULL,
    out_k1      text NOT NULL,
    out_k2      text NOT NULL,
    scope_ids   int[]
);

CREATE TABLE facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    dim1        int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    val         float8 NOT NULL,
    doc         jsonb NOT NULL
);

INSERT INTO ents (id, kind)
SELECT e, 'k' || (e % 3)
FROM generate_series(1, 50) AS e;

INSERT INTO maps (kind, raw_k1, raw_k2, out_k1, out_k2, scope_ids)
SELECT 'k' || k, 'a' || a, 'b' || b, 'ok1_' || a, 'ok2_' || b, '{}'::int[]
FROM generate_series(0, 2) AS k,
     generate_series(1, 3) AS a,
     generate_series(1, 2) AS b;

INSERT INTO facts (id, entity_id, dim1, ts, deleted_at, val, doc)
SELECT
    g,
    1 + ((g - 1) % 50),
    1 + ((g - 1) % 4),
    DATE '2025-01-01' + ((g - 1) % 120),
    NULL::timestamp,
    5.0 + ((g * 7) % 50) / 10.0,
    jsonb_build_object(
        'm', jsonb_build_object('x1', 6.0 + (g % 4), 'x2', 7.0 + (g % 3)),
        'items', jsonb_build_array(
            jsonb_build_object(
                'k1', 'a' || (1 + (g % 3)),
                'k2', 'b' || (1 + (g % 2)),
                'tag', CASE WHEN g % 2 = 0 THEN 'p' ELSE 'q' END,
                'val', 5.0 + (g % 5)
            )
        )
    )
FROM generate_series(1, 10000) AS g;

CREATE INDEX ents_journal ON ents USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX maps_journal ON maps USING sift_col (id) WITH (track_changes = id);

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim1, ts, deleted_at, val, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.m.* float8, doc.items[].k1 text, doc.items[].k2 text, doc.items[].tag text, doc.items[].val float8',
    track_changes = id
);

-- Four unrelated list_lookup preaggs over doc.items
CREATE INDEX facts_list_pa1 ON facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, raw_k1=k1, raw_k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL',
    granularity = part
) WHERE deleted_at IS NULL;

CREATE INDEX facts_list_pa2 ON facts USING sift_preagg (entity_id, ts)
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, raw_k1=k1, raw_k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL',
    granularity = granule
) WHERE deleted_at IS NULL;

CREATE INDEX facts_list_pa3 ON facts USING sift_preagg (entity_id, dim1, date_trunc('month', ts::timestamp))
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, raw_k1=k1, raw_k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL',
    granularity = part
) WHERE deleted_at IS NULL;

CREATE INDEX facts_list_pa4 ON facts USING sift_preagg (entity_id, dim1, ts)
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, raw_k1=k1, raw_k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL',
    granularity = granule
) WHERE deleted_at IS NULL;

VACUUM ANALYZE ents, maps, facts;

CREATE OR REPLACE FUNCTION pg_temp.warm_plan_bufs(sql_text text, use_sift boolean)
RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    plan_json jsonb;
BEGIN
    IF use_sift THEN
        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
    ELSE
        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
    END IF;
    EXECUTE 'EXPLAIN (SUMMARY ON, BUFFERS, FORMAT JSON) ' || sql_text INTO plan_json;
    RETURN coalesce((plan_json->0->'Planning'->>'Shared Hit Blocks')::bigint, 0);
END;
$$;

DO $$
DECLARE
    q_plain text := $q$
        SELECT dim1, count(*) AS cnt, round(avg(val)::numeric, 6) AS avg_v
        FROM facts
        WHERE deleted_at IS NULL
          AND ts >= DATE '2025-01-01' AND ts < DATE '2025-02-01'
        GROUP BY 1
        ORDER BY 1
    $q$;
    q_map text := $q$
        SELECT r.key AS mk, count(*) AS cnt, round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
        FROM facts
        CROSS JOIN LATERAL jsonb_each(facts.doc -> 'm') AS r(key, value)
        WHERE facts.deleted_at IS NULL
          AND facts.ts >= DATE '2025-01-01' AND facts.ts < DATE '2025-02-01'
        GROUP BY 1
        ORDER BY 1
    $q$;
    q_lookup text := $q$
        SELECT m.out_k1, m.out_k2, count(*) AS cnt, round(avg((elem->>'val')::float8)::numeric, 6) AS avg_v
        FROM facts
        JOIN ents e ON e.id = facts.entity_id
        CROSS JOIN LATERAL jsonb_array_elements(facts.doc -> 'items') AS elem
        JOIN maps m ON m.kind = e.kind
                   AND m.raw_k1 = elem->>'k1'
                   AND m.raw_k2 = elem->>'k2'
                   AND COALESCE(m.scope_ids, '{}'::int[]) = '{}'::int[]
                   AND m.out_k1 IS NOT NULL
        WHERE facts.deleted_at IS NULL
          AND facts.ts >= DATE '2025-01-01' AND facts.ts < DATE '2025-02-01'
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    off_rows jsonb;
    on_rows  jsonb;
    b_p_off  bigint;
    b_p_on   bigint;
    b_m_off  bigint;
    b_m_on   bigint;
    plan_txt text;
BEGIN
    SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_plain) INTO off_rows;
    SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_plain) INTO on_rows;
    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'Parity mismatch on q_plain';
    END IF;

    SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_map) INTO off_rows;
    SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_map) INTO on_rows;
    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'Parity mismatch on q_map';
    END IF;

    SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_lookup) INTO off_rows;
    SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q_lookup) INTO on_rows;
    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'Parity mismatch on q_lookup';
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on;
        EXECUTE 'EXPLAIN (SIFT) ' || q_lookup INTO plan_txt;
        IF plan_txt IS NULL THEN
            RAISE EXCEPTION 'Expected non-null EXPLAIN (SIFT) output';
        END IF;
    END IF;

    -- Warm backend caches once
    PERFORM pg_temp.warm_plan_bufs(q_plain, false);
    PERFORM pg_temp.warm_plan_bufs(q_plain, true);
    PERFORM pg_temp.warm_plan_bufs(q_map, false);
    PERFORM pg_temp.warm_plan_bufs(q_map, true);

    -- Measure warm planning shared buffer hits
    b_p_off := pg_temp.warm_plan_bufs(q_plain, false);
    b_p_on  := pg_temp.warm_plan_bufs(q_plain, true);
    b_m_off := pg_temp.warm_plan_bufs(q_map, false);
    b_m_on  := pg_temp.warm_plan_bufs(q_map, true);

    IF (b_p_on - b_p_off) > 0 THEN
        RAISE EXCEPTION 'FAIL: plain non-unnest query added +% warm planning buffers (off=% on=%)',
            b_p_on - b_p_off, b_p_off, b_p_on;
    END IF;
    IF (b_m_on - b_m_off) > 0 THEN
        RAISE EXCEPTION 'FAIL: doc.m map-expansion query added +% warm planning buffers (off=% on=%)',
            b_m_on - b_m_off, b_m_off, b_m_on;
    END IF;
END;
$$;

DROP TABLE IF EXISTS maps, ents, facts CASCADE;
DROP EXTENSION pg_sift;
