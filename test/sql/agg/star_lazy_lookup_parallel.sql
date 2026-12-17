-- Wave 9 Track 3B (T3-4, T3-6, T3-7, T3-8):
-- T3-4: Parallel star lazy lookup + unchanged shared lookup reuse on parameterized rescans
-- T3-6: Range-batched sorted B-tree scans for clustered misses
-- T3-7: Index-ordered first-row lookup + broadened LATERAL / DISTINCT ON shapes on high-duplicate keys
-- T3-8: Bounded lazy lookup negative/miss cache memory against work_mem budget
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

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

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j;
END $$;

-- Recursive helper to find first plan node matching a given field/value
CREATE OR REPLACE FUNCTION pg_temp.find_node(p jsonb, key_name text, val text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE
    child jsonb;
    found jsonb;
BEGIN
    IF p IS NULL THEN
        RETURN NULL;
    END IF;
    IF p->>key_name = val THEN
        RETURN p;
    END IF;
    IF p ? 'Plans' THEN
        FOR child IN SELECT jsonb_array_elements(p->'Plans') LOOP
            found := pg_temp.find_node(child, key_name, val);
            IF found IS NOT NULL THEN
                RETURN found;
            END IF;
        END LOOP;
    END IF;
    RETURN NULL;
END $$;

-- ============================================================================
-- Fixture tables (purely synthetic, domain-neutral)
-- ============================================================================
CREATE TEMP TABLE t_dim_lookup (
    id       int4 PRIMARY KEY,
    k_int    int4 NOT NULL,
    k_str    text NOT NULL,
    bucket   text NOT NULL,
    ord_col  int4 NOT NULL,
    pad      text NOT NULL
);

INSERT INTO t_dim_lookup
SELECT g,
       g,
       'key_' || lpad(g::text, 6, '0'),
       'b_' || (g % 7),
       (g * 19) % 100,
       repeat('x', 80)
FROM generate_series(1, 5000) g;

CREATE INDEX t_dim_lookup_kint_idx ON t_dim_lookup (k_int, ord_col);
CREATE INDEX t_dim_lookup_kstr_idx ON t_dim_lookup (k_str, ord_col);
ANALYZE t_dim_lookup;

CREATE TEMP TABLE t_dim_small (
    id    int4 PRIMARY KEY,
    label text NOT NULL
);

INSERT INTO t_dim_small
SELECT g, 'lbl_' || (g % 10)
FROM generate_series(1, 200) g;
ANALYZE t_dim_small;

-- Regular (non-temp) tables for parallel worker tests (PostgreSQL disables parallel on TEMP tables)
CREATE TABLE w9_t3b_fact_par (
    id      int4 NOT NULL,
    grp     int4 NOT NULL,
    k_int   int4 NOT NULL,
    dim_id  int4 NOT NULL,
    bucket  int4 NOT NULL,
    val     int4 NOT NULL
);

INSERT INTO w9_t3b_fact_par
SELECT g,
       g % 10,
       ((g * 17) % 200) + 1,
       ((g * 13) % 200) + 1,
       g % 40,
       (g % 25) + 1
FROM generate_series(1, 16000) g;

CREATE INDEX w9_t3b_fact_par_col ON w9_t3b_fact_par USING sift_col (grp, k_int, dim_id, bucket, val);
ANALYZE w9_t3b_fact_par;

CREATE TABLE w9_t3b_dim_par (
    id      int4 PRIMARY KEY,
    k_int   int4 NOT NULL,
    bucket  text NOT NULL,
    ord_col int4 NOT NULL,
    pad     text NOT NULL
);

INSERT INTO w9_t3b_dim_par
SELECT g, g, 'b_' || (g % 7), (g * 23) % 100, repeat('p', 80)
FROM generate_series(1, 5000) g;

CREATE INDEX w9_t3b_dim_par_kint_idx ON w9_t3b_dim_par (k_int, ord_col);
ANALYZE w9_t3b_dim_par;

CREATE TABLE w9_t3b_dim_small (
    id    int4 PRIMARY KEY,
    label text NOT NULL
);

INSERT INTO w9_t3b_dim_small
SELECT g, 'lbl_' || (g % 10)
FROM generate_series(1, 200) g;
ANALYZE w9_t3b_dim_small;

-- ============================================================================
-- T3-4a: Parallel star lazy lookup (0 workers vs 2 workers)
-- ============================================================================
SET max_parallel_workers_per_gather = 0;
SELECT pg_temp.check_parity($$
    SELECT COALESCE(lk.bucket, 'none') AS b, count(*) AS cnt, sum(f.val) AS s
    FROM w9_t3b_fact_par f
    LEFT JOIN LATERAL (
        SELECT d.bucket
        FROM w9_t3b_dim_par d
        WHERE d.k_int = f.k_int
        ORDER BY d.ord_col ASC
        LIMIT 1
    ) lk ON true
    WHERE f.bucket = 1
    GROUP BY 1
    ORDER BY 1
$$) AS t3_4_serial_parity;

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

SELECT pg_temp.check_parity($$
    SELECT COALESCE(lk.bucket, 'none') AS b, count(*) AS cnt, sum(f.val) AS s
    FROM w9_t3b_fact_par f
    LEFT JOIN LATERAL (
        SELECT d.bucket
        FROM w9_t3b_dim_par d
        WHERE d.k_int = f.k_int
        ORDER BY d.ord_col ASC
        LIMIT 1
    ) lk ON true
    WHERE f.bucket = 1
    GROUP BY 1
    ORDER BY 1
$$) AS t3_4_parallel_parity;

-- Verify parallel lazy lookup does NOT eagerly materialize all 5000 rows into shared DSM
WITH j AS (
    SELECT pg_temp.plan_json($$
        SELECT COALESCE(lk.bucket, 'none') AS b, count(*) AS cnt, sum(f.val) AS s
        FROM w9_t3b_fact_par f
        LEFT JOIN LATERAL (
            SELECT d.bucket
            FROM w9_t3b_dim_par d
            WHERE d.k_int = f.k_int
            ORDER BY d.ord_col ASC
            LIMIT 1
        ) lk ON true
        WHERE f.bucket = 1
        GROUP BY 1
    $$) AS plan
),
agg AS (
    SELECT pg_temp.find_node(plan->0->'Plan', 'Custom Plan Provider', 'Sift Aggregate') AS n FROM j
)
SELECT n IS NOT NULL AS has_sift_agg,
       COALESCE((n->>'Lookup Rows Shared')::bigint, 0) = 0 AS lazy_not_materialized
FROM agg;

-- ============================================================================
-- T3-4b: Parameterized rescan reuses unchanged shared DSM lookup tables
-- ============================================================================
SELECT pg_temp.check_parity($$
    SELECT p.b, r.label, r.cnt
    FROM (VALUES (1), (2), (3)) AS p(b)
    CROSS JOIN LATERAL (
        SELECT d.label, count(*) AS cnt
        FROM w9_t3b_fact_par f
        JOIN w9_t3b_dim_small d ON d.id = f.dim_id
        WHERE f.bucket = p.b
        GROUP BY d.label
    ) r
    ORDER BY 1, 2
$$) AS t3_4_rescan_parity;

WITH j AS (
    SELECT pg_temp.plan_json($$
        SELECT p.b, r.label, r.cnt
        FROM (VALUES (1), (2), (3)) AS p(b)
        CROSS JOIN LATERAL (
            SELECT d.label, count(*) AS cnt
            FROM w9_t3b_fact_par f
            JOIN w9_t3b_dim_small d ON d.id = f.dim_id
            WHERE f.bucket = p.b
            GROUP BY d.label
        ) r
    $$) AS plan
),
dim_scan AS (
    SELECT pg_temp.find_node(plan->0->'Plan', 'Relation Name', 'w9_t3b_dim_small') AS n FROM j
)
SELECT n IS NOT NULL AS has_dim_scan,
       (n->>'Actual Loops')::int <= 1 AS dim_reused_across_rescans
FROM dim_scan;

RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
RESET min_parallel_index_scan_size;

-- ============================================================================
-- T3-6: Range-batched sorted B-tree scan for clustered misses
-- ============================================================================
CREATE TEMP TABLE t_fact_miss (
    id    int4 NOT NULL,
    k_int int4 NOT NULL,
    val   int4 NOT NULL
);

-- 200 clustered missing keys (100001..100200) + 20 matching keys (1..20)
INSERT INTO t_fact_miss
SELECT g,
       CASE WHEN g <= 200 THEN 100000 + g ELSE (g - 200) END,
       g % 17
FROM generate_series(1, 220) g;

CREATE INDEX t_fact_miss_col ON t_fact_miss USING sift_col (k_int, val);
ANALYZE t_fact_miss;

SELECT pg_temp.check_parity($$
    SELECT COALESCE(lk.bucket, 'miss') AS b, count(*) AS cnt, sum(f.val) AS s
    FROM t_fact_miss f
    LEFT JOIN LATERAL (
        SELECT d.bucket
        FROM t_dim_lookup d
        WHERE d.k_int = f.k_int
        ORDER BY d.ord_col ASC
        LIMIT 1
    ) lk ON true
    GROUP BY 1
    ORDER BY 1
$$) AS t3_6_clustered_miss_parity;

WITH j AS (
    SELECT pg_temp.plan_json($$
        SELECT COALESCE(lk.bucket, 'miss') AS b, count(*) AS cnt, sum(f.val) AS s
        FROM t_fact_miss f
        LEFT JOIN LATERAL (
            SELECT d.bucket
            FROM t_dim_lookup d
            WHERE d.k_int = f.k_int
            ORDER BY d.ord_col ASC
            LIMIT 1
        ) lk ON true
        GROUP BY 1
    $$) AS plan
),
ix AS (
    SELECT pg_temp.find_node(plan->0->'Plan', 'Index Name', 't_dim_lookup_kint_idx') AS n FROM j
)
SELECT n IS NOT NULL AS used_btree_idx,
       (n->>'Actual Loops')::int <= 5 AS clustered_rescans_reduced
FROM ix;

-- ============================================================================
-- T3-7: Ordered first-row lookup on high-duplicate keys + broadened shapes
-- ============================================================================
CREATE TEMP TABLE t_dim_dups (
    id      int4 PRIMARY KEY,
    k_int   int4 NOT NULL,
    ord_col int4 NOT NULL,
    tag     text NOT NULL,
    pad     text NOT NULL
);

-- 40 keys x 150 duplicates each = 6000 rows
INSERT INTO t_dim_dups
SELECT g,
       ((g - 1) % 40) + 1,
       (g * 37) % 10000,
       't_' || (g % 9),
       repeat('d', 80)
FROM generate_series(1, 6000) g;

-- First index lacks ord_col; second index orders (k_int, ord_col)
CREATE INDEX t_dim_dups_k_only_idx ON t_dim_dups (k_int);
CREATE INDEX t_dim_dups_k_ord_idx ON t_dim_dups (k_int, ord_col);
ANALYZE t_dim_dups;

CREATE TEMP TABLE t_fact_dups (
    id    int4 NOT NULL,
    k_int int4 NOT NULL,
    val   int4 NOT NULL
);

INSERT INTO t_fact_dups
SELECT g, ((g * 7) % 25) + 1, (g % 11) + 1
FROM generate_series(1, 300) g;

CREATE INDEX t_fact_dups_col ON t_fact_dups USING sift_col (k_int, val);
ANALYZE t_fact_dups;

-- DISTINCT ON with DESC tie-breaker: must pick t_dim_dups_k_ord_idx backward and stop at first row
SELECT pg_temp.check_parity($$
    SELECT COALESCE(d.tag, 'none') AS tag, count(*) AS cnt, sum(f.val) AS s
    FROM t_fact_dups f
    LEFT JOIN (
        SELECT DISTINCT ON (k_int) k_int, tag
        FROM t_dim_dups
        ORDER BY k_int, ord_col DESC
    ) d ON d.k_int = f.k_int
    GROUP BY 1
    ORDER BY 1
$$) AS t3_7_distinct_on_parity;

-- LATERAL ORDER BY ... LIMIT 1 on high-duplicate keys
SELECT pg_temp.check_parity($$
    SELECT COALESCE(lk.tag, 'none') AS tag, count(*) AS cnt, sum(f.val) AS s
    FROM t_fact_dups f
    LEFT JOIN LATERAL (
        SELECT d.tag
        FROM t_dim_dups d
        WHERE d.k_int = f.k_int
        ORDER BY d.ord_col DESC
        LIMIT 1
    ) lk ON true
    GROUP BY 1
    ORDER BY 1
$$) AS t3_7_lateral_parity;

-- Verify DISTINCT ON did not scan all 6000 rows of t_dim_dups
WITH j AS (
    SELECT pg_temp.plan_json($$
        SELECT COALESCE(d.tag, 'none') AS tag, count(*) AS cnt, sum(f.val) AS s
        FROM t_fact_dups f
        LEFT JOIN (
            SELECT DISTINCT ON (k_int) k_int, tag
            FROM t_dim_dups
            ORDER BY k_int, ord_col DESC
        ) d ON d.k_int = f.k_int
        GROUP BY 1
    $$) AS plan
),
agg AS (
    SELECT pg_temp.find_node(plan->0->'Plan', 'Custom Plan Provider', 'Sift Aggregate') AS n FROM j
)
SELECT n IS NOT NULL AS has_sift_agg,
       COALESCE((n->>'Lookup Rows Read')::bigint, 0) = 0 AS lazy_skipped_full_dim_scan
FROM agg;

-- ============================================================================
-- T3-8: Bounded negative/miss cache memory against work_mem budget
-- ============================================================================
CREATE TEMP TABLE t_fact_highmiss (
    id    int4 NOT NULL,
    k_str text NOT NULL,
    val   int4 NOT NULL
);

INSERT INTO t_fact_highmiss
SELECT g,
       'miss_' || repeat('z', 48) || lpad(g::text, 6, '0'),
       (g % 13) + 1
FROM generate_series(1, 6000) g;

CREATE INDEX t_fact_highmiss_col ON t_fact_highmiss USING sift_col (k_str, val);
ANALYZE t_fact_highmiss;

SET work_mem = '1MB';

SELECT pg_temp.check_parity($$
    SELECT COALESCE(lk.bucket, 'miss') AS b, count(*) AS cnt, sum(f.val) AS s
    FROM t_fact_highmiss f
    LEFT JOIN LATERAL (
        SELECT d.bucket
        FROM t_dim_lookup d
        WHERE d.k_str = f.k_str
        ORDER BY d.ord_col ASC
        LIMIT 1
    ) lk ON true
    WHERE f.val <= 10
    GROUP BY 1
    ORDER BY 1
$$) AS t3_8_highmiss_parity;

WITH j AS (
    SELECT pg_temp.plan_json($$
        SELECT COALESCE(lk.bucket, 'miss') AS b, count(*) AS cnt, sum(f.val) AS s
        FROM t_fact_highmiss f
        LEFT JOIN LATERAL (
            SELECT d.bucket
            FROM t_dim_lookup d
            WHERE d.k_str = f.k_str
            ORDER BY d.ord_col ASC
            LIMIT 1
        ) lk ON true
        WHERE f.val <= 10
        GROUP BY 1
    $$) AS plan
),
agg AS (
    SELECT pg_temp.find_node(plan->0->'Plan', 'Custom Plan Provider', 'Sift Aggregate') AS n FROM j
)
SELECT n IS NOT NULL AS has_sift_agg,
       (n->'Sift'->'I/O and Memory'->>'Peak Memory')::bigint > 0 AS tracked_peak_mem,
       (n->'Sift'->'I/O and Memory'->>'Peak Memory')::bigint < 2097152 AS miss_cache_bounded
FROM agg;

RESET work_mem;

DROP TABLE w9_t3b_fact_par, w9_t3b_dim_par, w9_t3b_dim_small;
DROP TABLE t_dim_lookup, t_dim_small, t_fact_miss, t_dim_dups, t_fact_dups, t_fact_highmiss;
DROP EXTENSION pg_sift;
