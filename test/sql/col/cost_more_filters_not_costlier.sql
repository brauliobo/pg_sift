-- Adding more selective filters on columns covered by a sift_col index must
-- not explode the estimated cost above a coarse single-column btree index,
-- because F2 executes filters column-at-a-time in selectivity order (PREWHERE)
-- and later columns only see surviving rows and granules.

LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE ents (
    id         int PRIMARY KEY,
    code       text NOT NULL,
    sub_region text NOT NULL,
    tier       int NOT NULL,
    lat        float8 NOT NULL,
    lon        float8 NOT NULL,
    cap        int NOT NULL,
    num_val    numeric(6,2) NOT NULL,
    updated_at timestamp NOT NULL,
    active     boolean NOT NULL,
    pad        text NOT NULL
);

INSERT INTO ents (id, code, sub_region, tier, lat, lon, cap, num_val, updated_at, active, pad)
SELECT
    g,
    'CODE_' || lpad((g % 100)::text, 3, '0'),
    'sub_' || (g % 50),
    1 + (g % 10),
    -60.0 + ((g * 37) % 12000) / 100.0,
    -180.0 + ((g * 73) % 36000) / 100.0,
    10 + (g % 500),
    round(((g % 500)::numeric / 100.0), 2),
    TIMESTAMP '2024-01-01' + ((g % 700) || ' days')::interval,
    (g % 2 = 0),
    repeat('x', 180)
FROM generate_series(1, 50000) g;

CREATE INDEX ents_col ON ents
USING sift_col (id, code, sub_region, tier, lat, lon, cap, num_val, updated_at, active)
WITH (track_changes = id);
CREATE INDEX ents_tier_idx ON ents (tier);
VACUUM ANALYZE ents;

-- 1. Parity check (REPEATABLE READ) vs sift-off
BEGIN ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE on9 AS
SELECT id FROM ents
WHERE code = 'CODE_001'
  AND tier = 2
  AND sub_region <> 'sub_99'
  AND lat BETWEEN -50 AND 50
  AND lon BETWEEN -150 AND 150
  AND cap >= 100
  AND num_val >= 0.50
  AND updated_at >= TIMESTAMP '2024-01-01'
  AND active IS FALSE
ORDER BY id;

SET LOCAL sift.enable_col_scan = off;
SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;

CREATE TEMP TABLE off9 AS
SELECT id FROM ents
WHERE code = 'CODE_001'
  AND tier = 2
  AND sub_region <> 'sub_99'
  AND lat BETWEEN -50 AND 50
  AND lon BETWEEN -150 AND 150
  AND cap >= 100
  AND num_val >= 0.50
  AND updated_at >= TIMESTAMP '2024-01-01'
  AND active IS FALSE
ORDER BY id;

SELECT count(*) AS diff_cnt FROM (
    (SELECT * FROM on9 EXCEPT ALL SELECT * FROM off9)
    UNION ALL
    (SELECT * FROM off9 EXCEPT ALL SELECT * FROM on9)
) x;
COMMIT;

-- 2. Plan check: adding 7 more filters keeps ents_col instead of ents_tier_idx
DO $$
DECLARE
    p2  text := '';
    p9  text := '';
    ln  text;
    q2  text := $q$
        SELECT id, pad FROM ents
        WHERE code = 'CODE_001' AND tier = 2
    $q$;
    q9  text := $q$
        SELECT id, pad FROM ents
        WHERE code = 'CODE_001'
          AND tier = 2
          AND sub_region <> 'sub_99'
          AND lat BETWEEN -50 AND 50
          AND lon BETWEEN -150 AND 150
          AND cap >= 100
          AND num_val >= 0.50
          AND updated_at >= TIMESTAMP '2024-01-01'
          AND active IS FALSE
    $q$;
    explain_opts text := CASE
        WHEN current_setting('server_version_num')::int >= 180000 THEN 'ANALYZE, BUFFERS, SIFT'
        ELSE 'ANALYZE, BUFFERS'
    END;
BEGIN
    FOR ln IN EXECUTE 'EXPLAIN (' || explain_opts || ') ' || q2 LOOP
        p2 := p2 || ln || E'\n';
    END LOOP;
    FOR ln IN EXECUTE 'EXPLAIN (' || explain_opts || ') ' || q9 LOOP
        p9 := p9 || ln || E'\n';
    END LOOP;

    IF p2 NOT LIKE '%ents_col%' THEN
        RAISE EXCEPTION 'PRECONDITION FAILED: 2-filter query did not pick ents_col:%', E'\n' || p2;
    END IF;
    IF p9 NOT LIKE '%ents_col%' THEN
        RAISE EXCEPTION '9-filter query abandoned ents_col:%', E'\n' || p9;
    END IF;
    RAISE NOTICE 'PLAN OK: both 2-filter and 9-filter queries use ents_col';
END $$;

DROP TABLE ents;
