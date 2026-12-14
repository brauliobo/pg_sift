-- Capability #2: Post-preagg rollup for joined & array-expanded entity dimensions.
-- Reads per-entity cells from sift_preagg first, then joins/expands dim_a
-- attributes or tags on the aggregated cells rather than bypassing preagg.
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE dim_a (
    id      int4 PRIMARY KEY,
    region  text NOT NULL,
    tags    text[] NOT NULL
);

INSERT INTO dim_a
SELECT g,
       CASE g % 3 WHEN 0 THEN 'north' WHEN 1 THEN 'south' ELSE 'west' END,
       ARRAY['t' || (g % 4), 't' || ((g + 1) % 4)]
FROM generate_series(1, 16) g;

CREATE TEMP TABLE facts (
    id          int4 NOT NULL,
    dim_a_id    int4 NOT NULL,
    event_date  date NOT NULL,
    value_num   int4 NOT NULL,
    deleted_at  timestamptz
);

INSERT INTO facts
SELECT g,
       (g % 16) + 1,
       DATE '2025-01-01' + (g % 90),
       (g * 13) % 50,
       CASE WHEN g % 50 = 0 THEN TIMESTAMPTZ '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 4096) g;

CREATE INDEX facts_col ON facts USING sift_col (dim_a_id, event_date, value_num, deleted_at)
    WHERE deleted_at IS NULL;
CREATE INDEX facts_preagg ON facts USING sift_preagg (dim_a_id, event_date) INCLUDE (value_num)
    WITH (measures = 'count(*), sum(value_num)', granularity = 'granule', base = 'facts_col')
    WHERE deleted_at IS NULL;
ANALYZE dim_a;
ANALYZE facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 2a. Joined dimension rollup (GROUP BY dim_a.region)
SELECT pg_temp.check_parity($$
    SELECT d.region, date_trunc('month', f.event_date::timestamp) AS m, count(*), sum(f.value_num)
    FROM facts f
    JOIN dim_a d ON d.id = f.dim_a_id
    WHERE f.deleted_at IS NULL
    GROUP BY 1, 2
    ORDER BY 1, 2
$$) AS joined_rollup_parity;

-- 2b. Filtered joined dimension rollup
SELECT pg_temp.check_parity($$
    SELECT d.region, count(*), sum(f.value_num)
    FROM facts f
    JOIN dim_a d ON d.id = f.dim_a_id
    WHERE f.deleted_at IS NULL AND d.region = 'north'
    GROUP BY 1
    ORDER BY 1
$$) AS filtered_joined_parity;

-- 2c. Array-expanded entity dimension (UNNEST(dim_a.tags))
SELECT pg_temp.check_parity($$
    SELECT t.tag, count(*), sum(f.value_num)
    FROM facts f
    JOIN dim_a d ON d.id = f.dim_a_id
    CROSS JOIN LATERAL unnest(d.tags) AS t(tag)
    WHERE f.deleted_at IS NULL
    GROUP BY 1
    ORDER BY 1
$$) AS unnest_dim_parity;

-- 2d. Plan check: joined dimension rollup should engage sift_preagg
SELECT (p ~ 'Sift.*Aggregate') AS uses_sift_agg,
       (p ~ 'facts_preagg|Pre-Agg') AS uses_preagg
FROM (
    SELECT pg_temp.plan_json($$
        SELECT d.region, date_trunc('month', f.event_date::timestamp) AS m, count(*), sum(f.value_num)
        FROM facts f
        JOIN dim_a d ON d.id = f.dim_a_id
        WHERE f.deleted_at IS NULL
        GROUP BY 1, 2
    $$) AS p
) q;
