\set ON_ERROR_STOP 1
\pset pager off

-- Month+day preaggregate combining reads each span once and counts one direct
-- granule hit per base granule instead of once per span.

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';

CREATE TABLE maps (
    dim_a int NOT NULL,
    raw_key text NOT NULL,
    out_k1 text NOT NULL,
    out_k2 text
);
INSERT INTO maps VALUES
    (1, 'm_a', 'k1_a', NULL),
    (1, 'm_b', 'k1_b', 'k2_1'),
    (2, 'm_a', 'k1_a', NULL),
    (2, 'm_b', 'k1_b', 'k2_2');

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    dim_a int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
);

-- 60,000 rows: 30 entities x 2,000 rows/entity spanning 3 years (2023-2025).
INSERT INTO facts
SELECT
    (e - 1) * 2000 + n,
    e,
    1 + ((e + n) % 2),
    DATE '2023-01-01' + (((n - 1) * 1095) / 2000),
    NULL,
    jsonb_build_object(
        'm_a', 5.0 + ((e + n) % 6),
        'm_b', 4.0 + ((e * 3 + n) % 7)
    )
FROM generate_series(1, 30) e
CROSS JOIN generate_series(1, 2000) n;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_a, ts, deleted_at, doc)
    WITH (key_order='entity_id, ts', paths='doc.* float8', preagg=basic);
CREATE INDEX preagg_month ON facts USING sift_preagg
    (entity_id, date_trunc('month', ts::timestamp), dim_a)
    WITH (
        base=facts_col,
        unnest='doc.*',
        measures='avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
        granularity=granule
    ) WHERE deleted_at IS NULL;
CREATE INDEX preagg_day ON facts USING sift_preagg
    (entity_id, ts, dim_a)
    WITH (
        base=facts_col,
        unnest='doc.*',
        measures='avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
        granularity=granule
    ) WHERE deleted_at IS NULL;

ANALYZE maps;
ANALYZE facts;

