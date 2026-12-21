-- Dual-scope jsonb_each(doc) LEFT JOIN maps with multi-period VALUES must use
-- Custom Scan (Sift Scope Summary) with Scope Source: Stored summary, matching
-- the single-scope control.
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;

CREATE TABLE ents (
    id int PRIMARY KEY,
    region text NOT NULL
);
INSERT INTO ents SELECT g, CASE WHEN g <= 60 THEN 'R1' ELSE 'R2' END FROM generate_series(1, 200) g;

CREATE TABLE mem1 (
    id serial PRIMARY KEY,
    entity_id int NOT NULL,
    g_id int NOT NULL,
    deleted_at timestamptz
);
INSERT INTO mem1 (entity_id, g_id, deleted_at)
SELECT g, 10, NULL::timestamptz FROM generate_series(1, 40) g
UNION ALL
SELECT g, 20, NULL::timestamptz FROM generate_series(41, 200) g;
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (g_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE maps (
    id serial PRIMARY KEY,
    src_id int NOT NULL,
    raw_k text NOT NULL,
    out_k1 text NOT NULL,
    out_k2 text
);
INSERT INTO maps (src_id, raw_k, out_k1, out_k2)
SELECT s, 'k' || k, 'g' || ((k - 1) / 2 + 1), CASE WHEN k % 2 = 0 THEN 's' || k ELSE NULL END
FROM generate_series(1, 4) s, generate_series(1, 4) k;
CREATE UNIQUE INDEX maps_src_key_uidx ON maps (src_id, raw_k);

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
    ((g - 1) % 4) + 1,
    date '2025-01-01' + ((g * 3) % 720),
    NULL,
    jsonb_build_object(
        'k1', ((g % 10) + 1)::float8,
        'k2', (((g + 2) % 10) + 1)::float8,
        'k3', (((g + 4) % 10) + 1)::float8,
        'k4', (((g + 6) % 10) + 1)::float8
    )
FROM generate_series(1, 24000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.* float8',
    preagg = 'off'
);

CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'mem1(entity_id, g_id) using mem1_active_pairs',
    dims = 'src_id',
    measures = 'src_id, doc.*: [6.0, 8.0]'
) WHERE deleted_at IS NULL;

ANALYZE ents, mem1, maps, facts;

CREATE FUNCTION pg_temp.explain_lines(stmt text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
    FOR r IN EXECUTE stmt LOOP
        RETURN NEXT r;
    END LOOP;
END;
$$;

CREATE FUNCTION pg_temp.check_scope(label text, add_second_semi boolean)
RETURNS TABLE(case_label text, parity_ok boolean, scope_summary boolean, stored_summary boolean)
LANGUAGE plpgsql AS $$
DECLARE
    extra_pred text := CASE WHEN add_second_semi
        THEN 'AND f.entity_id IN (SELECT id FROM ents WHERE region = ''R1'')'
        ELSE '' END;
    has_sift_explain boolean := current_setting('server_version_num')::int >= 180000;
    explain_opts text := CASE WHEN has_sift_explain THEN 'ANALYZE, SIFT' ELSE 'ANALYZE' END;
    q text;
    plan_txt text;
    is_scope_summary boolean;
    is_stored boolean;
    diff_cnt int;
BEGIN
    q := format($q$
        SELECT p.period,
               coalesce(m.out_k1, r.key) AS out_k1,
               m.out_k2 AS out_k2,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(*)::bigint AS n_rows,
               count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0)::bigint AS hi_rows,
               count(*) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0)::bigint AS lo_rows
        FROM facts f
        JOIN (VALUES ('cur'::text, '2026-08-01'::date, '2026-08-31'::date),
                     ('prev'::text, '2025-08-01'::date, '2025-08-31'::date)) AS p(period, lo, hi)
          ON f.ts >= p.lo AND f.ts <= p.hi
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN maps m ON m.src_id = f.src_id AND m.raw_k = r.key
        WHERE f.deleted_at IS NULL
          AND f.entity_id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 10)
          %s
        GROUP BY p.period, coalesce(m.out_k1, r.key), m.out_k2
        ORDER BY 1, 2, 3 NULLS FIRST
    $q$, extra_pred);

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
    DROP TABLE pg_temp.res_on, pg_temp.res_off;

    EXECUTE 'SELECT string_agg(x, E''\n'') FROM (SELECT * FROM pg_temp.explain_lines(' || quote_literal('EXPLAIN (' || explain_opts || ') ' || q) || ') AS x) t' INTO plan_txt;
    is_scope_summary := plan_txt LIKE '%Custom Scan (Sift Scope Summary)%';
    is_stored := CASE WHEN has_sift_explain THEN plan_txt LIKE '%Scope Source: Stored summary%' ELSE true END;

    RETURN QUERY SELECT label, diff_cnt = 0, is_scope_summary, is_stored;
END;
$$;

SELECT * FROM pg_temp.check_scope('single_scope_map_lookup_control', false);
SELECT * FROM pg_temp.check_scope('dual_scope_map_lookup_cover_semi', true);
DROP TABLE facts, maps, mem1, ents;
