-- Wave 2 delta optimizations for sift_scope:
--  1. P1-3A: entity_month day-mask want_dist_days under unmaintained fact L0 INSERTs & disjoint DELETEs
--  2. P1-3B: v3_days_scan range_cube_impl under unrelated and small relevant pair edits
--  3. P2-2:  warm-repeat live_cube & slab_cache hits under steady overlapping col_delta + invalidation on new writes
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET TimeZone = 'UTC';

CREATE SCHEMA sc_w2_rc;
SET search_path = sc_w2_rc, public;

CREATE FUNCTION pg_temp.check_range(tag text, q text)
RETURNS TABLE(tag_out text, parity bool, stored bool, no_slice_fb bool)
LANGUAGE plpgsql AS $$
DECLARE
    plan_txt text := '';
    ln text;
    d1 int;
    d2 int;
BEGIN
    EXECUTE q;
    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, SIFT) ' || q LOOP
            plan_txt := plan_txt || ln || E'\n';
        END LOOP;
        stored := (plan_txt ~ 'Sift Scope Summary' AND plan_txt ~ 'Scope Source: Stored summary');
        no_slice_fb := (plan_txt ~ 'slice_fallbacks=0');
    ELSE
        FOR ln IN EXECUTE 'EXPLAIN (ANALYZE) ' || q LOOP
            plan_txt := plan_txt || ln || E'\n';
        END LOOP;
        stored := (plan_txt ~ 'Sift Scope Summary');
        no_slice_fb := true;
    END IF;

    EXECUTE 'CREATE TEMP TABLE pg_temp.r_on AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE pg_temp.r_off AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO d1 FROM (SELECT * FROM pg_temp.r_on EXCEPT ALL SELECT * FROM pg_temp.r_off) x;
    SELECT count(*) INTO d2 FROM (SELECT * FROM pg_temp.r_off EXCEPT ALL SELECT * FROM pg_temp.r_on) x;
    DROP TABLE pg_temp.r_on, pg_temp.r_off;

    parity := (d1 = 0 AND d2 = 0);
    IF NOT parity THEN
        RAISE EXCEPTION '[%] parity mismatch: d1=% d2=%', tag, d1, d2;
    END IF;
    IF NOT stored THEN
        RAISE EXCEPTION '[%] expected Stored summary, got: %', tag, plan_txt;
    END IF;
    IF NOT no_slice_fb THEN
        RAISE EXCEPTION '[%] expected slice_fallbacks=0, got: %', tag, plan_txt;
    END IF;
    tag_out := tag;
    RETURN NEXT;
END;
$$;

CREATE FUNCTION pg_temp.check_warm_cache(tag text, q text, want_live_hit bool, want_slab_hit bool)
RETURNS TABLE(tag_out text, parity bool, stored bool, no_cd_bypass bool, live_hit bool, slab_hit bool)
LANGUAGE plpgsql AS $$
DECLARE
    plan_txt text := '';
    ln text;
    d1 int;
    d2 int;
