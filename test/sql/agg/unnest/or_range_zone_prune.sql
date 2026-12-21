-- Unnest Sift Aggregate builds zone tests via sift_f2_agg_zone_tests(), so OR-of-range
-- and time-bound WHERE filters prune out-of-range granules just like the non-unnest path.
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE facts (
    id          int NOT NULL,
    k1          int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    doc         jsonb NOT NULL
);

-- 245,760 rows = 30 granules (8,192 rows each) ordered by (k1, ts),
-- spanning distinct non-overlapping date bands per granule.
INSERT INTO facts (id, k1, ts, deleted_at, doc)
SELECT
    g,
    1 + ((g - 1) / 8192),
    date '2020-01-01' + (((g - 1) / 8192) * 15 + ((g - 1) % 10)),
    NULL,
    jsonb_build_object('m', jsonb_build_object('tag', ((g % 10) + 1)::float8))
FROM generate_series(1, 245760) AS g; -- 245,760 rows fill 30 granules (8192 rows each) to test unnest OR-range zone pruning

VACUUM ANALYZE facts;

CREATE INDEX facts_col ON facts
USING sift_col (id, k1, ts, deleted_at, doc)
WITH (key_order = 'k1, ts', paths = 'doc.m.* float8');

-- Parity check (Sift ON vs Sift OFF) for OR-of-ranges on unnest
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.enable_agg = on;
CREATE TEMP TABLE res_on AS
SELECT e.k, count(*) AS cnt, min(f.id) AS min_id
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
WHERE f.deleted_at IS NULL
  AND ((f.ts >= date '2020-01-02' AND f.ts <= date '2020-01-05')
    OR (f.ts >= date '2021-01-05' AND f.ts <= date '2021-01-10'))
GROUP BY 1;

SET LOCAL sift.enable_agg = off;
SET LOCAL enable_seqscan = on;
CREATE TEMP TABLE res_off AS
SELECT e.k, count(*) AS cnt, min(f.id) AS min_id
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
WHERE f.deleted_at IS NULL
  AND ((f.ts >= date '2020-01-02' AND f.ts <= date '2020-01-05')
    OR (f.ts >= date '2021-01-05' AND f.ts <= date '2021-01-10'))
GROUP BY 1;

SELECT count(*) AS diff_cnt FROM (
    (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
    UNION ALL
    (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;
COMMIT;

-- Deterministic zone-pruning check guarded for EXPLAIN (SIFT) support (PG >= 18)
DO $$
DECLARE
    txt_ctrl    text;
    txt_unnest  text;
    pruned_ctrl int;
    pruned_un   int;
    scanned_un  int;
    line        text;
BEGIN
    IF current_setting('server_version_num')::int < 180000 THEN
        RETURN;
    END IF;

    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_bitmapscan = off;
    SET LOCAL enable_seqscan = off;
    SET LOCAL sift.enable_agg = on;

    txt_ctrl := '';
    FOR line IN
        EXECUTE $q$
            EXPLAIN (ANALYZE, BUFFERS, SIFT)
            SELECT count(*), min(f.id)
            FROM facts f
            WHERE f.deleted_at IS NULL
              AND ((f.ts >= date '2020-01-02' AND f.ts <= date '2020-01-05')
                OR (f.ts >= date '2021-01-05' AND f.ts <= date '2021-01-10'))
        $q$
    LOOP
        txt_ctrl := txt_ctrl || line || E'\n';
    END LOOP;

    txt_unnest := '';
    FOR line IN
        EXECUTE $q$
            EXPLAIN (ANALYZE, BUFFERS, SIFT)
            SELECT e.k, count(*), min(f.id)
            FROM facts f
            CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
            WHERE f.deleted_at IS NULL
              AND ((f.ts >= date '2020-01-02' AND f.ts <= date '2020-01-05')
                OR (f.ts >= date '2021-01-05' AND f.ts <= date '2021-01-10'))
            GROUP BY 1
        $q$
    LOOP
        txt_unnest := txt_unnest || line || E'\n';
    END LOOP;

    IF position('Sift Aggregate' IN txt_ctrl) = 0 OR position('Sift Aggregate' IN txt_unnest) = 0 THEN
        RAISE EXCEPTION 'Expected Sift Aggregate in both plans';
    END IF;

    pruned_ctrl := COALESCE((regexp_match(txt_ctrl, '(\d+) pruned by zone map'))[1]::int, 0);
    pruned_un   := COALESCE((regexp_match(txt_unnest, '(\d+) pruned by zone map'))[1]::int, 0);
    scanned_un  := COALESCE((regexp_match(txt_unnest, '(\d+) scanned'))[1]::int, 0);

    IF pruned_ctrl < 20 THEN
        RAISE EXCEPTION 'Control did not prune as expected (pruned_ctrl=%)', pruned_ctrl;
    END IF;
    IF pruned_un < 20 OR scanned_un > 5 THEN
        RAISE EXCEPTION 'unnest OR-of-ranges missed zone pruning (ctrl=%, unnest=%, scanned=%)',
            pruned_ctrl, pruned_un, scanned_un;
    END IF;
END $$;

DROP TABLE facts;
