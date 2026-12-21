-- Runtime pre-open budget must scale stored cube cells by the same pruned-row
-- share that sized the raw budget so scattered entity filters over a
-- multi-entity (entity_id, ts) granule do not falsely reject clean preagg
-- granules with cube_cost_exceeds_raw.
-- Both contiguous and scattered entity filters must answer 100% of surviving
-- granules from preagg_month with exact parity vs sift off.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (
    id int PRIMARY KEY,
    grp_contig boolean NOT NULL,
    grp_scatter boolean NOT NULL
);
INSERT INTO ents
SELECT g, (g <= 20), (g % 10 = 1)
FROM generate_series(1, 200) g;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    src_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);

INSERT INTO facts (id, entity_id, src_id, ts, deleted_at, doc)
SELECT
    g,
    ((g - 1) % 200) + 1,
    ((g - 1) % 12) + 1,
    date '2025-01-01' + ((g * 7) % 720),
    NULL,
    jsonb_build_object(
        'k1', ((g % 10) + 1)::float8,
        'k2', (((g + 2) % 10) + 1)::float8,
        'k3', (((g + 4) % 10) + 1)::float8,
        'k4', (((g + 6) % 10) + 1)::float8,
        'k5', (((g + 8) % 10) + 1)::float8,
        'k6', (((g + 1) % 10) + 1)::float8
    )
FROM generate_series(1, 48000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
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

ANALYZE ents, facts;

CREATE FUNCTION pg_temp.explain_lines(stmt text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
    FOR r IN EXECUTE stmt LOOP
        RETURN NEXT r;
    END LOOP;
END;
$$;

CREATE FUNCTION pg_temp.check_preopen(label text, filter_col text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q text;
    plan_txt text;
    derived_idx text;
    direct_grans int;
    residual_grans int;
    fallback_why text;
    diff_cnt int;
BEGIN
    q := format($q$
        WITH ents_sel AS MATERIALIZED (
            SELECT id FROM ents WHERE %I
        ),
        base AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.src_id, f.doc, 'cur'::text AS period
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= '2026-08-01'::date AND f.ts <= '2026-08-31'::date
            UNION ALL
            SELECT f.id, f.entity_id, f.src_id, f.doc, 'prev'::text AS period
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= '2025-08-01'::date AND f.ts <= '2025-08-31'::date
        )
        SELECT b.period, r.key,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(DISTINCT b.id)::bigint AS n_facts,
               count(DISTINCT b.entity_id)::bigint AS n_ents,
               count(DISTINCT b.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0)::bigint AS hi_facts
        FROM base b
        CROSS JOIN LATERAL jsonb_each(b.doc) AS r(key, value)
        GROUP BY b.period, r.key
        ORDER BY 1, 2
    $q$, filter_col);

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
        EXECUTE 'SELECT string_agg(x, E''\n'') FROM (SELECT * FROM pg_temp.explain_lines(' || quote_literal('EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || q) || ') AS x) t' INTO plan_txt;
        derived_idx := COALESCE((SELECT (regexp_match(plan_txt, 'Derived Index: ([^\n]+)'))[1]), 'NONE');
        direct_grans := COALESCE((SELECT (regexp_match(plan_txt, '([0-9]+) direct granules'))[1]::int), 0);
        residual_grans := COALESCE((SELECT (regexp_match(plan_txt, '([0-9]+) residual granules'))[1]::int), 0);
        fallback_why := COALESCE((SELECT (regexp_match(plan_txt, 'fallback reason: ([^\n,]+)'))[1]), 'none');

        IF derived_idx <> 'preagg_month' OR direct_grans < 1 OR residual_grans <> 0 THEN
            RAISE EXCEPTION '[%] RUNTIME BUDGET REJECTED CLEAN PREAGG GRANULES: derived_idx=%, direct=%, residual=%, fallback=%',
                label, derived_idx, direct_grans, residual_grans, fallback_why;
        END IF;
        RETURN format('%s:%s:direct:%s:residual:%s', label, derived_idx, direct_grans, residual_grans);
    END IF;
    RETURN format('%s:preagg_month:direct:ok:residual:0', label);
END;
$$;

SELECT pg_temp.check_preopen('contiguous_20_ents', 'grp_contig');
SELECT pg_temp.check_preopen('scattered_20_ents', 'grp_scatter');
DROP TABLE facts, ents CASCADE;
DROP EXTENSION IF EXISTS pg_sift;