DO $$
DECLARE
    q_1p text := $q$
        SELECT
            coalesce(m.out_k1, split_part(e.key, '_', 1)) AS k1,
            round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
            count(DISTINCT f.id) AS cnt_id,
            count(DISTINCT f.entity_id) AS cnt_ent,
            count(DISTINCT f.id) FILTER (WHERE (e.value #>> '{}')::float8 >= 8.0) AS b_hi
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.doc) e(key, value)
        LEFT JOIN maps m ON m.dim_a = f.dim_a AND m.raw_key = e.key
        WHERE f.deleted_at IS NULL
          AND f.ts >= DATE '2025-07-15' AND f.ts <= DATE '2025-09-14'
        GROUP BY 1
    $q$;
    q_2p text := $q$
        WITH u AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.dim_a, f.doc, 'p1'::text AS per
            FROM facts f
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-07-15' AND f.ts <= DATE '2025-09-14'
            UNION ALL
            SELECT f.id, f.entity_id, f.dim_a, f.doc, 'p0'::text AS per
            FROM facts f
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2024-07-15' AND f.ts <= DATE '2024-09-14'
        )
        SELECT
            coalesce(m.out_k1, split_part(e.key, '_', 1)) AS k1,
            u.per,
            round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
            count(DISTINCT u.id) AS cnt_id,
            count(DISTINCT u.entity_id) AS cnt_ent,
            count(DISTINCT u.id) FILTER (WHERE (e.value #>> '{}')::float8 >= 8.0) AS b_hi
        FROM u
        CROSS JOIN LATERAL jsonb_each(u.doc) e(key, value)
        LEFT JOIN maps m ON m.dim_a = u.dim_a AND m.raw_key = e.key
        GROUP BY 1, 2
    $q$;
    line text;
    txt_1p text := '';
    txt_2p text := '';
    dir_1p int;
    res_1p int;
    cons_1p int;
    scanned_1p int;
    pruned_1p int;
    bufs_1p int;
    dir_2p int;
    res_2p int;
    bufs_2p int;
    total_grans int;
    diff_cnt int;
BEGIN
    -- 1. Bidirectional EXCEPT ALL parity on both queries
    CREATE TEMP TABLE r_on AS SELECT ''::text AS row_j WHERE false;
    CREATE TEMP TABLE r_off AS SELECT ''::text AS row_j WHERE false;

    EXECUTE 'INSERT INTO r_on SELECT ''1p:'' || to_jsonb(t)::text FROM (' || q_1p || ') t';
    EXECUTE 'INSERT INTO r_on SELECT ''2p:'' || to_jsonb(t)::text FROM (' || q_2p || ') t';
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'INSERT INTO r_off SELECT ''1p:'' || to_jsonb(t)::text FROM (' || q_1p || ') t';
    EXECUTE 'INSERT INTO r_off SELECT ''2p:'' || to_jsonb(t)::text FROM (' || q_2p || ') t';
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT row_j FROM r_on EXCEPT ALL SELECT row_j FROM r_off)
        UNION ALL
        (SELECT row_j FROM r_off EXCEPT ALL SELECT row_j FROM r_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'PARITY MISMATCH: % differing rows', diff_cnt;
    END IF;
    RAISE NOTICE 'parity_ok: on=% off=%', (SELECT count(*) FROM r_on), (SELECT count(*) FROM r_off);

    -- 2. Inspect EXPLAIN (ANALYZE, BUFFERS) on single-period 62d combine
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q_1p LOOP
        txt_1p := txt_1p || line || E'\n';
    END LOOP;
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q_2p LOOP
        txt_2p := txt_2p || line || E'\n';
    END LOOP;

    dir_1p := coalesce((regexp_match(txt_1p, '([0-9]+) direct granules'))[1]::int, 0);
    res_1p := coalesce((regexp_match(txt_1p, '([0-9]+) residual granules'))[1]::int, 0);
    scanned_1p := coalesce((regexp_match(txt_1p, 'Granules: ([0-9]+) scanned'))[1]::int, 0);
    pruned_1p := coalesce((regexp_match(txt_1p, '([0-9]+) pruned by zone map'))[1]::int, 0);
    bufs_1p := coalesce((regexp_match(txt_1p, 'Buffers: shared hit=([0-9]+)'))[1]::int, 0);

    dir_2p := coalesce((regexp_match(txt_2p, '([0-9]+) direct granules'))[1]::int, 0);
    res_2p := coalesce((regexp_match(txt_2p, '([0-9]+) residual granules'))[1]::int, 0);
    bufs_2p := coalesce((regexp_match(txt_2p, 'Buffers: shared hit=([0-9]+)'))[1]::int, 0);

    -- Count actual base granules in facts_col (60,000 rows / ~4096 rows per granule <= 16 granules)
    SELECT ceil(count(*)::numeric / 2048.0)::int INTO total_grans FROM facts;

    RAISE NOTICE '1p_62d: direct=% residual=% scanned=% pruned=% bufs=% (max_possible_granules=%)',
        dir_1p, res_1p, scanned_1p, pruned_1p, bufs_1p, total_grans;
    RAISE NOTICE '2p_62d: direct=% residual=% bufs=%', dir_2p, res_2p, bufs_2p;

    -- Today on 17f53add26: map_try_combine_month_day() calls sift_preagg_note_elem_hit()
    -- once per span (3 spans per granule), reporting direct_1p = 3 * actual_granules
    -- (> total_grans!).
    IF dir_1p > total_grans THEN
        RAISE EXCEPTION 'FAIL (RED): map_try_combine_month_day() over-counted direct granules (direct=% > max_possible_granules=%, 3x per-span hit inflation)',
            dir_1p, total_grans;
    END IF;
END $$;

DROP TABLE facts;
DROP TABLE maps;
DROP EXTENSION pg_sift;
