-- Fused multi-arm Sift Aggregate over shredded JSONB map members across >SIFT_VEC_LEN granules.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.parallel_scan = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE fused_map_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    metrics jsonb NOT NULL
);

INSERT INTO fused_map_facts (id, entity_id, event_date, metrics)
SELECT
    i,
    1 + (i % 120),
    DATE '2025-01-01' + (i % 360),
    CASE
        WHEN i % 19 = 0 THEN '{}'::jsonb
        WHEN i % 11 = 0 THEN jsonb_build_object('alpha', ((i % 10) + 1)::float8)
        ELSE jsonb_build_object('alpha', ((i % 10) + 1)::float8, 'beta', ((i % 7) + 1)::float8)
    END
FROM generate_series(1, 6000) i;

VACUUM (FREEZE, ANALYZE) fused_map_facts;

CREATE INDEX fused_map_facts_col ON fused_map_facts USING sift_col (entity_id, event_date, metrics)
WITH (key_order = 'entity_id, event_date',
      paths = 'metrics.* float8',
      preagg = 'off');

CREATE FUNCTION fused_map_parity(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    diff_ab bigint;
    diff_ba bigint;
BEGIN
    PERFORM set_config('enable_seqscan', 'off', true);
    PERFORM set_config('enable_indexscan', 'off', true);
    PERFORM set_config('enable_bitmapscan', 'on', true);
    PERFORM set_config('sift.enable_agg', 'on', true);
    EXECUTE 'CREATE TEMP TABLE _fm_on ON COMMIT DROP AS ' || q;

    PERFORM set_config('enable_seqscan', 'on', true);
    PERFORM set_config('enable_bitmapscan', 'off', true);
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _fm_off ON COMMIT DROP AS ' || q;

    SELECT count(*) INTO diff_ab FROM (SELECT * FROM _fm_on EXCEPT ALL SELECT * FROM _fm_off) x;
    SELECT count(*) INTO diff_ba FROM (SELECT * FROM _fm_off EXCEPT ALL SELECT * FROM _fm_on) x;
    DROP TABLE _fm_on, _fm_off;
    RETURN diff_ab + diff_ba;
END $$;

SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = on;
SET sift.enable_agg = on;

-- Verify the two arms fuse over one shared scan
CREATE FUNCTION fused_map_has_shared_scan() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    rec record;
    found boolean := false;
BEGIN
    FOR rec IN EXECUTE $q$
        EXPLAIN (ANALYZE, COSTS OFF)
        WITH a AS (
            SELECT avg((metrics ->> 'alpha')::float8) AS avg_a,
                   count((metrics ->> 'alpha')::float8) AS cnt_a,
                   count(DISTINCT entity_id) FILTER (WHERE (metrics ->> 'alpha')::float8 >= 5) AS dist_a
            FROM fused_map_facts
            WHERE entity_id = ANY('{1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80}'::int[])
              AND event_date >= DATE '2025-01-01' AND event_date <= DATE '2025-09-30'
        ),
        b AS (
            SELECT avg((metrics ->> 'beta')::float8) AS avg_b,
                   count((metrics ->> 'beta')::float8) AS cnt_b,
                   count(DISTINCT entity_id) FILTER (WHERE (metrics ->> 'beta')::float8 >= 4) AS dist_b
            FROM fused_map_facts
            WHERE entity_id = ANY('{1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80}'::int[])
              AND event_date >= DATE '2025-04-01' AND event_date <= DATE '2025-12-31'
        )
        SELECT * FROM a CROSS JOIN b
    $q$
    LOOP
        IF rec."QUERY PLAN" LIKE '%Aggregates Sharing Scan: 2%' THEN
            found := true;
        END IF;
    END LOOP;
    RETURN found;
END $$;

SELECT fused_map_has_shared_scan() AS shared_scan_used;

SELECT fused_map_parity($q$
    WITH a AS (
        SELECT round(avg((metrics ->> 'alpha')::float8)::numeric, 6) AS avg_a,
               count((metrics ->> 'alpha')::float8) AS cnt_a,
               count(DISTINCT entity_id) FILTER (WHERE (metrics ->> 'alpha')::float8 >= 5) AS dist_a
        FROM fused_map_facts
        WHERE entity_id = ANY('{1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80}'::int[])
          AND event_date >= DATE '2025-01-01' AND event_date <= DATE '2025-09-30'
    ),
    b AS (
        SELECT round(avg((metrics ->> 'beta')::float8)::numeric, 6) AS avg_b,
               count((metrics ->> 'beta')::float8) AS cnt_b,
               count(DISTINCT entity_id) FILTER (WHERE (metrics ->> 'beta')::float8 >= 4) AS dist_b
        FROM fused_map_facts
        WHERE entity_id = ANY('{1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80}'::int[])
          AND event_date >= DATE '2025-04-01' AND event_date <= DATE '2025-12-31'
    )
    SELECT * FROM a CROSS JOIN b
$q$) AS fused_map_diff;

DROP FUNCTION fused_map_has_shared_scan();
DROP FUNCTION fused_map_parity(text);
DROP TABLE fused_map_facts;
DROP EXTENSION pg_sift;
