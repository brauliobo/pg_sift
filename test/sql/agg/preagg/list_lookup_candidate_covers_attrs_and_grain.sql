-- Verify list_lookup preagg candidate selection checks both fact grouping
-- columns (SAGG_SRC_ATTR) and calendar-month alignment against the query window.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE SCHEMA list_lookup_cover_attrs_and_grain;
SET search_path = list_lookup_cover_attrs_and_grain, public;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL,
    region text NOT NULL
);
INSERT INTO ents
SELECT g, 't' || (g % 3), CASE WHEN g <= 10 THEN 'R1' ELSE 'R2' END
FROM generate_series(1, 500) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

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
SELECT row_number() OVER (), 't' || k, 'a' || a, 'b' || b, 'ok1_' || a, 'ok2_' || b, '{}'::int[]
FROM generate_series(0, 2) k, generate_series(1, 3) a, generate_series(1, 3) b;
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    dim_a int NOT NULL,
    dim_b text,
    dim_c text,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);
INSERT INTO facts (id, entity_id, dim_a, dim_b, dim_c, ts, deleted_at, doc)
SELECT
    g,
    ((g - 1) % 500) + 1,
    ((g - 1) % 5) + 1,
    CASE g % 4 WHEN 0 THEN 'b0' WHEN 1 THEN 'b1' WHEN 2 THEN 'b2' ELSE NULL END,
    'c' || (g % 3),
    date '2024-01-01' + ((g * 11) % 1000),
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
FROM generate_series(1, 30000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_a, dim_b, dim_c, ts, deleted_at, doc)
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

CREATE INDEX preagg_day_ab ON facts USING sift_preagg (entity_id, ts, dim_a, dim_b)
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = granule
) WHERE deleted_at IS NULL;

ANALYZE ents, maps, facts;

