-- Overall rollup over a list-lookup sift_preagg without joining the lookup
-- relation uses the lookup-independent per_fact cube instead of refusing
-- with [derived_shape]. A query that groups by a lookup element key without
-- joining stays refused.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO ents SELECT g, 't' || (g % 3) FROM generate_series(1, 200) g;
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
SELECT row_number() OVER (), 't' || k, 'raw_a' || a, 'raw_b' || b, 'ok1_' || a, 'ok2_' || b, '{}'::int[]
FROM generate_series(0, 2) k, generate_series(1, 3) a, generate_series(1, 3) b;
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
    ((g - 1) % 200) + 1,
    date '2026-01-01' + ((g * 3) % 180),
    NULL,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'raw_a' || ((g % 3) + 1), 'k2', 'raw_b' || ((g % 3) + 1),
                               'tag', CASE g % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END,
                               'val', ((g % 10) + 1)::float8),
            jsonb_build_object('k1', 'raw_a' || (((g + 1) % 3) + 1), 'k2', 'raw_b' || (((g + 1) % 3) + 1),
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

CREATE FUNCTION pg_temp.check_overall(label text, include_dead_lookup boolean, d1 text, d2 text, expect_stored boolean DEFAULT true) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q text;
    plan_j jsonb;
    plan_txt text;
    stored_arms int;
    preagg_grans int;
    interm_groups int;
    diff_cnt int;
BEGIN
    IF include_dead_lookup THEN
        q := format($q$
            WITH ents_sel AS MATERIALIZED (
                SELECT id, kind FROM ents WHERE id <= 40
            ),
            base AS (
                SELECT f.id, f.entity_id, f.doc, e.kind, 'cur'::text AS period
                FROM facts f JOIN ents_sel e ON e.id = f.entity_id
                WHERE f.deleted_at IS NULL AND f.ts >= %L::date AND f.ts <= %L::date
            ),
            mapped_rows AS NOT MATERIALIZED (
                SELECT b.id, b.entity_id, b.period, mo.tag, mo.val
                FROM base b
                JOIN LATERAL (
                    SELECT it.tag, it.val,
                           CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE rm.out_k1 END AS out_k1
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
            inner_agg AS (
                SELECT id, entity_id, period,
                       avg(val) AS val,
                       count(id) FILTER (WHERE tag = 'p') AS p_cnt,
                       count(id) FILTER (WHERE tag = 'q') AS q_cnt,
                       count(id) FILTER (WHERE tag = 'r') AS r_cnt,
                       count(id) AS n_cnt
                FROM mapped_rows
                GROUP BY id, entity_id, period
            )
            SELECT period,
                   round(avg(val)::numeric, 6) AS avg_v,
                   sum(p_cnt)::bigint AS sum_p,
                   sum(q_cnt)::bigint AS sum_q,
                   sum(r_cnt)::bigint AS sum_r,
                   sum(n_cnt)::bigint AS sum_n,
                   count(DISTINCT id)::bigint AS n_facts,
                   count(DISTINCT entity_id)::bigint AS n_ents,
                   count(DISTINCT id) FILTER (WHERE val >= 8.0)::bigint AS hi_facts,
                   count(DISTINCT id) FILTER (WHERE val < 6.0)::bigint AS lo_facts
            FROM inner_agg
            GROUP BY period
            ORDER BY 1
        $q$, d1, d2);
    ELSE
        q := format($q$
            WITH ents_sel AS MATERIALIZED (
                SELECT id FROM ents WHERE id <= 40
            ),
            base AS (
                SELECT f.id, f.entity_id, f.doc, 'cur'::text AS period
                FROM facts f JOIN ents_sel e ON e.id = f.entity_id
                WHERE f.deleted_at IS NULL AND f.ts >= %L::date AND f.ts <= %L::date
            ),
            inner_agg AS (
                SELECT b.id, b.entity_id, b.period,
                       avg(it.val) AS val,
                       count(b.id) FILTER (WHERE it.tag = 'p') AS p_cnt,
                       count(b.id) FILTER (WHERE it.tag = 'q') AS q_cnt,
                       count(b.id) FILTER (WHERE it.tag = 'r') AS r_cnt,
                       count(b.id) AS n_cnt
                FROM base b
                JOIN LATERAL (
                    SELECT tag, val
                    FROM jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
                    WHERE it.val IS NOT NULL
                ) it ON true
                GROUP BY b.id, b.entity_id, b.period
            )
            SELECT period,
                   round(avg(val)::numeric, 6) AS avg_v,
                   sum(p_cnt)::bigint AS sum_p,
                   sum(q_cnt)::bigint AS sum_q,
                   sum(r_cnt)::bigint AS sum_r,
                   sum(n_cnt)::bigint AS sum_n,
                   count(DISTINCT id)::bigint AS n_facts,
                   count(DISTINCT entity_id)::bigint AS n_ents,
                   count(DISTINCT id) FILTER (WHERE val >= 8.0)::bigint AS hi_facts,
                   count(DISTINCT id) FILTER (WHERE val < 6.0)::bigint AS lo_facts
            FROM inner_agg
            GROUP BY period
            ORDER BY 1
        $q$, d1, d2);
    END IF;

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

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan_j;
    plan_txt := plan_j::text;
    stored_arms := COALESCE((SELECT (regexp_match(plan_txt, '"Stored Preaggregate Arms": ([0-9]+)'))[1]::int), 0);
    preagg_grans := COALESCE((SELECT (regexp_match(plan_txt, '"Pre-Aggregated Granules": ([0-9]+)'))[1]::int), 0);
    interm_groups := COALESCE((SELECT (regexp_match(plan_txt, '"Intermediate Groups": ([0-9]+)'))[1]::int), -1);

    IF expect_stored THEN
        IF stored_arms < 1 OR preagg_grans < 1 OR interm_groups <> 0 THEN
            RAISE EXCEPTION '[%] MISSED LIST_LOOKUP OVERALL ROLLUP PREAGG: stored_arms=%, preagg_grans=%, interm_groups=%',
                label, stored_arms, preagg_grans, interm_groups;
        END IF;
        RETURN format('%s: stored_arms=%s preagg_grans_pos=%s interm_groups=%s parity=ok',
                      label, stored_arms, (preagg_grans >= 1), interm_groups);
    END IF;
    IF stored_arms <> 0 OR preagg_grans <> 0 THEN
        RAISE EXCEPTION '[%] UNEXPECTED LIST_LOOKUP GRANULE OVERALL ROLLUP PREAGG: stored_arms=%, preagg_grans=%, interm_groups=%',
            label, stored_arms, preagg_grans, interm_groups;
    END IF;
    RETURN format('%s: stored_arms=%s preagg_grans_pos=%s parity=ok',
                  label, stored_arms, (preagg_grans >= 1));
END;
$$;

SELECT pg_temp.check_overall('control_dead_lookup_cal', true, '2026-03-01', '2026-03-31');
SELECT pg_temp.check_overall('unmapped_overall_cal', false, '2026-03-01', '2026-03-31');
SELECT pg_temp.check_overall('unmapped_overall_mid', false, '2026-03-10', '2026-04-09', false);

-- Negative check: grouping by a lookup element key without joining must stay refused.
CREATE FUNCTION pg_temp.check_key_refused() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q text;
    plan_j jsonb;
    stored_arms int;
BEGIN
    q := $q$
        WITH ents_sel AS MATERIALIZED (
            SELECT id FROM ents WHERE id <= 40
        ),
        base AS (
            SELECT f.id, f.entity_id, f.doc, 'cur'::text AS period
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2026-03-01' AND f.ts <= DATE '2026-03-31'
        )
        SELECT it.k1, count(b.id)
        FROM base b
        JOIN LATERAL (
            SELECT k1, val
            FROM jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
            WHERE it.val IS NOT NULL
        ) it ON true
        GROUP BY it.k1
        ORDER BY 1
    $q$;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan_j;
    stored_arms := COALESCE((SELECT (regexp_match(plan_j::text, '"Stored Preaggregate Arms": ([0-9]+)'))[1]::int), 0);
    IF stored_arms <> 0 THEN
        RAISE EXCEPTION 'expected lookup-key query without join to be refused, got stored_arms=%', stored_arms;
    END IF;
    RETURN 'unmapped_group_by_key_refused: stored_arms=0';
END;
$$;
SELECT pg_temp.check_key_refused();

DROP TABLE facts, maps, ents;
DROP EXTENSION pg_sift;
