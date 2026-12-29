-- Single-pass cell->group_slot distinct folding, jexpr input memoization, and
-- zero-copy identity element projection on map sift_preagg.
-- Verifies exact 0/0 parity against native PostgreSQL for multi-bin COUNT(DISTINCT)
-- + LEFT JOIN lookup + COALESCE/split_part group expressions and residual filters.

\set ON_ERROR_STOP on

DROP SCHEMA IF EXISTS map_preagg_dist_singlepass CASCADE;
CREATE SCHEMA map_preagg_dist_singlepass;
SET search_path = map_preagg_dist_singlepass, public;

SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';

CREATE TABLE key_map (
    src_id int NOT NULL,
    raw_key text NOT NULL,
    mapped_cat text,
    mapped_sub text
) WITH (autovacuum_enabled = false);

INSERT INTO key_map (src_id, raw_key, mapped_cat, mapped_sub) VALUES
    (1, 'k_a', 'cat_alpha', ''),
    (1, 'k_b', 'cat_beta', 'sub_b1'),
    (2, 'k_a', 'cat_alpha', ''),
    (2, 'k_c_sub1', 'cat_gamma', 'sub_g1'),
    (3, 'k_b', 'cat_beta', 'sub_b2'),
    (4, 'k_c_sub2', 'cat_gamma', 'sub_g2');

CREATE TABLE events (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    src_id int NOT NULL,
    ev_date date NOT NULL,
    deleted_at timestamp,
    metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO events (id, ent_id, src_id, ev_date, deleted_at, metrics)
SELECT
    i::bigint,
    ((i - 1) % 16) + 1,
    ((i - 1) % 2) + 1,
    DATE '2025-11-15' + (CASE WHEN ((i - 1) / 16) % 2 = 0 THEN 0 ELSE 365 END) + (((i - 1) / 128) % 10),
    NULL,
    jsonb_build_object(
        'k_a', round((4.0 + ((i * 7) % 61) / 10.0)::numeric, 1),
        'k_b', round((5.0 + ((i * 11) % 51) / 10.0)::numeric, 1),
        'k_c_sub1', round((3.0 + ((i * 13) % 71) / 10.0)::numeric, 1),
        'k_c_sub2', round((6.0 + ((i * 17) % 41) / 10.0)::numeric, 1)
    )
FROM generate_series(1, 24000) i;

ANALYZE key_map;
ANALYZE events;

CREATE INDEX events_col ON events USING sift_col (
    id, ent_id, src_id, ev_date, deleted_at, metrics
) WITH (
    key_order = 'ent_id, ev_date',
    paths = 'metrics.* float8'
);

CREATE INDEX events_day_preagg ON events USING sift_preagg (
    ent_id, ev_date, src_id
) WITH (
    base = events_col,
    unnest = 'metrics.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
) WHERE (deleted_at IS NULL);

ANALYZE events;

CREATE TEMP TABLE res_sift (
    period text,
    cat text,
    sub text,
    avg_val numeric,
    c_id bigint,
    c_ent bigint,
    b_ge8 bigint,
    b_lt6 bigint,
    b_mid bigint,
    b_le6 bigint
);
CREATE TEMP TABLE res_pg (LIKE res_sift);

CREATE FUNCTION check_case(label text, q text) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    line text;
    plan_txt text := '';
    diff_cnt bigint;
    row_cnt bigint;
    direct_grans int;
    scanned_grans int;
BEGIN
    TRUNCATE res_sift, res_pg;

    EXECUTE 'INSERT INTO res_sift ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO res_pg ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO row_cnt FROM res_pg;
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_pg)
        UNION ALL
        (SELECT * FROM res_pg EXCEPT ALL SELECT * FROM res_sift)
    ) d;
    IF diff_cnt <> 0 OR row_cnt = 0 THEN
        RAISE EXCEPTION '%: parity fail (rows=%, diff=%)', label, row_cnt, diff_cnt;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q LOOP
            plan_txt := plan_txt || line || E'\n';
        END LOOP;
        direct_grans := COALESCE(
            (regexp_match(plan_txt, '([0-9]+) direct granules'))[1]::int,
            0
        );
        scanned_grans := COALESCE(
            (regexp_match(plan_txt, '([0-9]+) scanned'))[1]::int,
            -1
        );
        IF direct_grans <= 0 OR scanned_grans <> 0 THEN
            RAISE EXCEPTION '%: expected direct preagg coverage with 0 scanned (direct=%, scanned=%)\n%',
                label, direct_grans, scanned_grans, plan_txt;
        END IF;
    END IF;

    RETURN format('%s: ok (rows=%s, diff=0)', label, row_cnt);
