-- Selective parent predicates on unnest queries must decode child dictionary codes
-- only for surviving element runs (gr->runs), reporting Sparse Decodes > 0 on selective
-- granules and keeping exact bidirectional parity for both non-null and nullable child columns.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TEMP TABLE records (
    id int PRIMARY KEY,
    grp int NOT NULL,
    day date NOT NULL,
    doc jsonb NOT NULL
);

-- 8,192 rows across multiple granules, 6 dictionary-encoded items per row;
-- tag is always non-null, code is nullable on some elements.
INSERT INTO records
SELECT
    i,
    i % 16,
    date '2025-01-01' + ((i * 7) % 120),
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object('tag', 't' || (i % 12), 'code', CASE WHEN i % 5 = 0 THEN NULL ELSE 'c' || (i % 8) END, 'val', (i % 10)::float8),
            jsonb_build_object('tag', 't' || ((i + 1) % 12), 'code', 'c' || ((i + 1) % 8), 'val', ((i + 1) % 10)::float8),
            jsonb_build_object('tag', 't' || ((i + 2) % 12), 'code', CASE WHEN i % 7 = 0 THEN NULL ELSE 'c' || ((i + 2) % 8) END, 'val', ((i + 2) % 10)::float8),
            jsonb_build_object('tag', 't' || ((i + 3) % 12), 'code', 'c' || ((i + 3) % 8), 'val', ((i + 3) % 10)::float8),
            jsonb_build_object('tag', 't' || ((i + 4) % 12), 'code', 'c' || ((i + 4) % 8), 'val', ((i + 4) % 10)::float8),
            jsonb_build_object('tag', 't' || ((i + 5) % 12), 'code', 'c' || ((i + 5) % 8), 'val', ((i + 5) % 10)::float8)
        )
    )
FROM generate_series(1, 8192) i;

CREATE INDEX records_col ON records USING sift_col (id, grp, day, doc)
    WITH (
        paths = 'doc.items[]{tag astext, code astext, val float8}'
    );

VACUUM (ANALYZE) records;

CREATE TEMP TABLE checks (
    case_name text PRIMARY KEY,
    non_empty boolean,
    parity_ok boolean,
    used_sift boolean,
    sparse_ok boolean
);

CREATE PROCEDURE pg_temp.check_query(p_name text, p_where text, p_expect_sparse boolean) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        SELECT e->>'tag' AS tag, e->>'code' AS code, count(*) AS cnt, round(sum((e->>'val')::float8)::numeric, 4) AS sum_val
        FROM records r
        CROSS JOIN LATERAL jsonb_array_elements(r.doc['items']) AS e
        WHERE %s
        GROUP BY 1, 2
        ORDER BY 1 NULLS LAST, 2 NULLS LAST
    $q$, p_where);
    has_sift_opt boolean := current_setting('server_version_num')::int >= 180000;
    explain_opts text := CASE WHEN has_sift_opt
        THEN 'ANALYZE, BUFFERS, TIMING OFF, SIFT, FORMAT JSON'
        ELSE 'ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' END;
    j_pg jsonb;
    j_sift jsonb;
    n_rows bigint;
    d bigint;
    used boolean;
    sparse_cnt bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO j_pg;
    IF jsonb_path_exists(j_pg, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "records_col")') THEN
        RAISE EXCEPTION 'Reference unexpectedly accelerated for %', p_name;
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (' || explain_opts || ') CREATE TEMP TABLE got AS ' || q INTO j_sift;

    SELECT count(*) INTO n_rows FROM got;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;

    WITH RECURSIVE nodes(n) AS (
        SELECT j_sift->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        EXISTS (SELECT 1 FROM nodes WHERE n->>'Custom Plan Provider' = 'Sift Aggregate'),
        COALESCE(MAX((n->'Sift'->'Execution'->>'Sparse Decodes')::bigint), 0)
    INTO used, sparse_cnt
    FROM nodes;

    INSERT INTO checks VALUES (
        p_name,
        n_rows > 0,
        d = 0,
        used,
        CASE WHEN has_sift_opt THEN (CASE WHEN p_expect_sparse THEN sparse_cnt > 0 ELSE sparse_cnt = 0 END) ELSE true END
    );

    DROP TABLE wanted, got;
END $$;

CALL pg_temp.check_query('selective_parent', 'r.grp = 1 AND r.day BETWEEN date ''2025-02-01'' AND date ''2025-02-20''', true);
CALL pg_temp.check_query('dense_parent', 'r.day >= date ''2025-01-01''', false);

SELECT case_name, non_empty, parity_ok, used_sift, sparse_ok
FROM checks
ORDER BY case_name;