BEGIN
    -- Cold run populates live_cube and slab caches; warm repeat must hit them.
    EXECUTE q;
    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, SIFT) ' || q LOOP
            plan_txt := plan_txt || ln || E'\n';
        END LOOP;
        stored := (plan_txt ~ 'Sift Scope Summary' AND plan_txt ~ 'Scope Source: Stored summary');
        no_cd_bypass := (plan_txt NOT LIKE '%bypass: column_delta%');
        live_hit := (plan_txt ~ 'live_cube=[1-9][0-9]*/');
        slab_hit := (plan_txt ~ 'slab=[1-9][0-9]*/');
    ELSE
        FOR ln IN EXECUTE 'EXPLAIN (ANALYZE) ' || q LOOP
            plan_txt := plan_txt || ln || E'\n';
        END LOOP;
        stored := (plan_txt ~ 'Sift Scope Summary');
        no_cd_bypass := true;
        live_hit := want_live_hit;
        slab_hit := want_slab_hit;
    END IF;

    EXECUTE 'CREATE TEMP TABLE pg_temp.r_on AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE pg_temp.r_off AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO d1 FROM (SELECT * FROM pg_temp.r_on EXCEPT ALL SELECT * FROM pg_temp.r_off) x;
    SELECT count(*) INTO d2 FROM (SELECT * FROM pg_temp.r_off EXCEPT ALL SELECT * FROM pg_temp.r_on) x;
    DROP TABLE pg_temp.r_on, pg_temp.r_off;

    parity := (d1 = 0 AND d2 = 0);
    IF NOT parity THEN
        RAISE EXCEPTION '[%] parity mismatch: d1=% d2=%', tag, d1, d2;
    END IF;
    IF NOT stored THEN
        RAISE EXCEPTION '[%] expected Stored summary, got: %', tag, plan_txt;
    END IF;
    IF NOT no_cd_bypass THEN
        RAISE EXCEPTION '[%] unexpected bypass: column_delta in: %', tag, plan_txt;
    END IF;
    IF want_live_hit AND NOT live_hit THEN
        RAISE EXCEPTION '[%] expected live_cube hit on warm repeat, got: %', tag, plan_txt;
    END IF;
    IF want_slab_hit AND NOT slab_hit THEN
        RAISE EXCEPTION '[%] expected slab cache hit on warm repeat, got: %', tag, plan_txt;
    END IF;
    tag_out := tag;
    RETURN NEXT;
END;
$$;

