-- Stored list_lookup preaggregate key provenance must descend through a
-- CustomScanState whose targetlist uses INDEX_VAR (e.g. Sift Scope Union
-- Semi-Probe) via custom_scan_tlist and its outer child.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL,
    label text NOT NULL
);
INSERT INTO ents
SELECT g, 't' || (g % 3), 'e' || g
FROM generate_series(1, 300) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE mem1 (
    id serial PRIMARY KEY,
    entity_id int NOT NULL,
    g_id int NOT NULL,
    deleted_at timestamptz
);
INSERT INTO mem1 (entity_id, g_id, deleted_at)
SELECT g, 10, NULL::timestamptz FROM generate_series(1, 40) g
UNION ALL
SELECT e, 100 + grp, NULL::timestamptz
FROM generate_series(1, 80) grp, generate_series(1, 300) e;
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (g_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX mem1_ent_grp_idx ON mem1 (entity_id, g_id) WHERE deleted_at IS NULL;

CREATE TABLE mem2 (
    id serial PRIMARY KEY,
    entity_id int,
    g_id int,
    s_id int NOT NULL,
    deleted_at timestamptz
);
INSERT INTO mem2 (entity_id, g_id, s_id, deleted_at)
SELECT NULL::int, 10, 100, NULL::timestamptz
UNION ALL
SELECT NULL::int, 100 + grp, 100, NULL::timestamptz FROM generate_series(1, 80) grp
UNION ALL
SELECT g, NULL::int, 200, NULL::timestamptz FROM generate_series(1, 10) g;
CREATE UNIQUE INDEX mem2_active_ent_s ON mem2 (s_id, entity_id) WHERE deleted_at IS NULL AND entity_id IS NOT NULL;
CREATE UNIQUE INDEX mem2_active_grp_s ON mem2 (s_id, g_id) WHERE deleted_at IS NULL AND g_id IS NOT NULL;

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
CREATE INDEX maps_lookup_idx ON maps (kind, k1, k2) WHERE COALESCE(scopes, '{}'::int[]) = '{}'::int[] AND out_k1 IS NOT NULL;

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
    ((g - 1) % 300) + 1,
    date '2026-01-01' + ((g * 3) % 180),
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
FROM generate_series(1, 24000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX scope_b ON facts USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'mem2(entity_id, s_id) using mem2_active_ent_s | mem2(g_id, s_id) using mem2_active_grp_s via mem1(g_id, entity_id) using mem1_active_pairs'
) WHERE deleted_at IS NULL;

CREATE INDEX preagg_month ON facts USING sift_preagg (entity_id, date_trunc('month'::text, ts::timestamp without time zone))
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = part
) WHERE deleted_at IS NULL;

ANALYZE ents, mem1, mem2, maps, facts;

CREATE FUNCTION pg_temp.check_case(label text, use_dual_scope boolean)
RETURNS TABLE(case_label text, has_usp boolean, stored_arms int, preagg_grans_pos boolean, interm_groups int, diff_cnt int)
LANGUAGE plpgsql AS $$
DECLARE
    cte_filter text;
    q text;
    plan_j jsonb;
    plan_txt text;
    v_stored int;
    v_grans int;
    v_interm int;
    v_usp boolean;
    v_diff int;
BEGIN
    IF use_dual_scope THEN
        cte_filter := $f$
            ents.id IN (
                SELECT m2.entity_id FROM mem2 m2
                WHERE m2.deleted_at IS NULL AND m2.s_id = 100 AND m2.entity_id IS NOT NULL
                UNION
                SELECT m1.entity_id FROM mem2 m2
                JOIN mem1 m1 ON m1.g_id = m2.g_id AND m1.deleted_at IS NULL
                WHERE m2.deleted_at IS NULL AND m2.s_id = 100
            )
            AND ents.id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 10)
        $f$;
    ELSE
        cte_filter := $f$
            ents.id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 10)
        $f$;
    END IF;

    q := format($q$
        WITH ents_sel AS MATERIALIZED (
            SELECT ents.id, ents.kind, jsonb_build_object('id', ents.id, 'label', ents.label) AS meta
            FROM ents
            WHERE %s
        ),
        base AS (
            SELECT f.id, f.entity_id, f.doc, e.kind, 'cur'::text AS period
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= '2026-03-01'::date AND f.ts <= '2026-03-31'::date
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
                      AND maps.kind = b.kind
                      AND maps.k1 = it.k1
                      AND maps.k2 = it.k2
                      AND NOT jsonb_exists(b.doc, 'mapped')
                    LIMIT 1
                ) rm ON true
            ) mo ON true
        ),
        inner_agg AS (
            SELECT id, entity_id, period, out_k1, out_k2,
                   avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt,
                   count(id) AS n_cnt
            FROM mapped_rows
            WHERE out_k1 IS NOT NULL
            GROUP BY id, entity_id, period, out_k1, out_k2
        )
        SELECT period, out_k1, out_k2,
               round(avg(val)::numeric, 6) AS avg_v,
               sum(p_cnt)::bigint AS sum_p,
               sum(n_cnt)::bigint AS sum_n,
               count(DISTINCT id)::bigint AS n_facts,
               count(DISTINCT entity_id)::bigint AS n_ents
        FROM inner_agg
        GROUP BY period, out_k1, out_k2
        ORDER BY 1, 2, 3
    $q$, cte_filter);

    EXECUTE format('CREATE TEMP TABLE pg_temp.res_on ON COMMIT DROP AS %s', q);
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE format('CREATE TEMP TABLE pg_temp.res_off ON COMMIT DROP AS %s', q);
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO v_diff FROM (
        (SELECT * FROM pg_temp.res_on EXCEPT ALL SELECT * FROM pg_temp.res_off)
        UNION ALL
        (SELECT * FROM pg_temp.res_off EXCEPT ALL SELECT * FROM pg_temp.res_on)
    ) d;
    DROP TABLE pg_temp.res_on, pg_temp.res_off;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan_j;
    plan_txt := plan_j::text;
    v_usp := plan_txt LIKE '%Sift Scope Union Semi-Probe%';
    v_stored := COALESCE((SELECT (regexp_match(plan_txt, '"Stored Preaggregate Arms": ([0-9]+)'))[1]::int), 0);
    v_grans := COALESCE((SELECT (regexp_match(plan_txt, '"Pre-Aggregated Granules": ([0-9]+)'))[1]::int), 0);
    v_interm := COALESCE((SELECT (regexp_match(plan_txt, '"Intermediate Groups": ([0-9]+)'))[1]::int), -1);

    RETURN QUERY SELECT label, v_usp, v_stored, v_grans >= 1, v_interm, v_diff;
END;
$$;

SELECT * FROM pg_temp.check_case('control_single_scope', false);
SELECT * FROM pg_temp.check_case('dual_scope_union_semi_probe', true);

DROP TABLE facts, maps, mem2, mem1, ents;
DROP EXTENSION pg_sift;
