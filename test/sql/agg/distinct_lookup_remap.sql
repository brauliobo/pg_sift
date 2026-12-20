SET client_min_messages = error;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;

CREATE TEMP TABLE dim_dlr (
    id int PRIMARY KEY,
    dtype text NOT NULL
);
INSERT INTO dim_dlr VALUES (1, 't1'), (2, 't2');

CREATE TEMP TABLE dim_map (
    dtype text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text NOT NULL,
    out_k2 text NOT NULL,
    tags text[] NOT NULL DEFAULT '{}'
);
CREATE UNIQUE INDEX dim_map_uk ON dim_map (dtype, k1, k2);
INSERT INTO dim_map VALUES
    ('t1', 'raw_a', 's1', 'MC', 'MS', '{}'),
    ('t1', 'raw_b', 's2', 'MC', 'MS', '{}'),
    ('t1', 'raw_c', 's3', 'MC2', 'MS2', '{}'),
    ('t2', 'raw_a', 's1', 'MC', 'MS', '{}'),
    ('t2', 'raw_b', 's2', 'MC', 'MS', '{}');

CREATE TEMP TABLE fact_dlr (
    id int PRIMARY KEY,
    dim_id int NOT NULL,
    ts timestamp NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO fact_dlr
SELECT
    g AS id,
    CASE WHEN g % 3 = 0 THEN 2 ELSE 1 END AS dim_id,
    timestamp '2025-01-01' + ((g % 20) || ' hours')::interval AS ts,
    CASE
        WHEN g % 10 = 0 THEN
            jsonb_build_object(
                'flag', '1',
                'items', jsonb_build_array(
                    jsonb_build_object('k1', 'raw_a', 'k2', 's1', 'tag', 'p', 'val', 4.0),
                    jsonb_build_object('k1', 'raw_b', 'k2', 's2', 'tag', 'q', 'val', 2.0)
                )
            )
        WHEN g % 2 = 0 THEN
            jsonb_build_object(
                'items', jsonb_build_array(
                    jsonb_build_object('k1', 'raw_a', 'k2', 's1', 'tag', 'p', 'val', 5.0),
                    jsonb_build_object('k1', 'raw_b', 'k2', 's2', 'tag', 'q', 'val', 3.0)
                )
            )
        ELSE
            jsonb_build_object(
                'items', jsonb_build_array(
                    jsonb_build_object('k1', 'raw_c', 'k2', 's3', 'tag', 'p', 'val', 4.5)
                )
            )
    END AS doc
FROM generate_series(1, 2000) AS g;

CREATE INDEX fact_dlr_col ON fact_dlr USING sift_col (id, dim_id, ts, doc)
WITH (
    paths = 'doc.flag astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'basic'
);
SELECT sift.maintain('fact_dlr_col') IS NOT NULL AS maintained;
VACUUM ANALYZE fact_dlr, dim_dlr, dim_map;

SET sift.enable_agg = on;

DO $$
DECLARE
    line text;
    saw_distinct_row_key boolean := false;
    saw_sift_agg boolean := false;
BEGIN
    FOR line IN EXPLAIN (VERBOSE, COSTS OFF)
        SELECT
            date_trunc('month', f.ts) AS mon,
            CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.k1 ELSE lm.out_k1 END AS out_k1,
            CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.k2 ELSE lm.out_k2 END AS out_k2,
            round(avg(x.val)::numeric, 4) AS avg_val,
            count(*) FILTER (WHERE x.tag = 'p') AS n_p,
            count(*) FILTER (WHERE x.tag = 'q') AS n_q,
            count(*) AS n_rows,
            count(DISTINCT f.id) AS n_distinct_id
        FROM fact_dlr f
        JOIN dim_dlr d ON d.id = f.dim_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS x(k1 text, k2 text, tag text, val float8)
        LEFT JOIN LATERAL (
            SELECT m.out_k1, m.out_k2
            FROM dim_map m
            WHERE m.dtype = d.dtype AND m.k1 = x.k1 AND m.k2 = x.k2 AND m.tags = '{}'
            LIMIT 1
        ) lm ON true
        WHERE x.val IS NOT NULL
          AND CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.k1 ELSE lm.out_k1 END IS NOT NULL
        GROUP BY 1, 2, 3
        ORDER BY 1, 2, 3
    LOOP
        IF line LIKE '%Custom Scan (Sift Aggregate)%' THEN
            saw_sift_agg := true;
        END IF;
        IF line LIKE '%Distinct Row Key:%' THEN
            saw_distinct_row_key := true;
        END IF;
    END LOOP;
    IF NOT saw_sift_agg THEN
        RAISE EXCEPTION 'expected Sift Aggregate plan';
    END IF;
    IF saw_distinct_row_key THEN
        RAISE EXCEPTION 'unexpected Distinct Row Key (SAGG_COUNT_ROWS) on remapped lookup';
    END IF;
END;
$$;

CREATE TEMP TABLE dlr_on AS
SELECT
    date_trunc('month', f.ts) AS mon,
    CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.k1 ELSE lm.out_k1 END AS out_k1,
    CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.k2 ELSE lm.out_k2 END AS out_k2,
    round(avg(x.val)::numeric, 4) AS avg_val,
    count(*) FILTER (WHERE x.tag = 'p') AS n_p,
    count(*) FILTER (WHERE x.tag = 'q') AS n_q,
    count(*) AS n_rows,
    count(DISTINCT f.id) AS n_distinct_id
FROM fact_dlr f
JOIN dim_dlr d ON d.id = f.dim_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS x(k1 text, k2 text, tag text, val float8)
LEFT JOIN LATERAL (
    SELECT m.out_k1, m.out_k2
    FROM dim_map m
    WHERE m.dtype = d.dtype AND m.k1 = x.k1 AND m.k2 = x.k2 AND m.tags = '{}'
    LIMIT 1
) lm ON true
WHERE x.val IS NOT NULL
  AND CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.k1 ELSE lm.out_k1 END IS NOT NULL
GROUP BY 1, 2, 3;

SET sift.enable_agg = off;
CREATE TEMP TABLE dlr_off AS
SELECT
    date_trunc('month', f.ts) AS mon,
    CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.k1 ELSE lm.out_k1 END AS out_k1,
    CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.k2 ELSE lm.out_k2 END AS out_k2,
    round(avg(x.val)::numeric, 4) AS avg_val,
    count(*) FILTER (WHERE x.tag = 'p') AS n_p,
    count(*) FILTER (WHERE x.tag = 'q') AS n_q,
    count(*) AS n_rows,
    count(DISTINCT f.id) AS n_distinct_id
FROM fact_dlr f
JOIN dim_dlr d ON d.id = f.dim_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS x(k1 text, k2 text, tag text, val float8)
LEFT JOIN LATERAL (
    SELECT m.out_k1, m.out_k2
    FROM dim_map m
    WHERE m.dtype = d.dtype AND m.k1 = x.k1 AND m.k2 = x.k2 AND m.tags = '{}'
    LIMIT 1
) lm ON true
WHERE x.val IS NOT NULL
  AND CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.k1 ELSE lm.out_k1 END IS NOT NULL
GROUP BY 1, 2, 3;

SELECT count(*) = 0 AS parity_ok
FROM (
    (SELECT * FROM dlr_on EXCEPT ALL SELECT * FROM dlr_off)
    UNION ALL
    (SELECT * FROM dlr_off EXCEPT ALL SELECT * FROM dlr_on)
) d;

DROP TABLE dlr_on, dlr_off, fact_dlr, dim_dlr, dim_map;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
