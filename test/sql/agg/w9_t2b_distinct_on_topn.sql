-- Wave 9 Track 2B (T2-11): Unified DISTINCT ON + Top-N pushdown (single table and joins).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE w9_t2b_dim (
    id int PRIMARY KEY,
    band int NOT NULL,
    tag text NOT NULL
);
INSERT INTO w9_t2b_dim
SELECT g, g % 5, 'tag_' || g
FROM generate_series(1, 60) g;

CREATE TABLE w9_t2b_fact (
    id int NOT NULL,
    grp int,
    dim_id int NOT NULL,
    flag int NOT NULL,
    val int
);
INSERT INTO w9_t2b_fact
SELECT g,
       CASE WHEN g % 97 = 0 THEN NULL ELSE g % 40 END,
       1 + (g % 60),
       1 + (g % 3),
       CASE WHEN g % 31 = 0 THEN NULL ELSE (g * 29) % 1000 END
FROM generate_series(1, 8000) g;

CREATE INDEX w9_t2b_fact_col ON w9_t2b_fact USING sift_col (id, grp, dim_id, flag, val);
VACUUM (FREEZE, ANALYZE) w9_t2b_fact, w9_t2b_dim;

CREATE FUNCTION pg_temp.check_don(q text)
RETURNS TABLE (pushed bool, has_bound bool, no_pg_sort bool, parity bool) LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    ptxt text;
    d bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO p;
    ptxt := p::text;
    pushed := (ptxt ~ '"Custom Plan Provider": "Sift (Distinct On|Window|Ordered Scan|Aggregate|Top-N)"');
    has_bound := (ptxt ~ '"Worker Row Bound":');
    no_pg_sort := NOT (ptxt ~ '"Node Type": "(Incremental )?Sort"');
    EXECUTE 'CREATE TEMP TABLE _d_sift ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _d_pg ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _d_sift EXCEPT ALL SELECT * FROM _d_pg)
        UNION ALL
        (SELECT * FROM _d_pg EXCEPT ALL SELECT * FROM _d_sift)
    ) x;
    parity := (d = 0);
    DROP TABLE _d_sift, _d_pg;
    RETURN NEXT;
END $$;

-- 1. Single-table DISTINCT ON + ORDER BY ... LIMIT (with bounded Top-N sort)
SELECT 'single_limit' AS tag, (pg_temp.check_don($q$
    SELECT DISTINCT ON (grp) grp, val, id
    FROM w9_t2b_fact
    WHERE flag = 1
    ORDER BY grp, val DESC NULLS LAST, id ASC
    LIMIT 6
$q$)).*;

-- 2. Single-table DISTINCT ON + ORDER BY ... LIMIT + OFFSET
SELECT 'single_limit_offset' AS tag, (pg_temp.check_don($q$
    SELECT DISTINCT ON (grp) grp, val, id
    FROM w9_t2b_fact
    WHERE flag = 2
    ORDER BY grp NULLS FIRST, val ASC NULLS LAST, id ASC
    LIMIT 5 OFFSET 3
$q$)).*;

-- 3. INNER JOIN DISTINCT ON + ORDER BY ... LIMIT
SELECT 'join_inner_limit' AS tag, (pg_temp.check_don($q$
    SELECT DISTINCT ON (f.grp) f.grp, f.val, d.tag, f.id
    FROM w9_t2b_fact f
    JOIN w9_t2b_dim d ON d.id = f.dim_id
    WHERE f.flag = 1
    ORDER BY f.grp, f.val DESC NULLS LAST, f.id ASC
    LIMIT 7
$q$)).*;

-- 4. Multi-key DISTINCT ON + LEFT JOIN + ORDER BY ... LIMIT
SELECT 'join_left_multikey' AS tag, (pg_temp.check_don($q$
    SELECT DISTINCT ON (f.grp, d.band) f.grp, d.band, f.val, d.tag, f.id
    FROM w9_t2b_fact f
    LEFT JOIN w9_t2b_dim d ON d.id = f.dim_id
    WHERE f.flag IN (1, 2)
    ORDER BY f.grp NULLS LAST, d.band ASC, f.val DESC NULLS LAST, f.id ASC
    LIMIT 8
$q$)).*;

-- 5. DISTINCT ON + JOIN without ORDER BY (pure hash dedup)
SELECT 'join_unordered' AS tag, pushed, no_pg_sort, parity FROM pg_temp.check_don($q$
    SELECT DISTINCT ON (f.grp) f.grp, d.band
    FROM w9_t2b_fact f
    JOIN w9_t2b_dim d ON d.id = f.dim_id
    WHERE d.band = 0
$q$);

DROP TABLE w9_t2b_fact, w9_t2b_dim;
