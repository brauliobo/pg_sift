-- Wave 10 Lane w10-b2 (B8 spine probe reuse & B19 whole-part indexed lookup):
-- 1) B8: Spine join probe match-list caching and reuse before expansion and across cells/distincts.
-- 2) B19: Whole-part indexed part-gen lookup across multi-arm rollups + exact PG parity.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 2;

CREATE TABLE w10_spine (
    bucket_id int4 NOT NULL,
    grp_label text NOT NULL
);
INSERT INTO w10_spine VALUES
    (1, 'north'), (1, 'east'),
    (2, 'south'), (3, 'west'), (4, 'central'), (5, 'empty');
ANALYZE w10_spine;

CREATE TABLE w10_events (
    id         int4 PRIMARY KEY,
    bucket_id  int4 NOT NULL,
    event_date date NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO w10_events
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + (g % 90),
       jsonb_build_array(
           jsonb_build_object(
               'k1', 'a' || ((g % 4) + 1),
               'k2', 'b' || ((g % 3) + 1),
               'val', ((g % 10) + 1)::float8
           )
       ),
       NULL
FROM generate_series(1, 2048) g;

VACUUM (FREEZE, ANALYZE) w10_events;

CREATE INDEX w10_events_col ON w10_events USING sift_col (id, bucket_id, event_date, items, deleted_at)
    WITH (
        key_order = 'bucket_id, event_date',
        paths = 'items[]{k1 astext, k2 astext, val float8}',
        preagg = 'off'
    );

CREATE INDEX w10_events_preagg ON w10_events
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'w10_events_col',
        unnest      = 'items',
        dims        = 'k1, k2',
        measures    = 'avg(val), count(val), count(distinct id), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE w10_events;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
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

-- B8: Spine join probe reuse (many cells share bucket_id = 1..4 across fold_cells + fold_dist)
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, f.bucket_id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, it.k2 AS c2, avg(it.val) AS v, count(it.val) AS n
        FROM w10_events f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 4, 5
    )
    SELECT s.grp_label, p.dt, p.c1, round(avg(p.v)::numeric, 4) AS avg_v, coalesce(sum(p.n), 0) AS total_n, count(DISTINCT p.id) AS ndist
    FROM w10_spine s
    LEFT JOIN per_fact p ON p.bucket_id = s.bucket_id
    GROUP BY 1, 2, 3
    ORDER BY 1, 2 NULLS FIRST, 3 NULLS FIRST
$$) AS spine_parity;

SELECT count(*) > 0 AS reset_ok FROM sift._test_read_stats(true);
SET enable_seqscan = off;
WITH per_fact AS (
    SELECT f.id, f.bucket_id, date_trunc('month', f.event_date::timestamp)::date AS dt,
           it.k1 AS c1, it.k2 AS c2, avg(it.val) AS v, count(it.val) AS n
    FROM w10_events f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
    WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
    GROUP BY 1, 2, 3, 4, 5
)
SELECT count(*) AS spine_groups, sum(total_n) AS sum_n, sum(ndist) AS sum_ndist FROM (
    SELECT s.grp_label, p.dt, p.c1, avg(p.v) AS avg_v, coalesce(sum(p.n), 0) AS total_n, count(DISTINCT p.id) AS ndist
    FROM w10_spine s
    LEFT JOIN per_fact p ON p.bucket_id = s.bucket_id
    GROUP BY 1, 2, 3
    ORDER BY 1, 2 NULLS FIRST, 3 NULLS FIRST
) q;
RESET enable_seqscan;

SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_spine_probe_hits') > 0 AS spine_probe_hits_ok,
       (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_spine_probe_hits') >
       (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_spine_probe_misses') AS hits_exceed_misses;

-- B19: Whole-part preagg with indexed part-gen lookup across 2 arms
CREATE INDEX w10_events_part_preagg ON w10_events
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'w10_events_col',
        unnest      = 'items',
        dims        = 'k1, k2',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'part'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE w10_events;

SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'all'::text AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM w10_events f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 4, 5
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM w10_events f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 4, 5
    )
    SELECT dt, c1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n
    FROM per_fact
    GROUP BY 1, 2
    ORDER BY 1, 2
$$) AS whole_part_parity;

SELECT count(*) > 0 AS reset_ok FROM sift._test_read_stats(true);
SET enable_seqscan = off;
WITH per_fact AS (
    SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
           'all'::text AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
    FROM w10_events f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
    WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
    GROUP BY 1, 2, 4, 5
    UNION ALL
    SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
           it.k1 AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
    FROM w10_events f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
    WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
    GROUP BY 1, 2, 3, 4, 5
)
SELECT count(*) AS whole_part_groups, sum(total_n) AS sum_n FROM (
    SELECT dt, c1, avg(v) AS avg_v, sum(n) AS total_n FROM per_fact GROUP BY 1, 2 ORDER BY 1, 2
) q;
RESET enable_seqscan;

SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_whole_part_folds') >= 2 AS whole_part_folds_ok,
       (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_shared_pass_hits') >= 1 AS whole_part_pass_shared;

RESET max_parallel_workers_per_gather;
RESET sift.test_limits;
DROP TABLE w10_events;
DROP TABLE w10_spine;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