END;
$$;

-- Case 1: Multi-bin COUNT(DISTINCT) + LEFT JOIN lookup + COALESCE/split_part
SELECT check_case(
    'multi_bin_lookup_grouped',
    $$
    WITH u AS NOT MATERIALIZED (
        SELECT id, ent_id, src_id, metrics, 'cur'::text AS period
        FROM events
        WHERE deleted_at IS NULL AND ev_date >= DATE '2026-11-15' AND ev_date <= DATE '2026-12-15'
        UNION ALL
        SELECT id, ent_id, src_id, metrics, 'prev'::text AS period
        FROM events
        WHERE deleted_at IS NULL AND ev_date >= DATE '2025-11-15' AND ev_date <= DATE '2025-12-15'
    )
    SELECT
        period,
        coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
        CASE WHEN km.mapped_cat IS NOT NULL THEN nullif(km.mapped_sub, '') ELSE nullif(split_part(m.k, '_', 2), '') END AS sub,
        round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_val,
        count(DISTINCT u.id) AS c_id,
        count(DISTINCT u.ent_id) AS c_ent,
        count(DISTINCT u.id) FILTER (WHERE (m.v #>> '{}')::float8 >= 8.0) AS b_ge8,
        count(DISTINCT u.id) FILTER (WHERE (m.v #>> '{}')::float8 < 6.0) AS b_lt6,
        count(DISTINCT u.id) FILTER (WHERE (m.v #>> '{}')::float8 > 6.0 AND (m.v #>> '{}')::float8 < 8.0) AS b_mid,
        count(DISTINCT u.id) FILTER (WHERE (m.v #>> '{}')::float8 <= 6.0) AS b_le6
    FROM u
    CROSS JOIN LATERAL jsonb_each(u.metrics) AS m(k, v)
    LEFT JOIN key_map km ON km.src_id = u.src_id AND km.raw_key = m.k
    GROUP BY 1, 2, 3
    $$
);

-- Case 2: Post-lookup COALESCE/split_part residual filter pruning cells
SELECT check_case(
    'multi_bin_lookup_resid_filter',
    $$
    WITH u AS NOT MATERIALIZED (
        SELECT id, ent_id, src_id, metrics, 'cur'::text AS period
        FROM events
        WHERE deleted_at IS NULL AND ev_date >= DATE '2026-11-15' AND ev_date <= DATE '2026-12-15'
        UNION ALL
        SELECT id, ent_id, src_id, metrics, 'prev'::text AS period
        FROM events
        WHERE deleted_at IS NULL AND ev_date >= DATE '2025-11-15' AND ev_date <= DATE '2025-12-15'
    )
    SELECT
        period,
        coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
        CASE WHEN km.mapped_cat IS NOT NULL THEN nullif(km.mapped_sub, '') ELSE nullif(split_part(m.k, '_', 2), '') END AS sub,
        round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_val,
        count(DISTINCT u.id) AS c_id,
        count(DISTINCT u.ent_id) AS c_ent,
        count(DISTINCT u.id) FILTER (WHERE (m.v #>> '{}')::float8 >= 8.0) AS b_ge8,
        count(DISTINCT u.id) FILTER (WHERE (m.v #>> '{}')::float8 < 6.0) AS b_lt6,
        count(DISTINCT u.id) FILTER (WHERE (m.v #>> '{}')::float8 > 6.0 AND (m.v #>> '{}')::float8 < 8.0) AS b_mid,
        count(DISTINCT u.id) FILTER (WHERE (m.v #>> '{}')::float8 <= 6.0) AS b_le6
    FROM u
    CROSS JOIN LATERAL jsonb_each(u.metrics) AS m(k, v)
    LEFT JOIN key_map km ON km.src_id = u.src_id AND km.raw_key = m.k
    WHERE coalesce(km.mapped_cat, split_part(m.k, '_', 1)) <> 'cat_beta'
    GROUP BY 1, 2, 3
    $$
);

-- Case 3: Ungrouped (plain nk=0) multi-bin COUNT(DISTINCT) with lookup residual filter
SELECT check_case(
    'multi_bin_lookup_plain_ungrouped',
    $$
    SELECT
        'all'::text AS period,
        'all'::text AS cat,
        NULL::text AS sub,
        round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_val,
        count(DISTINCT e.id) AS c_id,
        count(DISTINCT e.ent_id) AS c_ent,
        count(DISTINCT e.id) FILTER (WHERE (m.v #>> '{}')::float8 >= 8.0) AS b_ge8,
        count(DISTINCT e.id) FILTER (WHERE (m.v #>> '{}')::float8 < 6.0) AS b_lt6,
        count(DISTINCT e.id) FILTER (WHERE (m.v #>> '{}')::float8 > 6.0 AND (m.v #>> '{}')::float8 < 8.0) AS b_mid,
        count(DISTINCT e.id) FILTER (WHERE (m.v #>> '{}')::float8 <= 6.0) AS b_le6
    FROM events e
    CROSS JOIN LATERAL jsonb_each(e.metrics) AS m(k, v)
    LEFT JOIN key_map km ON km.src_id = e.src_id AND km.raw_key = m.k
    WHERE e.deleted_at IS NULL
      AND e.ev_date >= DATE '2026-11-15' AND e.ev_date <= DATE '2026-12-15'
      AND coalesce(km.mapped_cat, split_part(m.k, '_', 1)) <> 'cat_alpha'
    $$
);

-- Case 4: Unfiltered COUNT(DISTINCT) (!bin_direct, bcol < 0) with lookup + split_part
SELECT check_case(
    'unfiltered_dist_lookup_grouped',
    $$
    WITH u AS NOT MATERIALIZED (
        SELECT id, ent_id, src_id, metrics, 'cur'::text AS period
        FROM events
        WHERE deleted_at IS NULL AND ev_date >= DATE '2026-11-15' AND ev_date <= DATE '2026-12-15'
        UNION ALL
        SELECT id, ent_id, src_id, metrics, 'prev'::text AS period
        FROM events
        WHERE deleted_at IS NULL AND ev_date >= DATE '2025-11-15' AND ev_date <= DATE '2025-12-15'
    )
    SELECT
        period,
        coalesce(km.mapped_cat, split_part(m.k, '_', 1)) AS cat,
        CASE WHEN km.mapped_cat IS NOT NULL THEN nullif(km.mapped_sub, '') ELSE nullif(split_part(m.k, '_', 2), '') END AS sub,
        round(avg((m.v #>> '{}')::float8)::numeric, 6) AS avg_val,
        count(DISTINCT u.id) AS c_id,
        count(DISTINCT u.ent_id) AS c_ent,
        0::bigint AS b_ge8,
        0::bigint AS b_lt6,
        0::bigint AS b_mid,
        0::bigint AS b_le6
    FROM u
    CROSS JOIN LATERAL jsonb_each(u.metrics) AS m(k, v)
    LEFT JOIN key_map km ON km.src_id = u.src_id AND km.raw_key = m.k
    GROUP BY 1, 2, 3
    $$
);

DROP SCHEMA map_preagg_dist_singlepass CASCADE;
