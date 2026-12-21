-- Selective multi-arm list_lookup cohorts must price stored granules and
-- metadata using the same leading-key selectivity model as the streamed side,
-- and compute the streamed share per candidate from its own time grain so
-- covered calendar-aligned and mid-month panels use stored preaggregate arms
-- instead of bailing the whole cohort to Streamed Arms.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET enable_nestloop = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL,
    region text NOT NULL
);
INSERT INTO ents
SELECT g, 't' || (g % 3), CASE WHEN g <= 10 THEN 'R1' ELSE 'R2' END
FROM generate_series(1, 1000) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind, region) WITH (track_changes = id);

CREATE TABLE maps (
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    scopes int[]
);
INSERT INTO maps (id, kind, k1, k2, out_k1, out_k2, scopes)
SELECT row_number() OVER (), 't' || k, 'raw_a' || a, 'raw_b' || b, 'ok1_' || a, 'ok2_' || b, '{}'::int[]
FROM generate_series(0, 2) k, generate_series(1, 4) a, generate_series(1, 3) b;
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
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
    date '2024-01-01' + ((g * 7) % 1080),
    NULL,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'raw_a' || ((g % 4) + 1), 'k2', 'raw_b' || ((g % 3) + 1),
                               'tag', CASE g % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END,
                               'val', ((g % 10) + 1)::float8),
            jsonb_build_object('k1', 'raw_a' || (((g + 1) % 4) + 1), 'k2', 'raw_b' || (((g + 1) % 3) + 1),
                               'tag', CASE (g + 1) % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END,
                               'val', (((g + 2) % 10) + 1)::float8)
        )
    )
FROM generate_series(1, 40000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX preagg_month ON facts USING sift_preagg (entity_id, date_trunc('month'::text, ts::timestamp without time zone))
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = part
) WHERE deleted_at IS NULL;

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = granule
) WHERE deleted_at IS NULL;

ANALYZE ents, maps, facts;

