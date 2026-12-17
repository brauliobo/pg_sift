-- Wave 9 Track 1B (T1-13): Improved candidate selection and cost estimation
-- across multiple competing sift_preagg indexes (cardinality, width, partial, direct vs hybrid).
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE t1b_rank (
    id       int4 NOT NULL,
    grp_id   int4 NOT NULL,
    hi_card  int4 NOT NULL,
    lo_card  int4 NOT NULL,
    status   int4 NOT NULL,
    m1       int4 NOT NULL,
    m2       int4 NOT NULL,
    m3       int4 NOT NULL,
    m4       int4 NOT NULL
);

INSERT INTO t1b_rank
SELECT g,
       (g % 5) + 1,
       g % 500,
       (g % 3) + 1,
       (g % 4) + 1,
       (g * 3) % 100,
       (g * 5) % 100,
       (g * 7) % 100,
       (g * 11) % 100
FROM generate_series(1, 16000) g;

CREATE INDEX t1b_rank_col ON t1b_rank
    USING sift_col (id, grp_id, hi_card, lo_card, status, m1, m2, m3, m4)
    WITH (key_order = 'id');

-- Candidate A (created FIRST, lower OID): high-cardinality 2-dim + wide measures
CREATE INDEX t1b_rank_pa_wide ON t1b_rank
    USING sift_preagg (grp_id, hi_card) INCLUDE (m1, m2, m3, m4)
    WITH (measures = 'count(*), sum(m1), sum(m2), sum(m3), sum(m4)', granularity = 'granule', base = 't1b_rank_col');

-- Candidate B (created SECOND): low-cardinality 3-dim + narrow measure (smaller bytes despite more dims)
CREATE INDEX t1b_rank_pa_lean ON t1b_rank
    USING sift_preagg (grp_id, lo_card, status) INCLUDE (m1)
    WITH (measures = 'count(*), sum(m1)', granularity = 'granule', base = 't1b_rank_col');

-- Candidate C (created THIRD): partial preagg for status = 1 (smallest for status = 1 queries)
CREATE INDEX t1b_rank_pa_part ON t1b_rank
    USING sift_preagg (grp_id) INCLUDE (m1)
    WITH (measures = 'count(*), sum(m1)', granularity = 'granule', base = 't1b_rank_col')
    WHERE status = 1;

VACUUM ANALYZE t1b_rank;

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

-- 13a. Query on grp_id only: must pick t1b_rank_pa_lean (lower cardinality + narrower width) over t1b_rank_pa_wide
SELECT pg_temp.check_parity($$
    SELECT grp_id, count(*), sum(m1) FROM t1b_rank GROUP BY 1 ORDER BY 1
$$) AS lean_over_wide_parity;

SELECT (p ~ '"Derived Index": "t1b_rank_pa_lean"') AS picks_lean,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_lean
FROM (
    SELECT pg_temp.plan_json($$
        SELECT grp_id, count(*), sum(m1) FROM t1b_rank GROUP BY 1
    $$) AS p
) q;

-- 13b. Query with WHERE status = 1: must pick t1b_rank_pa_part (smallest partial summary)
SELECT pg_temp.check_parity($$
    SELECT grp_id, count(*), sum(m1) FROM t1b_rank WHERE status = 1 GROUP BY 1 ORDER BY 1
$$) AS partial_rank_parity;

SELECT (p ~ '"Derived Index": "t1b_rank_pa_part"') AS picks_part,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_part
FROM (
    SELECT pg_temp.plan_json($$
        SELECT grp_id, count(*), sum(m1) FROM t1b_rank WHERE status = 1 GROUP BY 1
    $$) AS p
) q;

-- 13c. Query needing m4 + hi_card: must pick t1b_rank_pa_wide
SELECT pg_temp.check_parity($$
    SELECT grp_id, count(*), sum(m4) FROM t1b_rank WHERE hi_card < 20 GROUP BY 1 ORDER BY 1
$$) AS wide_fallback_parity;

SELECT (p ~ '"Derived Index": "t1b_rank_pa_wide"') AS picks_wide,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_wide
FROM (
    SELECT pg_temp.plan_json($$
        SELECT grp_id, count(*), sum(m4) FROM t1b_rank WHERE hi_card < 20 GROUP BY 1
    $$) AS p
) q;

DROP TABLE t1b_rank;
DROP EXTENSION pg_sift;
