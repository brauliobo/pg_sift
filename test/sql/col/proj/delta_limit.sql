-- Test that a col_delta on a projection key column is refreshed by
-- sift.maintain() and that small-LIMIT ordered queries keep using the
-- projection rather than collapsing to a base-relation bounded sort.

CREATE TABLE pcd_facts (
    id bigint NOT NULL,
    entity_id int NOT NULL,
    k1 int NOT NULL,
    k2 int,
    ts date NOT NULL,
    val double precision
) USING sift_table;

DO $$
DECLARE p int;
BEGIN
    FOR p IN 0..9 LOOP
        INSERT INTO pcd_facts (id, entity_id, k1, k2, ts, val)
        SELECT (p * 10000) + g,
               (p * 100) + ((g - 1) % 100) + 1,
               ((g - 1) % 50) + 1,
               ((g - 1) % 100) + 1,
               DATE '2024-01-01' + ((g - 1) % 365),
               ((g % 100) / 10.0)
        FROM generate_series(1, 10000) g;
        PERFORM * FROM sift.table_maintain('pcd_facts');
    END LOOP;
END $$;

VACUUM ANALYZE pcd_facts;

CREATE INDEX pcd_proj_a ON pcd_facts USING sift_proj (k1, ts) INCLUDE (id, entity_id, k2, val);

-- Single-row sort-key UPDATE attaches a col_delta to one part.
UPDATE pcd_facts SET k1 = 99 WHERE id = 1;

-- Maintain should refresh the col_delta-dirty projection part.
SELECT status FROM sift.maintain('pcd_proj_a');

-- Bidirectional EXCEPT ALL parity check (sift on vs off) for LIMIT 10.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE pcd_res_on ON COMMIT DROP AS
SELECT id, k1, ts, val FROM pcd_facts WHERE k1 = 1 ORDER BY ts, id LIMIT 10;

SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE pcd_res_off ON COMMIT DROP AS
SELECT id, k1, ts, val FROM pcd_facts WHERE k1 = 1 ORDER BY ts, id LIMIT 10;

DO $$
DECLARE
    diff_cnt bigint;
    on_cnt bigint;
BEGIN
    SELECT count(*) INTO on_cnt FROM pcd_res_on;
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pcd_res_on EXCEPT ALL SELECT * FROM pcd_res_off)
        UNION ALL
        (SELECT * FROM pcd_res_off EXCEPT ALL SELECT * FROM pcd_res_on)
    ) d;
    IF on_cnt <> 10 OR diff_cnt <> 0 THEN
        RAISE EXCEPTION 'sift_proj parity mismatch: on_cnt=%, diff_cnt=%', on_cnt, diff_cnt;
    END IF;
END $$;
COMMIT;

-- Structural plan check: Source and Projection Parts Used for LIMIT 10 vs LIMIT 120.
CREATE TEMP TABLE pcd_plan_check (
    label text,
    src text,
    parts_used int
);

DO $$
DECLARE
    j10 jsonb;
    j120 jsonb;
    n10 jsonb;
    n120 jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) SELECT k1, ts, val FROM pcd_facts WHERE k1 = 1 ORDER BY ts LIMIT 10' INTO j10;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) SELECT k1, ts, val FROM pcd_facts WHERE k1 = 1 ORDER BY ts LIMIT 120' INTO j120;

    n10 := j10->0->'Plan'->'Plans'->0;
    n120 := j120->0->'Plan'->'Plans'->0;

    INSERT INTO pcd_plan_check VALUES
        ('limit_10',  n10->>'Source',  COALESCE((n10->>'Projection Parts Used')::int, -1)),
        ('limit_120', n120->>'Source', COALESCE((n120->>'Projection Parts Used')::int, -1));
END $$;

SELECT label, src, parts_used >= 4 AS used_proj
FROM pcd_plan_check
ORDER BY label;

DROP TABLE pcd_plan_check;
DROP TABLE pcd_facts;
