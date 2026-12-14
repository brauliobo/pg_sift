-- Wave 9 Track 1B (T1-4): Generalized partial-index predicate subtraction.
-- Verifies stored preagg activation and exact parity when query predicates are
-- stricter than partial-index predicates across int, bool, text, range, IN, and OR.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE t1b_items (
    id          int4 NOT NULL,
    grp_id      int4 NOT NULL,
    status      int4 NOT NULL,
    active      bool NOT NULL,
    kind        text NOT NULL,
    score       int4 NOT NULL,
    val         int4 NOT NULL,
    archived_at timestamptz
);

INSERT INTO t1b_items
SELECT g,
       (g % 10) + 1,
       (g % 4) + 1,
       (g % 2 = 0),
       (ARRAY['alpha', 'beta', 'gamma', 'delta'])[(g % 4) + 1],
       (g * 7) % 100,
       (g * 13) % 50,
       CASE WHEN g % 25 = 0 THEN TIMESTAMPTZ '2025-05-01 00:00:00+00' ELSE NULL END
FROM generate_series(1, 4096) g;

CREATE INDEX t1b_items_col ON t1b_items
    USING sift_col (grp_id, status, active, kind, score, val, archived_at);

-- Partial preagg with equality + boolean + text + range predicate (none in key dims)
CREATE INDEX t1b_items_pa_eq ON t1b_items
    USING sift_preagg (grp_id) INCLUDE (val)
    WITH (measures = 'count(*), sum(val)', granularity = 'granule', base = 't1b_items_col')
    WHERE status = 1 AND active AND kind = 'alpha' AND score >= 10 AND archived_at IS NULL;

-- Partial preagg with OR predicate (becomes vqual)
CREATE INDEX t1b_items_pa_or ON t1b_items
    USING sift_preagg (grp_id) INCLUDE (val)
    WITH (measures = 'count(*), sum(val)', granularity = 'granule', base = 't1b_items_col')
    WHERE (status = 2 OR status = 3) AND archived_at IS NULL;

VACUUM ANALYZE t1b_items;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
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
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 4a. Stricter query (adds grp_id filter) over partial preagg with int/bool/text/range/IS NULL
SELECT pg_temp.check_parity($$
    SELECT grp_id, count(*), sum(val)
    FROM t1b_items
    WHERE status = 1 AND active = true AND kind = 'alpha' AND score >= 10 AND archived_at IS NULL
      AND grp_id IN (1, 2, 3, 4)
    GROUP BY 1 ORDER BY 1
$$) AS stricter_scalar_parity;

SELECT (p ~ 'Sift.*Aggregate') AS uses_sift_agg,
       (p ~ '"Derived Index": "t1b_items_pa_eq"') AS picks_pa_eq,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg
FROM (
    SELECT pg_temp.plan_json($$
        SELECT grp_id, count(*), sum(val)
        FROM t1b_items
        WHERE status = 1 AND active = true AND kind = 'alpha' AND score >= 10 AND archived_at IS NULL
          AND grp_id IN (1, 2, 3, 4)
        GROUP BY 1
    $$) AS p
) q;

-- 4b. Weaker range (score >= 5 implied by index score >= 10) + IN implied by kind = 'alpha'
SELECT pg_temp.check_parity($$
    SELECT grp_id, count(*), sum(val)
    FROM t1b_items
    WHERE status = 1 AND active AND kind = 'alpha' AND kind IN ('alpha', 'beta')
      AND score >= 10 AND score >= 5 AND archived_at IS NULL AND grp_id <= 5
    GROUP BY 1 ORDER BY 1
$$) AS implied_in_range_parity;

SELECT (p ~ '"Derived Index": "t1b_items_pa_eq"') AS picks_pa_eq_in_range,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_in_range
FROM (
    SELECT pg_temp.plan_json($$
        SELECT grp_id, count(*), sum(val)
        FROM t1b_items
        WHERE status = 1 AND active AND kind = 'alpha' AND kind IN ('alpha', 'beta')
          AND score >= 10 AND score >= 5 AND archived_at IS NULL AND grp_id <= 5
        GROUP BY 1
    $$) AS p
) q;

-- 4c. Stricter query over OR partial-index predicate (vqual subtraction)
SELECT pg_temp.check_parity($$
    SELECT grp_id, count(*), sum(val)
    FROM t1b_items
    WHERE (status = 2 OR status = 3) AND archived_at IS NULL AND grp_id >= 5
    GROUP BY 1 ORDER BY 1
$$) AS stricter_or_parity;

SELECT (p ~ '"Derived Index": "t1b_items_pa_or"') AS picks_pa_or,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_or
FROM (
    SELECT pg_temp.plan_json($$
        SELECT grp_id, count(*), sum(val)
        FROM t1b_items
        WHERE (status = 2 OR status = 3) AND archived_at IS NULL AND grp_id >= 5
        GROUP BY 1
    $$) AS p
) q;

DROP TABLE t1b_items;
DROP EXTENSION pg_sift;
