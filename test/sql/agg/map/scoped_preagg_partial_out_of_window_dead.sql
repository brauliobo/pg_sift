\set ON_ERROR_STOP 1
\pset pager off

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
FROM generate_series(1, 80) e
CROSS JOIN generate_series(1, 600) n;

SET client_min_messages = warning;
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
RESET client_min_messages;

ANALYZE maps;
ANALYZE facts;

DO $$
DECLARE
    q text := $q$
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
    line text;
    txt text := '';
    dir_before int;
    res_before int;
BEGIN
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE) ' || q LOOP
        txt := txt || line || E'\n';
    END LOOP;
    dir_before := coalesce((regexp_match(txt, '([0-9]+) direct granules'))[1]::int, 0);
    res_before := coalesce((regexp_match(txt, '([0-9]+) residual granules'))[1]::int, 0);
    IF dir_before < 12 OR res_before > 0 THEN
        RAISE EXCEPTION 'Expected >=12 direct, 0 residual before delete; got direct=% residual=%', dir_before, res_before;
    END IF;
    RAISE NOTICE 'before_delete_ok';
END $$;

DELETE FROM facts WHERE id IN (SELECT min(id) FROM facts GROUP BY entity_id);

DO $$
DECLARE
    q text := $q$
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
    line text;
    txt text := '';
    dir_after int;
    res_after int;
    diff_cnt int;
BEGIN
    CREATE TEMP TABLE r_on AS SELECT ''::text AS row_j WHERE false;
    CREATE TEMP TABLE r_off AS SELECT ''::text AS row_j WHERE false;

    EXECUTE 'INSERT INTO r_on SELECT to_jsonb(t)::text FROM (' || q || ') t';
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'INSERT INTO r_off SELECT to_jsonb(t)::text FROM (' || q || ') t';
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

    FOR line IN EXECUTE 'EXPLAIN (ANALYZE) ' || q LOOP
        txt := txt || line || E'\n';
    END LOOP;
    dir_after := coalesce((regexp_match(txt, '([0-9]+) direct granules'))[1]::int, 0);
    res_after := coalesce((regexp_match(txt, '([0-9]+) residual granules'))[1]::int, 0);

    IF dir_after < 12 OR res_after > 0 THEN
        RAISE EXCEPTION 'Expected >=12 direct, 0 residual after out-of-window delete; got direct=% residual=%',
            dir_after, res_after;
    END IF;
    RAISE NOTICE 'after_delete_ok';
END $$;

DROP TABLE r_on, r_off, facts, maps;
DROP EXTENSION pg_sift;
