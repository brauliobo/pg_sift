-- Baked-in dead rows (deleted and VACUUMed before creating sift_preagg) must
-- not trigger need_live on scoped map-unnest queries; a real post-build
-- delete must still take the live path and keep exact parity.

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE mem1 (
    entity_id int NOT NULL,
    scope_id int NOT NULL,
    deleted_at timestamp
);
INSERT INTO mem1
SELECT g, CASE WHEN g % 5 = 1 THEN 1 ELSE 2 END, NULL
FROM generate_series(1, 200) g;
CREATE INDEX mem1_active_idx ON mem1 (scope_id, entity_id) WHERE deleted_at IS NULL;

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
    (2, 'm_b', 'k1_b', 'k2_2'),
    (3, 'm_a', 'k1_a', NULL),
    (4, 'm_b', 'k1_b', 'k2_1');

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    dim_a int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
);

INSERT INTO facts
SELECT
    (e - 1) * 600 + n,
    e,
    1 + ((e + n) % 4),
    DATE '2021-01-01' + (((n - 1) * 1825) / 600),
    NULL,
    jsonb_build_object(
        'm_a', 5.0 + ((e + n) % 6),
        'm_b', 4.0 + ((e * 3 + n) % 7),
        'm_c', 6.0 + ((e + n * 2) % 5)
    )
FROM generate_series(1, 200) e
CROSS JOIN generate_series(1, 600) n;

SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_a, ts, deleted_at, doc)
    WITH (key_order='entity_id, ts', paths='doc.* float8', preagg=basic);
RESET client_min_messages;

-- Delete 1 row per entity and VACUUM before creating preagg_month so dead rows
-- are baked into the stored baseline (zero unbaked dead delta).
DELETE FROM facts WHERE id IN (SELECT min(id) FROM facts GROUP BY entity_id);
VACUUM facts;

CREATE INDEX preagg_month ON facts USING sift_preagg
    (entity_id, date_trunc('month', ts::timestamp), dim_a)
    WITH (
        base=facts_col,
        unnest='doc.*',
        measures='avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
        granularity=granule
    ) WHERE deleted_at IS NULL;

ANALYZE mem1;
ANALYZE maps;
ANALYZE facts;

CREATE TEMP TABLE r_on (row_j text);
CREATE TEMP TABLE r_off (row_j text);

DO $$
DECLARE
    q_all text := $q$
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
          AND ((f.ts >= DATE '2025-08-01' AND f.ts <= DATE '2025-08-31')
               OR (f.ts >= DATE '2024-08-01' AND f.ts <= DATE '2024-08-31'))
        GROUP BY 1
    $q$;
    q_scoped text := $q$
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
          AND f.entity_id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
          AND ((f.ts >= DATE '2025-08-01' AND f.ts <= DATE '2025-08-31')
               OR (f.ts >= DATE '2024-08-01' AND f.ts <= DATE '2024-08-31'))
        GROUP BY 1
    $q$;
    line text;
    txt_all text := '';
    txt_sc text := '';
    dir_all int;
    res_all int;
    dir_sc int;
    res_sc int;
    diff_cnt int;
BEGIN
    TRUNCATE r_on, r_off;
    EXECUTE 'INSERT INTO r_on SELECT to_jsonb(t)::text FROM (' || q_scoped || ') t';
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'INSERT INTO r_off SELECT to_jsonb(t)::text FROM (' || q_scoped || ') t';
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT row_j FROM r_on EXCEPT ALL SELECT row_j FROM r_off)
        UNION ALL
        (SELECT row_j FROM r_off EXCEPT ALL SELECT row_j FROM r_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'baked dead parity mismatch: % differing rows', diff_cnt;
    END IF;
    RAISE NOTICE 'baked_dead_parity_ok: rows=%', (SELECT count(*) FROM r_on);

    FOR line IN EXECUTE 'EXPLAIN (ANALYZE) ' || q_all LOOP
        txt_all := txt_all || line || E'\n';
    END LOOP;
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE) ' || q_scoped LOOP
        txt_sc := txt_sc || line || E'\n';
    END LOOP;

    dir_all := coalesce((regexp_match(txt_all, '([0-9]+) direct granules'))[1]::int, 0);
    res_all := coalesce((regexp_match(txt_all, '([0-9]+) residual granules'))[1]::int, 0);
    dir_sc := coalesce((regexp_match(txt_sc, '([0-9]+) direct granules'))[1]::int, 0);
    res_sc := coalesce((regexp_match(txt_sc, '([0-9]+) residual granules'))[1]::int, 0);

    IF dir_all < 40 OR res_all > 0 THEN
        RAISE EXCEPTION 'control expected >=40 direct, 0 residual; got direct=% residual=%', dir_all, res_all;
    END IF;
    IF dir_sc < 40 OR res_sc > 0 THEN
        RAISE EXCEPTION 'scoped expected >=40 direct, 0 residual; got direct=% residual=%', dir_sc, res_sc;
    END IF;
    RAISE NOTICE 'baked_dead_direct_ok';
END $$;

-- A real post-build delete inside the query window must still take the live
-- path and preserve exact parity with sift disabled.
DELETE FROM facts
WHERE entity_id = 1 AND ts >= DATE '2025-08-01' AND ts <= DATE '2025-08-31';

DO $$
DECLARE
    q_scoped text := $q$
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
          AND f.entity_id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
          AND ((f.ts >= DATE '2025-08-01' AND f.ts <= DATE '2025-08-31')
               OR (f.ts >= DATE '2024-08-01' AND f.ts <= DATE '2024-08-31'))
        GROUP BY 1
    $q$;
    diff_cnt int;
BEGIN
    TRUNCATE r_on, r_off;
    EXECUTE 'INSERT INTO r_on SELECT to_jsonb(t)::text FROM (' || q_scoped || ') t';
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'INSERT INTO r_off SELECT to_jsonb(t)::text FROM (' || q_scoped || ') t';
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT row_j FROM r_on EXCEPT ALL SELECT row_j FROM r_off)
        UNION ALL
        (SELECT row_j FROM r_off EXCEPT ALL SELECT row_j FROM r_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'post-delete parity mismatch: % differing rows', diff_cnt;
    END IF;
    RAISE NOTICE 'post_delete_parity_ok: rows=%', (SELECT count(*) FROM r_on);
END $$;

DROP TABLE r_on, r_off;
DROP TABLE facts, maps, mem1;
DROP EXTENSION pg_sift;
