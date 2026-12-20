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

CREATE TEMP TABLE map_dlr (
    dtype text NOT NULL,
    cat text NOT NULL,
    sub text NOT NULL,
    mcat text NOT NULL,
    msub text NOT NULL,
    tags text[] NOT NULL DEFAULT '{}'
);
CREATE UNIQUE INDEX map_dlr_uk ON map_dlr (dtype, cat, sub);
INSERT INTO map_dlr VALUES
    ('t1', 'raw_a', 'sub_1', 'MC', 'MS', '{}'),
    ('t1', 'raw_b', 'sub_2', 'MC', 'MS', '{}'),
    ('t1', 'raw_c', 'sub_3', 'MC2', 'MS2', '{}'),
    ('t2', 'raw_a', 'sub_1', 'MC', 'MS', '{}'),
    ('t2', 'raw_b', 'sub_2', 'MC', 'MS', '{}');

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
                    jsonb_build_object('cat', 'raw_a', 'sub', 'sub_1', 'polarity', 'pos', 'score', 4.0),
                    jsonb_build_object('cat', 'raw_b', 'sub', 'sub_2', 'polarity', 'neg', 'score', 2.0)
                )
            )
        WHEN g % 2 = 0 THEN
            jsonb_build_object(
                'items', jsonb_build_array(
                    jsonb_build_object('cat', 'raw_a', 'sub', 'sub_1', 'polarity', 'pos', 'score', 5.0),
                    jsonb_build_object('cat', 'raw_b', 'sub', 'sub_2', 'polarity', 'neg', 'score', 3.0)
                )
            )
        ELSE
            jsonb_build_object(
                'items', jsonb_build_array(
                    jsonb_build_object('cat', 'raw_c', 'sub', 'sub_3', 'polarity', 'pos', 'score', 4.5)
                )
            )
    END AS doc
FROM generate_series(1, 2000) AS g;

CREATE INDEX fact_dlr_col ON fact_dlr USING sift_col (id, dim_id, ts, doc)
WITH (
    paths = 'doc.flag astext, doc.items[]{cat astext, sub astext, polarity astext, score float8}',
    preagg = 'basic'
);
SELECT sift.maintain('fact_dlr_col') IS NOT NULL AS maintained;
VACUUM ANALYZE fact_dlr, dim_dlr, map_dlr;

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
            CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.cat ELSE lm.mcat END AS out_cat,
            CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.sub ELSE lm.msub END AS out_sub,
            round(avg(x.score)::numeric, 4) AS avg_score,
            count(*) FILTER (WHERE x.polarity = 'pos') AS n_pos,
            count(*) FILTER (WHERE x.polarity = 'neg') AS n_neg,
            count(*) AS n_rows,
            count(DISTINCT f.id) AS n_distinct_id
        FROM fact_dlr f
        JOIN dim_dlr d ON d.id = f.dim_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS x(cat text, sub text, polarity text, score float8)
        LEFT JOIN LATERAL (
            SELECT m.mcat, m.msub
            FROM map_dlr m
            WHERE m.dtype = d.dtype AND m.cat = x.cat AND m.sub = x.sub AND m.tags = '{}'
            LIMIT 1
        ) lm ON true
        WHERE x.score IS NOT NULL
          AND CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.cat ELSE lm.mcat END IS NOT NULL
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
    CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.cat ELSE lm.mcat END AS out_cat,
    CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.sub ELSE lm.msub END AS out_sub,
    round(avg(x.score)::numeric, 4) AS avg_score,
    count(*) FILTER (WHERE x.polarity = 'pos') AS n_pos,
    count(*) FILTER (WHERE x.polarity = 'neg') AS n_neg,
    count(*) AS n_rows,
    count(DISTINCT f.id) AS n_distinct_id
FROM fact_dlr f
JOIN dim_dlr d ON d.id = f.dim_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS x(cat text, sub text, polarity text, score float8)
LEFT JOIN LATERAL (
    SELECT m.mcat, m.msub
    FROM map_dlr m
    WHERE m.dtype = d.dtype AND m.cat = x.cat AND m.sub = x.sub AND m.tags = '{}'
    LIMIT 1
) lm ON true
WHERE x.score IS NOT NULL
  AND CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.cat ELSE lm.mcat END IS NOT NULL
GROUP BY 1, 2, 3;

SET sift.enable_agg = off;
CREATE TEMP TABLE dlr_off AS
SELECT
    date_trunc('month', f.ts) AS mon,
    CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.cat ELSE lm.mcat END AS out_cat,
    CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.sub ELSE lm.msub END AS out_sub,
    round(avg(x.score)::numeric, 4) AS avg_score,
    count(*) FILTER (WHERE x.polarity = 'pos') AS n_pos,
    count(*) FILTER (WHERE x.polarity = 'neg') AS n_neg,
    count(*) AS n_rows,
    count(DISTINCT f.id) AS n_distinct_id
FROM fact_dlr f
JOIN dim_dlr d ON d.id = f.dim_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS x(cat text, sub text, polarity text, score float8)
LEFT JOIN LATERAL (
    SELECT m.mcat, m.msub
    FROM map_dlr m
    WHERE m.dtype = d.dtype AND m.cat = x.cat AND m.sub = x.sub AND m.tags = '{}'
    LIMIT 1
) lm ON true
WHERE x.score IS NOT NULL
  AND CASE WHEN jsonb_exists(f.doc, 'flag') THEN x.cat ELSE lm.mcat END IS NOT NULL
GROUP BY 1, 2, 3;

SELECT count(*) = 0 AS parity_ok
FROM (
    (SELECT * FROM dlr_on EXCEPT ALL SELECT * FROM dlr_off)
    UNION ALL
    (SELECT * FROM dlr_off EXCEPT ALL SELECT * FROM dlr_on)
) d;

DROP TABLE dlr_on, dlr_off, fact_dlr, dim_dlr, map_dlr;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
