-- Selective single-scope list-unnest two-level aggregate must blend the
-- computed stored preaggregate read cost into TWO_ARM_STORED pricing so it
-- beats the single-level stream when the stored arm reads fewer pages.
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
    kind text NOT NULL,
    region text NOT NULL
);
INSERT INTO ents
SELECT g, 't' || (g % 3), CASE WHEN g <= 10 THEN 'R1' ELSE 'R2' END
FROM generate_series(1, 1000) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TEMP TABLE maps (
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    scopes int[]
);
INSERT INTO maps (id, kind, k1, k2, out_k1, out_k2, scopes)
SELECT row_number() OVER (), 't' || k, 'a' || a, 'b' || b, 'ok1_' || a, 'ok2_' || b, '{}'::int[]
FROM generate_series(0, 2) k, generate_series(1, 3) a, generate_series(1, 3) b;
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TEMP TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);
INSERT INTO facts (id, entity_id, ts, deleted_at, doc)
SELECT
    g,
    ((g - 1) % 1000) + 1,
    date '2025-01-01' + ((g * 17) % 365),
    NULL,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'a' || ((g % 3) + 1), 'k2', 'b' || ((g % 3) + 1),
                               'tag', CASE g % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END,
                               'val', ((g % 10) + 1)::float8),
            jsonb_build_object('k1', 'a' || (((g + 1) % 3) + 1), 'k2', 'b' || (((g + 2) % 3) + 1),
                               'tag', CASE (g + 1) % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END,
                               'val', (((g + 3) % 10) + 1)::float8)
        )
    )
FROM generate_series(1, 40000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = granule
) WHERE deleted_at IS NULL;

ANALYZE ents, maps, facts;

CREATE FUNCTION pg_temp.check_selective_two_level(label text, ent_pred text)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    q text;
    plan_j jsonb;
    plan_txt text;
    has_two boolean;
    stored_arms int;
    diff_cnt int;
BEGIN
    q := format($q$
        WITH ents_sel AS MATERIALIZED (
            SELECT id, kind FROM ents WHERE %s
        ),
        base AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.doc, e.kind
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-02-01' AND f.ts <= DATE '2025-03-31'
        ),
        inner_agg AS (
            SELECT b.id, b.entity_id,
                   CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE m.out_k1 END AS out_k1,
                   CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k2 ELSE m.out_k2 END AS out_k2,
                   avg(it.val) AS val,
                   count(b.id) FILTER (WHERE it.tag = 'p') AS p_cnt,
                   count(b.id) AS n_cnt
            FROM base b
            JOIN LATERAL (
                SELECT k1, k2, tag, val
                FROM jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
                WHERE it.val IS NOT NULL
            ) it ON true
            LEFT JOIN LATERAL (
                SELECT out_k1, out_k2 FROM maps mp
                WHERE mp.kind = b.kind AND mp.k1 = it.k1 AND mp.k2 = it.k2
                  AND COALESCE(mp.scopes, '{}'::int[]) = '{}'::int[]
                  AND mp.out_k1 IS NOT NULL
                  AND NOT jsonb_exists(b.doc, 'mapped')
                LIMIT 1
            ) m ON true
            GROUP BY b.id, b.entity_id,
                     CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE m.out_k1 END,
                     CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k2 ELSE m.out_k2 END
        )
        SELECT a.out_k1 AS k1, a.out_k2 AS k2,
               round(avg(a.val)::numeric, 6) AS avg_v,
               sum(a.p_cnt)::bigint AS sum_p,
               sum(a.n_cnt)::bigint AS sum_n,
               count(DISTINCT a.id)::bigint AS n_facts
        FROM inner_agg a
        WHERE a.out_k1 IS NOT NULL
        GROUP BY a.out_k1, a.out_k2
        ORDER BY 1, 2 NULLS FIRST
    $q$, ent_pred);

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
SELECT pg_temp.check_selective_two_level('selective_single_scope_day', 'region = ''R1''');

DROP TABLE facts, maps, ents;
DROP EXTENSION pg_sift;