CREATE FUNCTION pg_temp.check_cohort(
    label text, multi_arm boolean, d1 text, d2 text, p1 text, p2 text
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    arms_sql text;
    q text;
    plan_j jsonb;
    plan_txt text;
    stored_arms int;
    streamed_arms int;
    preagg_grans int;
    interm_groups int;
    want_arms int := CASE WHEN multi_arm THEN 3 ELSE 1 END;
    diff_cnt int;
BEGIN
    IF multi_arm THEN
        arms_sql := $a$
            SELECT id, entity_id, period, out_k1, out_k2,
                   avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt,
                   count(id) AS n_cnt
            FROM mapped_rows WHERE out_k1 IS NOT NULL
            GROUP BY id, entity_id, period, out_k1, out_k2
            UNION ALL
            SELECT id, entity_id, period, out_k1, NULL::text AS out_k2,
                   avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt,
                   count(id) AS n_cnt
            FROM mapped_rows WHERE out_k1 IS NOT NULL
            GROUP BY id, entity_id, period, out_k1
            UNION ALL
            SELECT id, entity_id, period, NULL::text AS out_k1, NULL::text AS out_k2,
                   avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt,
                   count(id) AS n_cnt
            FROM mapped_rows
            GROUP BY id, entity_id, period
        $a$;
    ELSE
        arms_sql := $a$
            SELECT id, entity_id, period, out_k1, out_k2,
                   avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt,
                   count(id) AS n_cnt
            FROM mapped_rows WHERE out_k1 IS NOT NULL
            GROUP BY id, entity_id, period, out_k1, out_k2
        $a$;
    END IF;

    q := format($q$
        WITH ents_sel AS MATERIALIZED (
            SELECT id, kind FROM ents WHERE region = 'R1'
        ),
        periods(period) AS (VALUES ('cur'::text), ('prev'::text)),
        base AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.doc, e.kind, 'cur'::text AS period
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= %L::date AND f.ts <= %L::date
            UNION ALL
            SELECT f.id, f.entity_id, f.doc, e.kind, 'prev'::text AS period
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= %L::date AND f.ts <= %L::date
        ),
        mapped_rows AS NOT MATERIALIZED (
            SELECT b.id, b.entity_id, b.period, mo.out_k1, mo.out_k2, mo.tag, mo.val
            FROM base b
            JOIN LATERAL (
                SELECT
                    CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE rm.out_k1 END AS out_k1,
                    CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k2 ELSE rm.out_k2 END AS out_k2,
                    it.tag, it.val
                FROM LATERAL (
                    SELECT k1, k2, tag, val
                    FROM jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
                    WHERE it.val IS NOT NULL
                ) it
                LEFT JOIN LATERAL (
                    SELECT out_k1, out_k2
                    FROM maps
                    WHERE COALESCE(scopes, '{}'::int[]) = '{}'::int[]
                      AND out_k1 IS NOT NULL
                      AND maps.kind = b.kind AND maps.k1 = it.k1 AND maps.k2 = it.k2
                      AND NOT jsonb_exists(b.doc, 'mapped')
                    LIMIT 1
                ) rm ON true
            ) mo ON true
        ),
        inner_agg AS (%s)
        SELECT p.period, coalesce(a.out_k1, 'all') AS out_k1, a.out_k2,
               round(avg(a.val)::numeric, 6) AS avg_v,
               sum(a.p_cnt)::bigint AS sum_p,
               sum(a.n_cnt)::bigint AS sum_n,
               count(DISTINCT a.id)::bigint AS n_facts,
               count(DISTINCT a.entity_id)::bigint AS n_ents,
               count(DISTINCT a.id) FILTER (WHERE a.val >= 8.0)::bigint AS hi_facts,
               count(DISTINCT a.id) FILTER (WHERE a.val < 6.0)::bigint AS lo_facts
        FROM periods p
        LEFT JOIN inner_agg a ON a.period = p.period
        GROUP BY p.period, a.out_k1, a.out_k2
        ORDER BY 1, 2, 3 NULLS FIRST
    $q$, d1, d2, p1, p2, arms_sql);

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
        RETURN format('%s: PARITY MISMATCH %s', label, diff_cnt);
    END IF;
    DROP TABLE pg_temp.res_on, pg_temp.res_off;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan_j;
    plan_txt := plan_j::text;
    stored_arms := COALESCE((SELECT (regexp_match(plan_txt, '"Stored Preaggregate Arms": ([0-9]+)'))[1]::int), 0);
    streamed_arms := COALESCE((SELECT (regexp_match(plan_txt, '"Streamed Arms": ([0-9]+)'))[1]::int), 0);
    preagg_grans := COALESCE((SELECT (regexp_match(plan_txt, '"Pre-Aggregated Granules": ([0-9]+)'))[1]::int), 0);
    interm_groups := COALESCE((SELECT (regexp_match(plan_txt, '"Intermediate Groups": ([0-9]+)'))[1]::int), -1);

    IF stored_arms < want_arms OR streamed_arms <> 0 OR preagg_grans < 1 OR interm_groups <> 0 THEN
        RETURN format('%s: FAIL stored=%s streamed=%s grans>=1:%s interm=%s',
                      label, stored_arms, streamed_arms, (preagg_grans >= 1), interm_groups);
    END IF;
    RETURN format('%s: OK stored=%s streamed=%s grans>=1:%s interm=%s',
                  label, stored_arms, streamed_arms, (preagg_grans >= 1), interm_groups);
END;
$$;

SELECT pg_temp.check_cohort('arm1_cal', false, '2026-08-01', '2026-08-31', '2025-08-01', '2025-08-31');
SELECT pg_temp.check_cohort('arm3_cal', true,  '2026-08-01', '2026-08-31', '2025-08-01', '2025-08-31');
SELECT pg_temp.check_cohort('arm3_mid', true,  '2026-08-15', '2026-09-14', '2025-08-15', '2025-09-14');

DROP TABLE facts, maps, ents;
DROP EXTENSION pg_sift;