CREATE FUNCTION pg_temp.check_fact_dim(
    label text, ent_pred text, dim_expr text,
    expect_stored boolean, forbid_winner_month boolean, expect_refused_idx text
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q text;
    plan_j jsonb;
    plan_txt text;
    stored_arms int;
    preagg_grans int;
    interm_groups int;
    bad_month_win boolean;
    has_shape_refusal boolean;
    diff_cnt int;
BEGIN
    q := format($q$
        WITH ents_sel AS MATERIALIZED (
            SELECT id, kind FROM ents WHERE %s
        ),
        periods AS (SELECT * FROM (VALUES ('cur'), ('prev')) AS p(period)),
        base AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.doc, e.kind, 'cur'::text AS bp, %s AS dimension
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2026-08-15' AND f.ts <= DATE '2026-09-14'
            UNION ALL
            SELECT f.id, f.entity_id, f.doc, e.kind, 'prev'::text AS bp, %s AS dimension
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2026-07-15' AND f.ts <= DATE '2026-08-14'
        ),
        mapped_rows AS NOT MATERIALIZED (
            SELECT b.id, b.entity_id, b.bp, b.dimension, mo.out_k1, mo.out_k2, mo.tag, mo.val
            FROM base b
            JOIN LATERAL (
                SELECT CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE rm.out_k1 END AS out_k1,
                       CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k2 ELSE rm.out_k2 END AS out_k2,
                       it.tag, it.val
                FROM LATERAL (
                    SELECT k1, k2, tag, val
                    FROM jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
                    WHERE it.val IS NOT NULL
                ) it
                LEFT JOIN LATERAL (
                    SELECT out_k1, out_k2 FROM maps
                    WHERE COALESCE(scopes, '{}'::int[]) = '{}'::int[]
                      AND out_k1 IS NOT NULL
                      AND maps.kind = b.kind AND maps.k1 = it.k1 AND maps.k2 = it.k2
                      AND NOT jsonb_exists(b.doc, 'mapped')
                    LIMIT 1
                ) rm ON true
            ) mo ON true
        ),
        arms AS (
            SELECT id, entity_id, bp, dimension, out_k1, out_k2,
                   avg(val) AS val, count(id) FILTER (WHERE tag = 'p') AS pc, count(id) AS nc
            FROM mapped_rows WHERE out_k1 IS NOT NULL AND out_k2 IS NOT NULL
            GROUP BY id, entity_id, bp, dimension, out_k1, out_k2
            UNION ALL
            SELECT id, entity_id, bp, dimension, out_k1, NULL::text AS out_k2,
                   avg(val) AS val, count(id) FILTER (WHERE tag = 'p') AS pc, count(id) AS nc
            FROM mapped_rows WHERE out_k1 IS NOT NULL
            GROUP BY id, entity_id, bp, dimension, out_k1
            UNION ALL
            SELECT id, entity_id, bp, dimension, NULL::text AS out_k1, NULL::text AS out_k2,
                   avg(val) AS val, count(id) FILTER (WHERE tag = 'p') AS pc, count(id) AS nc
            FROM mapped_rows
            GROUP BY id, entity_id, bp, dimension
        )
        SELECT coalesce(a.out_k1, 'all') AS k1, a.out_k2 AS k2, p.period, a.dimension,
               round(avg(a.val)::numeric, 6) AS avg_v,
               sum(a.pc)::bigint AS sum_p,
               sum(a.nc)::bigint AS sum_n,
               count(DISTINCT a.id)::bigint AS n_facts,
               count(DISTINCT a.entity_id)::bigint AS n_ents
        FROM periods p LEFT JOIN arms a ON p.period = a.bp
        GROUP BY a.out_k1, a.out_k2, p.period, a.dimension
        ORDER BY 1, 2 NULLS FIRST, 3, 4 NULLS FIRST
    $q$, ent_pred, dim_expr, dim_expr);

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

    PERFORM set_config('sift.explain_refusals', 'on', true);
    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT, FORMAT JSON) ' || q INTO plan_j;
    ELSE
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan_j;
    END IF;
    plan_txt := plan_j::text;
    stored_arms := COALESCE((SELECT (regexp_match(plan_txt, '"Stored Preaggregate Arms": ([0-9]+)'))[1]::int), 0);
    preagg_grans := COALESCE((SELECT (regexp_match(plan_txt, '"Pre-Aggregated Granules": ([0-9]+)'))[1]::int), 0);
    interm_groups := COALESCE((SELECT (regexp_match(plan_txt, '"Intermediate Groups": ([0-9]+)'))[1]::int), -1);
    bad_month_win := position('winner=preagg_month' in plan_txt) > 0;
    has_shape_refusal := expect_refused_idx IS NULL OR jsonb_path_exists(
        plan_j,
        format('$[*]."Sift Refusals"[*] ? (@."Slug" == "derived_shape" && @."Candidate Index" == %s)', to_json(expect_refused_idx))::jsonpath
    );

    IF forbid_winner_month AND bad_month_win THEN
        RAISE EXCEPTION '[%] non-covering preagg_month won choose_preagg', label;
    END IF;
    IF NOT has_shape_refusal THEN
        RAISE EXCEPTION '[%] missing derived_shape refusal for %', label, expect_refused_idx;
    END IF;
    IF expect_stored AND (stored_arms <> 3 OR preagg_grans < 1 OR interm_groups <> 0) THEN
        RAISE EXCEPTION '[%] missed stored preagg: stored_arms=%, preagg_grans=%, interm_groups=%',
            label, stored_arms, preagg_grans, interm_groups;
    END IF;
    RETURN format('%s: parity=ok stored_arms=%s bad_month_win=%s shape_refusal=%s',
        label, stored_arms, bad_month_win, has_shape_refusal);
END;
$$;

SELECT pg_temp.check_fact_dim(
    'unstored_fact_dim_c', 'id <= 300',
    'CASE WHEN f.dim_c IS NOT NULL THEN jsonb_build_object(''c'', f.dim_c) ELSE NULL END',
    false, true, 'preagg_month'
);
SELECT pg_temp.check_fact_dim(
    'mid_month_plain', 'id <= 300',
    'NULL::jsonb',
    true, true, NULL
);
SELECT pg_temp.check_fact_dim(
    'fact_dim_a_mid', 'id <= 300',
    'CASE WHEN f.dim_a IS NOT NULL THEN jsonb_build_object(''id'', f.dim_a, ''t'', ''a'') ELSE NULL END',
    true, true, 'preagg_month'
);
SELECT pg_temp.check_fact_dim(
    'fact_dim_b_mid_selective', 'region = ''R1''',
    'CASE WHEN f.dim_b IS NOT NULL THEN jsonb_build_object(''b'', f.dim_b) ELSE NULL END',
    false, true, 'preagg_day'
);

DROP SCHEMA list_lookup_cover_attrs_and_grain CASCADE;
