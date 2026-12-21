-- Regression test: SiftF2Pull reuses backend Pin and Zone caches (sift_pin_cache /
-- sift_zone_cache) via SiftF2PartPin instead of reading part metadata, granule dirs,
-- deletion vectors, variant exceptions, and zone arrays directly from shared buffers.

LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';

CREATE TABLE facts (
    id          int PRIMARY KEY,
    entity_id   int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    doc         jsonb NOT NULL
);

-- 163,840 rows across 20 granules spanning 2025-01-01..2025-09-20 with 5-day gaps
-- between consecutive granules so a date in a gap falls inside part [min, max]
-- (forcing the part to open) while pruning 100% of granules via SEC_ZONES.
INSERT INTO facts (id, entity_id, ts, deleted_at, doc)
SELECT
    g,
    1 + ((g - 1) / 8192),
    date '2025-01-01' + (((g - 1) / 8192) * 15 + ((g - 1) % 10)),
    NULL,
    jsonb_build_object('m', jsonb_build_object('a', ((g % 10) + 1)::float8))
FROM generate_series(1, 163840) AS g; -- 163,840 rows fill 20 granules (8192 rows each) to exercise Pin and Zone cache reuse

VACUUM ANALYZE facts;

CREATE INDEX facts_col ON facts
USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.m.* float8');

-- Exact EXCEPT ALL parity check on a non-empty matching date
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
SET LOCAL enable_seqscan = off;
SET LOCAL sift.enable_agg = on;
CREATE TEMP TABLE res_on AS
SELECT e.k, count(*) AS cnt, min(f.id) AS min_id
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
WHERE f.deleted_at IS NULL AND f.ts = date '2025-01-05'
GROUP BY 1;

SET LOCAL sift.enable_agg = off;
SET LOCAL enable_seqscan = on;
CREATE TEMP TABLE res_off AS
SELECT e.k, count(*) AS cnt, min(f.id) AS min_id
FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
WHERE f.deleted_at IS NULL AND f.ts = date '2025-01-05'
GROUP BY 1;

DO $$
DECLARE
    diff_cnt int;
BEGIN
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
        UNION ALL
        (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'PARITY FAILED: % differing rows', diff_cnt;
    END IF;
    RAISE NOTICE 'PARITY OK';
END $$;
COMMIT;

-- Compare warm non-unnest (F2Scan) vs warm unnest (SiftF2Pull) on a gap date
-- inside [min, max] where 100% of granules are pruned by zone map (0 data blocks read).
DO $$
DECLARE
    txt_non text := '';
    txt_un  text := '';
    line    text;
    pin_non int;
    zn_non  int;
    pin_un  int;
    zn_un   int;
    buf_non int;
    buf_un  int;
    q_non   text := $q$
        SELECT count(*), min(id)
        FROM facts
        WHERE deleted_at IS NULL AND ts = date '2025-01-12'
    $q$;
    q_un    text := $q$
        SELECT count(*), min(f.id)
        FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
        WHERE f.deleted_at IS NULL AND f.ts = date '2025-01-12'
    $q$;
BEGIN
    IF current_setting('server_version_num')::int < 180000 THEN
        RAISE NOTICE 'SKIP EXPLAIN (SIFT) on PG < 18';
        RETURN;
    END IF;

    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_bitmapscan = off;
    SET LOCAL enable_seqscan = off;
    SET LOCAL sift.enable_agg = on;

    -- Warm backend caches once
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || q_non;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || q_un;

    -- Measure warm non-unnest
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || q_non
    LOOP
        txt_non := txt_non || line || E'\n';
    END LOOP;

    -- Measure warm unnest
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || q_un
    LOOP
        txt_un := txt_un || line || E'\n';
    END LOOP;

    pin_non := COALESCE((regexp_match(txt_non, 'Pin=(\d+)/'))[1]::int, 0);
    zn_non  := COALESCE((regexp_match(txt_non, 'Zone=(\d+)/'))[1]::int, 0);
    pin_un  := COALESCE((regexp_match(txt_un,  'Pin=(\d+)/'))[1]::int, 0);
    zn_un   := COALESCE((regexp_match(txt_un,  'Zone=(\d+)/'))[1]::int, 0);
    buf_non := COALESCE((regexp_match(txt_non, 'Buffers: shared hit=(\d+)'))[1]::int, 0);
    buf_un  := COALESCE((regexp_match(txt_un,  'Buffers: shared hit=(\d+)'))[1]::int, 0);

    RAISE NOTICE 'WARM non-unnest: Pin=%, Zone=%, exec_hits=% | WARM unnest: Pin=%, Zone=%, exec_hits=%',
        pin_non, zn_non, buf_non, pin_un, zn_un, buf_un;

    IF pin_non = 0 OR zn_non = 0 THEN
        RAISE EXCEPTION 'Control non-unnest did not hit Pin/Zone cache (Pin=%, Zone=%)', pin_non, zn_non;
    END IF;
    IF pin_un = 0 OR zn_un = 0 OR buf_un > buf_non + 2 THEN
        RAISE EXCEPTION 'SiftF2Pull bypassed backend Pin/Zone caches on warm run (non-unnest Pin=% Zone=% hits=%, unnest Pin=% Zone=% hits=%)',
            pin_non, zn_non, buf_non, pin_un, zn_un, buf_un;
    END IF;
END $$;

-- Invalidation check: after DML + maint on the previously empty gap date,
-- a warm pull must see the newly inserted row.
INSERT INTO facts (id, entity_id, ts, deleted_at, doc)
VALUES (163841, 1, date '2025-01-12', NULL, '{"m":{"a":42}}'::jsonb);

SELECT sift.maintain('facts_col'::regclass) IS NOT NULL AS maintained;

DO $$
DECLARE
    cnt_un int;
    min_id int;
BEGIN
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_bitmapscan = off;
    SET LOCAL enable_seqscan = off;
    SET LOCAL sift.enable_agg = on;

    SELECT count(*), min(f.id) INTO cnt_un, min_id
    FROM facts f CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS e(k, v)
    WHERE f.deleted_at IS NULL AND f.ts = date '2025-01-12';

    IF cnt_un <> 1 OR min_id <> 163841 THEN
        RAISE EXCEPTION 'INVALIDATION FAILED: expected (1, 163841), got (%, %)', cnt_un, min_id;
    END IF;
    RAISE NOTICE 'INVALIDATION OK';
END $$;

DROP TABLE facts;