-- =========================================================================
-- Part 1 (P1-3A): want_dist_days under L0 INSERTs & disjoint DELETEs
-- =========================================================================
CREATE TABLE pairs_1 (
    k_id       int NOT NULL,
    e_id       int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
INSERT INTO pairs_1
SELECT 1, e, NULL::timestamptz FROM generate_series(1, 6) e
UNION ALL
SELECT 2, e, NULL::timestamptz FROM generate_series(7, 10) e
UNION ALL
SELECT 3, e, NULL::timestamptz FROM generate_series(11, 15) e;
CREATE UNIQUE INDEX pairs_1_act ON pairs_1 (k_id, e_id) WHERE deleted_at IS NULL;

CREATE TABLE facts_1 (
    id         bigint PRIMARY KEY,
    e_id       int NOT NULL,
    dt         date NOT NULL,
    val        float8 NOT NULL,
    val2       float8,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO facts_1
SELECT
    g,
    1 + ((g - 1) % 15),
    DATE '2025-01-01' + (((g - 1) / 15) % 120),
    ((g % 30) + 1)::float8,
    CASE WHEN g % 3 = 0 THEN NULL ELSE ((g % 10) + 1)::float8 END,
    NULL
FROM generate_series(1, 4800) g;

CREATE INDEX facts_1_col ON facts_1
USING sift_col (id, e_id, dt, val, val2, deleted_at)
WITH (key_order = 'e_id, dt', track_changes = 'ctid');

CREATE INDEX facts_1_scope ON facts_1
USING sift_scope (e_id, dt)
WITH (
    base = facts_1_col,
    pairs = 'pairs_1(e_id, k_id) using pairs_1_act',
    measures = 'val, val2'
) WHERE deleted_at IS NULL;

VACUUM (FREEZE, ANALYZE) facts_1, pairs_1;

-- Unmaintained L0 INSERTs (both disjoint and overlapping) + disjoint DELETEs
INSERT INTO facts_1 VALUES
    (90001, 12, DATE '2025-02-15', 11.0, 2.0, NULL),
    (90002, 5,  DATE '2025-02-18', 22.0, 3.0, NULL),
    (90003, 6,  DATE '2025-02-19', 33.0, NULL, NULL);
DELETE FROM facts_1 WHERE e_id = 13 AND dt BETWEEN DATE '2025-02-10' AND DATE '2025-03-20';
DELETE FROM facts_1 WHERE e_id = 3  AND dt BETWEEN DATE '2025-01-01' AND DATE '2025-01-15';

SELECT * FROM pg_temp.check_range('p1_3a_dist_days_l0_and_disjoint_gone', $q$
    SELECT count(*) AS n, count(DISTINCT f.e_id) AS d_ent, round(sum(f.val)::numeric, 2) AS s
    FROM facts_1 f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-10' AND f.dt <= DATE '2025-03-20'
      AND f.e_id IN (SELECT e_id FROM pairs_1 WHERE k_id = 1 AND deleted_at IS NULL)
$q$);

-- Unrelated pair edits on k_id = 2 must not disable range_cube_impl for k_id = 1
INSERT INTO pairs_1 VALUES (2, 14, NULL);
UPDATE pairs_1 SET deleted_at = now() WHERE k_id = 2 AND e_id = 7;

SELECT * FROM pg_temp.check_range('p1_3b_unrelated_pair_edits_dist', $q$
    SELECT count(*) AS n, count(DISTINCT f.e_id) AS d_ent, round(sum(f.val)::numeric, 2) AS s
    FROM facts_1 f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-10' AND f.dt <= DATE '2025-03-20'
      AND f.e_id IN (SELECT e_id FROM pairs_1 WHERE k_id = 1 AND deleted_at IS NULL)
$q$);

SELECT * FROM pg_temp.check_range('p1_3b_unrelated_pair_edits_flat', $q$
    SELECT count(*) AS n, round(sum(f.val)::numeric, 2) AS s
    FROM facts_1 f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-10' AND f.dt <= DATE '2025-03-20'
      AND f.e_id IN (SELECT e_id FROM pairs_1 WHERE k_id = 1 AND deleted_at IS NULL)
$q$);

-- =========================================================================
-- Part 2 (P1-3B): small relevant pair edits on queried key stay on range_cube_impl
-- =========================================================================
CREATE TABLE pairs_2 (
    k_id       int NOT NULL,
    e_id       int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
INSERT INTO pairs_2
SELECT 1, e, NULL::timestamptz FROM generate_series(1, 7) e
UNION ALL
SELECT 2, e, NULL::timestamptz FROM generate_series(8, 15) e;
CREATE UNIQUE INDEX pairs_2_act ON pairs_2 (k_id, e_id) WHERE deleted_at IS NULL;

CREATE TABLE facts_2 (
    id         bigint PRIMARY KEY,
    e_id       int NOT NULL,
    dt         date NOT NULL,
    val        int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO facts_2
SELECT
    g,
    1 + ((g - 1) % 15),
    DATE '2025-01-01' + (((g - 1) / 15) % 120),
    ((g % 25) + 1),
    NULL
FROM generate_series(1, 4800) g;

CREATE INDEX facts_2_col ON facts_2
USING sift_col (id, e_id, dt, val, deleted_at)
WITH (key_order = 'e_id, dt', track_changes = 'ctid');

CREATE INDEX facts_2_scope ON facts_2
USING sift_scope (e_id, dt)
WITH (
    base = facts_2_col,
    pairs = 'pairs_2(e_id, k_id) using pairs_2_act',
    measures = 'val'
) WHERE deleted_at IS NULL;

VACUUM (FREEZE, ANALYZE) facts_2, pairs_2;

-- Small relevant pair edits on k_id = 1 (add e_id=10, soft-delete e_id=2) + L0 INSERT
INSERT INTO pairs_2 VALUES (1, 10, NULL);
UPDATE pairs_2 SET deleted_at = now() WHERE k_id = 1 AND e_id = 2;
INSERT INTO facts_2 VALUES (90001, 10, DATE '2025-02-22', 17, NULL);

SELECT * FROM pg_temp.check_range('p1_3b_relevant_pair_edits_flat', $q$
    SELECT count(*) AS n, sum(f.val) AS s
    FROM facts_2 f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-10' AND f.dt <= DATE '2025-03-20'
      AND f.e_id IN (SELECT e_id FROM pairs_2 WHERE k_id = 1 AND deleted_at IS NULL)
$q$);

SELECT * FROM pg_temp.check_range('p1_3b_relevant_pair_edits_dist', $q$
    SELECT count(*) AS n, count(DISTINCT f.e_id) AS d_ent, sum(f.val) AS s
    FROM facts_2 f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-10' AND f.dt <= DATE '2025-03-20'
      AND f.e_id IN (SELECT e_id FROM pairs_2 WHERE k_id = 1 AND deleted_at IS NULL)
$q$);

-- =========================================================================
-- Part 3 (P2-2): warm-repeat live_cube & slab_cache under steady col_delta + invalidation
-- =========================================================================
CREATE TABLE pairs_3 (
    k_id       int NOT NULL,
    e_id       int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
INSERT INTO pairs_3
SELECT 1, e, NULL::timestamptz FROM generate_series(1, 15) e
UNION ALL
SELECT 2, e, NULL::timestamptz FROM generate_series(16, 30) e;
CREATE UNIQUE INDEX pairs_3_act ON pairs_3 (k_id, e_id) WHERE deleted_at IS NULL;

CREATE TABLE facts_3 (
    id         bigint PRIMARY KEY,
    e_id       int NOT NULL,
    dt         date NOT NULL,
    val        float8 NOT NULL,
    val2       float8 NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO facts_3
SELECT
    g,
    1 + ((g - 1) % 30),
    DATE '2025-01-01' + (((g - 1) / 30) % 120),
    ((g % 25) + 1)::float8,
    ((g % 10) + 1)::float8,
    NULL
FROM generate_series(1, 3600) g;

CREATE INDEX facts_3_col ON facts_3
USING sift_col (id, e_id, dt, val, val2, deleted_at)
WITH (key_order = 'e_id, dt', track_changes = 'ctid');

CREATE INDEX facts_3_scope ON facts_3
USING sift_scope (e_id, dt)
WITH (
    base = facts_3_col,
    pairs = 'pairs_3(e_id, k_id) using pairs_3_act',
    measures = 'val, val2'
) WHERE deleted_at IS NULL;

VACUUM (FREEZE, ANALYZE) facts_3, pairs_3;

-- Steady overlapping col_delta + L0 INSERT
UPDATE facts_3 SET val = val + 7.0 WHERE e_id = 3 AND dt BETWEEN DATE '2025-02-01' AND DATE '2025-02-28';
INSERT INTO facts_3 VALUES (90001, 4, DATE '2025-02-14', 50.0, 5.0, NULL);

SELECT * FROM pg_temp.check_warm_cache('p2_2_warm_col_delta_val', $q$
    SELECT count(*) AS n, count(DISTINCT f.e_id) AS d_ent, round(sum(f.val)::numeric, 2) AS s
    FROM facts_3 f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt <= DATE '2025-02-28'
      AND f.e_id IN (SELECT e_id FROM pairs_3 WHERE k_id = 1 AND deleted_at IS NULL)
$q$, true, true);

-- Querying a different unpatched column (val2) must not reuse val's col_delta live_cube
SELECT * FROM pg_temp.check_warm_cache('p2_2_warm_col_delta_val2_other_need', $q$
    SELECT count(*) AS n, round(sum(f.val2)::numeric, 2) AS s2
    FROM facts_3 f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt <= DATE '2025-02-28'
      AND f.e_id IN (SELECT e_id FROM pairs_3 WHERE k_id = 1 AND deleted_at IS NULL)
$q$, false, true);

-- Second col_delta write on same partition must immediately invalidate cached live_cube
UPDATE facts_3 SET val = val + 13.0 WHERE e_id = 3 AND dt BETWEEN DATE '2025-02-10' AND DATE '2025-02-20';

SELECT * FROM pg_temp.check_warm_cache('p2_2_after_second_col_delta_write', $q$
    SELECT count(*) AS n, count(DISTINCT f.e_id) AS d_ent, round(sum(f.val)::numeric, 2) AS s
    FROM facts_3 f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt <= DATE '2025-02-28'
      AND f.e_id IN (SELECT e_id FROM pairs_3 WHERE k_id = 1 AND deleted_at IS NULL)
$q$, true, true);

DROP SCHEMA sc_w2_rc CASCADE;
