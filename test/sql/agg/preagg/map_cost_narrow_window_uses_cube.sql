-- Narrow date-window map-expansion queries over multi-year facts must scale
-- stored cube cells/bytes by the same pruned row set as the raw side rather
-- than charging the full multi-year cube against a narrow raw budget.
-- All four cases (full-span control, narrow calendar month, mid-month day,
-- narrow calendar attrs) must bind their matching preagg with direct granules
-- and exact parity vs sift off.

SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (
    id int PRIMARY KEY,
    grp text NOT NULL
);
INSERT INTO ents SELECT g, CASE WHEN g <= 6 THEN 'G1' ELSE 'G2' END FROM generate_series(1, 40) g;

CREATE TABLE maps (
    id serial PRIMARY KEY,
    src_id int NOT NULL,
    raw_k text NOT NULL,
    out_k1 text NOT NULL,
    out_k2 text
);
INSERT INTO maps (src_id, raw_k, out_k1, out_k2)
SELECT s, 'k' || k, 'g' || ((k - 1) / 2 + 1), CASE WHEN k % 2 = 0 THEN 's' || k ELSE NULL END
FROM generate_series(1, 6) s, generate_series(1, 6) k;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    src_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    dim_a text NOT NULL,
    dim_b text NOT NULL,
    dim_c text NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO facts (id, entity_id, src_id, ts, deleted_at, dim_a, dim_b, dim_c, doc)
SELECT
    g,
    ((g - 1) % 40) + 1,
    ((g - 1) % 6) + 1,
    date '2022-01-01' + ((g * 7) % 1800),
    NULL,
    'a' || ((g % 4) + 1),
    'b' || (((g / 4) % 4) + 1),
    'c' || (((g / 16) % 4) + 1),
    jsonb_build_object(
        'k1', ((g % 10) + 1)::float8,
        'k2', (((g + 2) % 10) + 1)::float8,
        'k3', (((g + 4) % 10) + 1)::float8,
        'k4', (((g + 6) % 10) + 1)::float8,
        'k5', (((g + 8) % 10) + 1)::float8,
        'k6', (((g + 1) % 10) + 1)::float8
    )
FROM generate_series(1, 48000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, dim_a, dim_b, dim_c, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.* float8',
    preagg = 'off'
);

CREATE INDEX preagg_month ON facts USING sift_preagg (entity_id, date_trunc('month'::text, ts::timestamp without time zone), src_id)
WITH (
    base = facts_col, unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
) WHERE deleted_at IS NULL;

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts, src_id)
WITH (
    base = facts_col, unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
) WHERE deleted_at IS NULL;

CREATE INDEX preagg_attrs ON facts USING sift_preagg (entity_id, date_trunc('month'::text, ts::timestamp without time zone), src_id, dim_a, dim_b, dim_c)
WITH (
    base = facts_col, unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
) WHERE deleted_at IS NULL;

ANALYZE ents, maps, facts;

CREATE FUNCTION pg_temp.explain_lines(stmt text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
    FOR r IN EXECUTE stmt LOOP
        RETURN NEXT r;
    END LOOP;
END;
$$;

CREATE FUNCTION pg_temp.check_map(
    label text, expect_idx text, group_dim text, d1 text, d2 text, p1 text, p2 text
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    dim_sel text := CASE WHEN group_dim IS NULL THEN 'NULL::text' ELSE 'f.' || group_dim END;
    q text;
    plan_txt text;
    derived_idx text;
    direct_grans int;
    diff_cnt int;
BEGIN
    q := format($q$
        WITH ents_sel AS MATERIALIZED (
            SELECT id FROM ents WHERE grp = 'G1'
        ),
        periods(period) AS (VALUES ('cur'::text), ('prev'::text)),
        base AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.src_id, f.doc, %s AS dim_v, 'cur'::text AS period
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= %L::date AND f.ts <= %L::date
            UNION ALL
            SELECT f.id, f.entity_id, f.src_id, f.doc, %s AS dim_v, 'prev'::text AS period
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= %L::date AND f.ts <= %L::date
        ),
        expanded AS (
            SELECT b.id, b.entity_id, b.period, b.dim_v,
                   coalesce(m.out_k1, r.key) AS out_k1,
                   m.out_k2 AS out_k2,
                   (r.value #>> '{}')::float8 AS val
            FROM base b
            CROSS JOIN LATERAL jsonb_each(b.doc) AS r(key, value)
            LEFT JOIN maps m ON m.src_id = b.src_id AND m.raw_k = r.key
        )
        SELECT period, dim_v, out_k1, out_k2,
               round(avg(val)::numeric, 6) AS avg_v,
               count(DISTINCT id)::bigint AS n_facts,
               count(DISTINCT entity_id)::bigint AS n_ents,
               count(DISTINCT id) FILTER (WHERE val >= 8.0)::bigint AS hi_facts,
               count(DISTINCT id) FILTER (WHERE val < 6.0)::bigint AS lo_facts
        FROM expanded
        GROUP BY period, dim_v, out_k1, out_k2
        ORDER BY 1, 2 NULLS FIRST, 3, 4 NULLS FIRST
    $q$, dim_sel, d1, d2, dim_sel, p1, p2);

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
    EXECUTE 'SELECT string_agg(x, E''\n'') FROM (SELECT * FROM pg_temp.explain_lines(' || quote_literal('EXPLAIN (ANALYZE, BUFFERS) ' || q) || ') AS x) t' INTO plan_txt;
    derived_idx := COALESCE((SELECT (regexp_match(plan_txt, 'Derived Index: ([^\n]+)'))[1]), 'NONE');
    direct_grans := COALESCE((SELECT (regexp_match(plan_txt, '([0-9]+) direct granules'))[1]::int), 0);

    IF derived_idx <> expect_idx OR direct_grans < 1 THEN
        RAISE EXCEPTION '[%] MISSED MAP PREAGG (expected %): derived_idx=%, direct_grans=%',
            label, expect_idx, derived_idx, direct_grans;
    END IF;
    RETURN label || ':' || derived_idx || ':direct';
END;
$$;

SELECT pg_temp.check_map('cal_full_span_control', 'preagg_month', NULL, '2024-01-01', '2026-12-31', '2022-01-01', '2023-12-31');
SELECT pg_temp.check_map('cal_2m_month', 'preagg_month', NULL, '2026-08-01', '2026-08-31', '2025-08-01', '2025-08-31');
SELECT pg_temp.check_map('mid_2m_day', 'preagg_day', NULL, '2026-08-15', '2026-09-14', '2025-08-15', '2025-09-14');
SELECT pg_temp.check_map('cal_2m_attrs', 'preagg_attrs', 'dim_c', '2026-08-01', '2026-08-31', '2025-08-01', '2025-08-31');

DROP TABLE ents, maps, facts CASCADE;
