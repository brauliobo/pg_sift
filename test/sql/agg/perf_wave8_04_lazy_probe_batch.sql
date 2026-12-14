-- Capability #4 (+ P0 sk_attno crash fix):
-- 1) Permuted composite B-tree index in lazy lookup MUST order ScanKeys by sk_attno
--    (no "ERROR: btree index keys must be ordered by attribute").
-- 2) Batched deduplicated & sorted B-tree probing + query-wide shared lookup cache
--    across sibling aggregate nodes with 100% parity.
CREATE EXTENSION IF NOT EXISTS pg_sift;

-- Lookup table large enough to trigger lazy B-tree probing (LAZY_MIN_TUPLES = 1000, LAZY_MIN_PAGES = 16)
CREATE TEMP TABLE dim_b (
    id        int4 PRIMARY KEY,
    key_a     int4 NOT NULL,
    key_b     text NOT NULL,
    bucket    text NOT NULL,
    priority  int4 NOT NULL,
    pad       text NOT NULL
);

INSERT INTO dim_b
SELECT g,
       (g % 250) + 1,
       'k_' || lpad(((g / 250) % 20)::text, 2, '0'),
       'b_' || (g % 7),
       (g * 19) % 100,
       repeat('x', 80)
FROM generate_series(1, 5000) g;

-- Intentionally PERMUTED composite B-tree: (key_b, key_a) while query joins ON (key_a, key_b)
CREATE INDEX dim_b_permuted_idx ON dim_b (key_b, key_a, priority);
ANALYZE dim_b;

CREATE TEMP TABLE facts (
    id        int4 NOT NULL,
    dim_a_id  int4 NOT NULL,
    code      text NOT NULL,
    value_num int4 NOT NULL
);

-- Unsorted, duplicate probe keys (512 rows -> well below dim_b.reltuples/4 so lazy mode triggers)
INSERT INTO facts
SELECT g,
       ((g * 37) % 40) + 1,
       'k_' || lpad((((g * 11) % 8))::text, 2, '0'),
       (g % 25) + 1
FROM generate_series(1, 512) g;

CREATE INDEX facts_col ON facts USING sift_col (dim_a_id, code, value_num);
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

-- 4a. Permuted composite B-tree lazy lookup (P0 sk_attno crash regression)
SELECT pg_temp.check_parity($$
    SELECT COALESCE(lk.bucket, 'none') AS bucket, count(*) AS cnt, sum(f.value_num) AS total
    FROM facts f
    LEFT JOIN LATERAL (
        SELECT b.bucket
        FROM dim_b b
        WHERE b.key_a = f.dim_a_id AND b.key_b = f.code
        ORDER BY b.priority ASC
        LIMIT 1
    ) lk ON true
    GROUP BY 1
    ORDER BY 1
$$) AS permuted_lazy_probe_parity;

-- 4b. Two sibling aggregate branches probing the same dim_b lookup (query-wide shared cache)
SELECT pg_temp.check_parity($$
    WITH arm1 AS (
        SELECT COALESCE(lk.bucket, 'none') AS bucket, count(*) AS cnt
        FROM facts f
        LEFT JOIN LATERAL (
            SELECT b.bucket
            FROM dim_b b
            WHERE b.key_a = f.dim_a_id AND b.key_b = f.code
            ORDER BY b.priority ASC
            LIMIT 1
        ) lk ON true
        WHERE f.value_num <= 12
        GROUP BY 1
    ),
    arm2 AS (
        SELECT COALESCE(lk.bucket, 'none') AS bucket, sum(f.value_num) AS total
        FROM facts f
        LEFT JOIN LATERAL (
            SELECT b.bucket
            FROM dim_b b
            WHERE b.key_a = f.dim_a_id AND b.key_b = f.code
            ORDER BY b.priority ASC
            LIMIT 1
        ) lk ON true
        WHERE f.value_num > 12
        GROUP BY 1
    )
    SELECT COALESCE(a1.bucket, a2.bucket) AS bucket, COALESCE(a1.cnt, 0) AS cnt, COALESCE(a2.total, 0) AS total
    FROM arm1 a1
    FULL JOIN arm2 a2 ON a1.bucket = a2.bucket
    ORDER BY 1
$$) AS shared_lazy_cache_parity;
