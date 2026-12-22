\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE maint_noop_facts (
    id int NOT NULL,
    d date NOT NULL,
    ent_id int NOT NULL,
    kind smallint NOT NULL,
    val int NOT NULL,
    t1 text NOT NULL
);

INSERT INTO maint_noop_facts
SELECT g,
       date '2023-01-01' + ((g - 1) / 300),
       (g % 50) + 1,
       (g % 5)::smallint,
       g % 1000,
       'v_' || g || '_' || md5(g::text)
FROM generate_series(1, 120000) g; -- 400 daily parts (300 rows/day) to verify >= 400 parts and O(1) clean maintain buffers

CREATE INDEX maint_noop_col_idx ON maint_noop_facts USING sift_col (d, id, ent_id, kind, val, t1)
WITH (time_slice = '1 day');
VACUUM (FREEZE, ANALYZE) maint_noop_facts;

-- First maintain settles and records the clean-index stamp.
SELECT busy, dead_rows, promoted, merged, status FROM sift.maintain('maint_noop_col_idx');

-- Integrity check on the clean multi-part index.
SELECT count(*) = 0 AS check_clean FROM sift.check('maint_noop_col_idx', true);

-- Verify many parts exist and repeated no-op sift.maintain() stays O(1) in buffers with 0 WAL.
DO $$
DECLARE
    nparts int;
    plan_txt text := '';
    rec record;
    hits int;
    has_wal bool;
BEGIN
    SELECT count(*) INTO nparts FROM sift.parts('maint_noop_col_idx');
    IF nparts < 400 THEN
        RAISE EXCEPTION 'expected >= 400 parts, got %', nparts;
    END IF;

    FOR rec IN EXECUTE $q$EXPLAIN (ANALYZE, BUFFERS, WAL) SELECT * FROM sift.maintain('maint_noop_col_idx')$q$ LOOP
        plan_txt := plan_txt || rec."QUERY PLAN" || E'\n';
    END LOOP;

    hits := COALESCE((regexp_match(plan_txt, 'Buffers: shared hit=([0-9]+)'))[1]::int, -1);
    has_wal := plan_txt ~ 'WAL:';
    IF hits < 0 OR hits > 100 THEN
        RAISE EXCEPTION 'expected <= 100 shared hits on clean no-op maintain, got % (nparts=%)', hits, nparts;
    END IF;
    IF has_wal THEN
        RAISE EXCEPTION 'expected 0 WAL on clean no-op maintain, got:%', E'\n' || plan_txt;
    END IF;
END $$;

-- New insert must bypass the clean fast path and be promoted.
INSERT INTO maint_noop_facts VALUES (999999, date '2024-06-01', 1, 1, 42, 'new_row');
SELECT busy, dead_rows, promoted, status FROM sift.maintain('maint_noop_col_idx');
SELECT count(*) = 0 AS check_after_insert FROM sift.check('maint_noop_col_idx', true);

-- Delete + vacuum + maintain must not skip dead-row handling.
DELETE FROM maint_noop_facts WHERE id = 999999;
VACUUM (FREEZE) maint_noop_facts;
SELECT busy, status FROM sift.maintain('maint_noop_col_idx');
SELECT count(*) = 0 AS check_after_delete FROM sift.check('maint_noop_col_idx', true);

-- Bidirectional parity check against sift.enable_agg = off.
DO $$
DECLARE
    diff_cnt int;
BEGIN
    CREATE TEMP TABLE res_sift ON COMMIT DROP AS
    SELECT kind, count(*) AS cnt, sum(val) AS tot
    FROM maint_noop_facts
    WHERE d = date '2023-06-15'
    GROUP BY kind;

    PERFORM set_config('sift.enable_agg', 'off', true);

    CREATE TEMP TABLE res_ref ON COMMIT DROP AS
    SELECT kind, count(*) AS cnt, sum(val) AS tot
    FROM maint_noop_facts
    WHERE d = date '2023-06-15'
    GROUP BY kind;

    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_ref)
        UNION ALL
        (SELECT * FROM res_ref EXCEPT ALL SELECT * FROM res_sift)
    ) d;

    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: % rows', diff_cnt;
    END IF;
END $$;

-- Clean up (leftovers check requires no leftover objects).
DROP TABLE maint_noop_facts;
DROP EXTENSION pg_sift CASCADE;
