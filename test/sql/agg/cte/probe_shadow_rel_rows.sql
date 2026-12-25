-- Re-using a cached probe-once shadow RelOptInfo across examine_variable()
-- calls must refresh mutable fields (notably rel->rows, populated after the
-- first call inside set_baserel_size_estimates()) so later join/group
-- selectivity estimates do not see shadow->rows == 0 and collapse to rows=1.

SET client_min_messages = warning;
LOAD 'pg_sift';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET random_page_cost = 4;
SET seq_page_cost = 1;

CREATE SCHEMA probe_shadow_rel_rows;
SET search_path = probe_shadow_rel_rows, public;

CREATE UNLOGGED TABLE ents (
    id int PRIMARY KEY,
    band int NOT NULL,
    grp int NOT NULL
);
INSERT INTO ents SELECT i, i % 16, i % 5 FROM generate_series(1, 4096) i;

CREATE UNLOGGED TABLE members (
    grp_id int NOT NULL,
    k1 int NOT NULL,
    PRIMARY KEY (grp_id, k1)
);
INSERT INTO members
SELECT 1, i FROM generate_series(1, 4096) i WHERE i % 2 = 0
UNION ALL
SELECT 2, i FROM generate_series(1, 4096) i WHERE i % 2 = 1;

CREATE UNLOGGED TABLE facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    d date NOT NULL,
    val int NOT NULL
);
INSERT INTO facts
SELECT i,
       1 + (i % 4096),
       DATE '2024-01-01' + (i % 365),
       (i % 19) + 1
FROM generate_series(1, 80000) i; -- 80k rows span enough heap pages and granules for Sift to beat the B-tree probe once shadow->rows is refreshed

CREATE INDEX facts_k1_d ON facts (k1, d);
VACUUM (FREEZE, ANALYZE) ents, members, facts;

CREATE INDEX facts_col ON facts USING sift_col (id, k1, d, val)
    WITH (key_order = 'k1, d', preagg = 'off');

SELECT $q$
    WITH chosen AS MATERIALIZED (
        SELECT e.id, e.grp
        FROM ents e
        WHERE e.band = 2
          AND e.id IN (SELECT k1 FROM members WHERE grp_id = 1)
    ),
    base AS NOT MATERIALIZED (
        SELECT 1 AS arm, f.k1, c.grp, f.val
        FROM facts f
        JOIN chosen c ON c.id = f.k1
        WHERE f.d BETWEEN DATE '2024-02-01' AND DATE '2024-03-15'
        UNION ALL
        SELECT 2 AS arm, f.k1, c.grp, f.val
        FROM facts f
        JOIN chosen c ON c.id = f.k1
        WHERE f.d BETWEEN DATE '2024-05-01' AND DATE '2024-06-15'
        UNION ALL
        SELECT 3 AS arm, f.k1, c.grp, f.val
        FROM facts f
        JOIN chosen c ON c.id = f.k1
        WHERE f.d BETWEEN DATE '2024-08-01' AND DATE '2024-09-15'
    )
    SELECT arm, grp, count(*) AS n, count(DISTINCT k1) AS ks, sum(val) AS total
    FROM base
    GROUP BY 1, 2
    ORDER BY 1, 2
$q$ AS q \gset

CREATE TEMP TABLE res_on (arm int, grp int, n bigint, ks bigint, total bigint);
CREATE TEMP TABLE res_off (arm int, grp int, n bigint, ks bigint, total bigint);

SET sift.enable_agg = on;
INSERT INTO res_on :q;
SET sift.enable_agg = off;
INSERT INTO res_off :q;
SET sift.enable_agg = on;

SELECT count(*) = 0 AS parity_ok FROM (
    (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
    UNION ALL
    (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;

SELECT count(*) AS out_rows, sum(n) AS total_facts FROM res_on;

DO $$
DECLARE
    p jsonb;
    has_sift boolean;
BEGIN
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || $q$
        WITH chosen AS MATERIALIZED (
            SELECT e.id, e.grp
            FROM ents e
            WHERE e.band = 2
              AND e.id IN (SELECT k1 FROM members WHERE grp_id = 1)
        ),
        base AS NOT MATERIALIZED (
            SELECT 1 AS arm, f.k1, c.grp, f.val
            FROM facts f
            JOIN chosen c ON c.id = f.k1
            WHERE f.d BETWEEN DATE '2024-02-01' AND DATE '2024-03-15'
            UNION ALL
            SELECT 2 AS arm, f.k1, c.grp, f.val
            FROM facts f
            JOIN chosen c ON c.id = f.k1
            WHERE f.d BETWEEN DATE '2024-05-01' AND DATE '2024-06-15'
            UNION ALL
            SELECT 3 AS arm, f.k1, c.grp, f.val
            FROM facts f
            JOIN chosen c ON c.id = f.k1
            WHERE f.d BETWEEN DATE '2024-08-01' AND DATE '2024-09-15'
        )
        SELECT arm, grp, count(*) AS n, count(DISTINCT k1) AS ks, sum(val) AS total
        FROM base
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$ INTO p;

    has_sift := jsonb_path_exists(p, 'strict $.** ? (exists(@."Custom Plan Provider"))');
    IF NOT has_sift THEN
        RAISE EXCEPTION 'Expected Sift plan to win (shadow rel->rows must not collapse to 1)';
    END IF;
END $$;

DROP TABLE res_on, res_off;
DROP SCHEMA probe_shadow_rel_rows CASCADE;
