-- Unmaintained / unrefreshed delta overlay across sift_scope:
--  1. Plain map_each COUNT(DISTINCT) and no-dim deferred_lookup COUNT(DISTINCT)
--  2. SLC1 v2 list-cube (elem + two-level per_fact) under fact INSERT/DELETE + pair edits
--  3. read_member (GROUP BY member) under combined fact dirty + pair edits
--  4. probe_members + Pck2Cache overlay under combined non-routing fact col_delta + pair edits
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET TimeZone = 'UTC';

CREATE SCHEMA sc_unmaint_ov;
SET search_path = sc_unmaint_ov, public;

CREATE FUNCTION pg_temp.check_summary(tag text, q text, want_stored bool)
RETURNS TABLE(tag_out text, parity bool, stored bool)
LANGUAGE plpgsql AS $$
DECLARE
    plan_txt text := '';
    ln text;
    d1 int;
    d2 int;
BEGIN
    EXECUTE q;
    FOR ln IN EXECUTE CASE WHEN current_setting('server_version_num')::int >= 180000 THEN 'EXPLAIN (ANALYZE, SIFT) ' ELSE 'EXPLAIN (ANALYZE) ' END || q LOOP
        plan_txt := plan_txt || ln || E'\n';
    END LOOP;
    stored := (plan_txt ~ 'Sift Scope Summary' AND plan_txt ~ 'Scope Source: Stored summary');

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
        RAISE EXCEPTION 'parity mismatch for %: d1=% d2=%', tag, d1, d2;
    END IF;
    IF want_stored AND NOT stored THEN
        RAISE EXCEPTION 'expected Stored summary for %, got: %', tag, plan_txt;
    END IF;
    tag_out := tag;
    RETURN NEXT;
END;
$$;

CREATE FUNCTION pg_temp.check_route(tag text, q text)
RETURNS TABLE(tag_out text, parity bool, routed bool)
LANGUAGE plpgsql AS $$
DECLARE
    plan_txt text := '';
    ln text;
    d1 int;
    d2 int;
BEGIN
    EXECUTE q;
    FOR ln IN EXECUTE CASE WHEN current_setting('server_version_num')::int >= 180000 THEN 'EXPLAIN (ANALYZE, SIFT) ' ELSE 'EXPLAIN (ANALYZE) ' END || q LOOP
        plan_txt := plan_txt || ln || E'\n';
    END LOOP;
    routed := (plan_txt ~ 'Scope Route: facts_c_scope');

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
        RAISE EXCEPTION 'parity mismatch for %: d1=% d2=%', tag, d1, d2;
    END IF;
    IF NOT routed THEN
        RAISE EXCEPTION 'expected Scope Route for %, got: %', tag, plan_txt;
    END IF;
    tag_out := tag;
    RETURN NEXT;
END;
$$;

-- =========================================================================
-- Part A: map_each COUNT(DISTINCT) + no-dim deferred_lookup + read_member
-- =========================================================================
CREATE TABLE lkp (
    mkey   text PRIMARY KEY,
    bucket text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO lkp VALUES ('a', 'gA'), ('b', 'gB');

CREATE TABLE pairs_a (
    k_id       int NOT NULL,
    e_id       int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
INSERT INTO pairs_a
SELECT 1, e, NULL::timestamptz FROM generate_series(1, 15) e
UNION ALL
SELECT 2, e, NULL::timestamptz FROM generate_series(16, 40) e;
CREATE UNIQUE INDEX pairs_a_act ON pairs_a (k_id, e_id) WHERE deleted_at IS NULL;

CREATE TABLE facts_a (
    id         bigint PRIMARY KEY,
    e_id       int NOT NULL,
    dt         date NOT NULL,
    val        float8 NOT NULL,
    doc        jsonb NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO facts_a
SELECT
    g,
    1 + ((g - 1) % 40),
    DATE '2025-01-01' + ((g - 1) % 120),
    ((g % 30) + 1)::float8,
    CASE WHEN g % 3 = 0
         THEN jsonb_build_object('a', ((g % 10) + 1)::float8)
         ELSE jsonb_build_object('a', ((g % 10) + 1)::float8, 'b', ((g % 5) + 1)::float8)
    END,
    NULL
FROM generate_series(1, 3200) g;

CREATE INDEX facts_a_col ON facts_a
USING sift_col (id, e_id, dt, val, doc, deleted_at)
WITH (key_order = 'e_id, dt', paths = 'doc.* float8', track_changes = 'ctid');

CREATE INDEX facts_a_scope ON facts_a
USING sift_scope (e_id, dt)
WITH (
    base = facts_a_col,
    pairs = 'pairs_a(e_id, k_id) using pairs_a_act',
    measures = 'val, doc.*: [5.0, 8.0]'
) WHERE deleted_at IS NULL;

VACUUM (FREEZE, ANALYZE) facts_a, pairs_a, lkp;

-- Overlapping fact INSERT + UPDATE (col_delta) + DELETE + pair INSERT + soft-delete
INSERT INTO facts_a VALUES (90001, 5, DATE '2025-03-10', 42.0, '{"a": 9.0, "b": 4.0}', NULL);
UPDATE facts_a SET val = val + 5.0, doc = '{"a": 2.0}' WHERE e_id = 3 AND dt BETWEEN DATE '2025-02-01' AND DATE '2025-03-31';
DELETE FROM facts_a WHERE e_id = 4 AND dt BETWEEN DATE '2025-02-01' AND DATE '2025-03-31';
INSERT INTO pairs_a VALUES (1, 25, NULL);
UPDATE pairs_a SET deleted_at = now() WHERE k_id = 1 AND e_id = 2;

SELECT * FROM pg_temp.check_summary('a1_plain_map_dist', $q$
    SELECT e.key, count(*) AS n, count(DISTINCT f.e_id) AS d_ent
    FROM facts_a f
    JOIN pairs_a p ON p.e_id = f.e_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) e(key, value)
    WHERE p.k_id = 1 AND p.deleted_at IS NULL AND f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-04-01'
    GROUP BY e.key ORDER BY e.key
$q$, true);

SELECT * FROM pg_temp.check_summary('a2_nodim_lkp_dist', $q$
    SELECT l.bucket, count(*) AS n, count(DISTINCT f.e_id) AS d_ent
    FROM facts_a f
    JOIN pairs_a p ON p.e_id = f.e_id
    CROSS JOIN LATERAL jsonb_each_text(f.doc) e(key, value)
    JOIN lkp l ON l.mkey = e.key
    WHERE p.k_id = 1 AND p.deleted_at IS NULL AND f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-04-01'
    GROUP BY l.bucket ORDER BY l.bucket
$q$, true);

SELECT * FROM pg_temp.check_summary('a3_read_member_combined', $q$
    SELECT f.e_id, count(*) AS n, round(sum(f.val)::numeric, 4) AS s
    FROM facts_a f
    JOIN pairs_a p ON p.e_id = f.e_id
    WHERE p.k_id = 1 AND p.deleted_at IS NULL AND f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-04-01'
    GROUP BY f.e_id ORDER BY f.e_id
$q$, true);

-- =========================================================================
-- Part B: SLC1 v2 list-cube (elem + per_fact) under fact INSERT/DELETE + pair edits
-- =========================================================================
CREATE TABLE pairs_b (
    k_id       int NOT NULL,
    e_id       int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
INSERT INTO pairs_b
SELECT 1, e, NULL::timestamptz FROM generate_series(1, 15) e
UNION ALL
SELECT 2, e, NULL::timestamptz FROM generate_series(16, 40) e;
CREATE UNIQUE INDEX pairs_b_act ON pairs_b (k_id, e_id) WHERE deleted_at IS NULL;

CREATE TABLE facts_b (
    id         bigint PRIMARY KEY,
    e_id       int NOT NULL,
    dt         date NOT NULL,
    val        float8 NOT NULL,
    payload    jsonb NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO facts_b
SELECT
    g,
    1 + ((g - 1) % 40),
    DATE '2025-01-01' + ((g - 1) % 120),
    ((g % 25) + 1)::float8,
    jsonb_build_object(
        'entries', jsonb_build_array(
            jsonb_build_object('cat', 'c' || (g % 4), 'score', ((g % 10) + 1)::float8),
            jsonb_build_object('cat', 'c' || ((g + 1) % 4), 'score', (((g + 3) % 10) + 1)::float8)
        )
    ),
    NULL
FROM generate_series(1, 3200) g;

VACUUM (FREEZE, ANALYZE) facts_b, pairs_b;

CREATE INDEX facts_b_col ON facts_b
USING sift_col (id, e_id, dt, val, payload, deleted_at)
WITH (
    key_order = 'e_id, dt',
    paths = 'payload.entries[]{cat astext, score float8}',
    preagg = off,
    track_changes = 'ctid'
);

CREATE INDEX facts_b_scope ON facts_b
USING sift_scope (e_id, dt)
WITH (
    base = facts_b_col,
    pairs = 'pairs_b(e_id, k_id) using pairs_b_act',
    measures = 'val, payload.entries[].score: [4.0, 8.0]'
) WHERE deleted_at IS NULL;

ANALYZE facts_b, pairs_b;

-- Overlapping fact INSERT + DELETE (wiping all rows of e_id=5 in window) + pair INSERT + soft-delete
INSERT INTO facts_b VALUES (90001, 6, DATE '2025-02-20', 15.0, '{"entries":[{"cat":"c0","score":7.0},{"cat":"c9","score":3.0}]}', NULL);
DELETE FROM facts_b WHERE e_id = 5 AND dt BETWEEN DATE '2025-02-01' AND DATE '2025-03-31';
INSERT INTO pairs_b VALUES (1, 25, NULL);
UPDATE pairs_b SET deleted_at = now() WHERE k_id = 1 AND e_id = 2;

SELECT * FROM pg_temp.check_summary('b1_slc_elem_overlay', $q$
    SELECT en.cat, count(*) AS n, round(avg(en.score)::numeric, 6) AS avg_s
    FROM facts_b f
    CROSS JOIN LATERAL jsonb_to_recordset(f.payload['entries']) AS en(cat text, score float8)
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt <= DATE '2025-03-31'
      AND f.e_id IN (SELECT e_id FROM pairs_b WHERE deleted_at IS NULL AND k_id = 1)
    GROUP BY en.cat ORDER BY en.cat
$q$, true);

SELECT * FROM pg_temp.check_summary('b2_slc_perfact_overlay', $q$
    WITH per_fact AS (
        SELECT f.id, f.e_id, en.cat, avg(en.score) AS fact_avg
        FROM facts_b f
        CROSS JOIN LATERAL jsonb_to_recordset(f.payload['entries']) AS en(cat text, score float8)
        WHERE f.deleted_at IS NULL
          AND f.dt >= DATE '2025-02-05' AND f.dt <= DATE '2025-03-20'
          AND f.e_id IN (SELECT e_id FROM pairs_b WHERE deleted_at IS NULL AND k_id = 1)
          AND en.score IS NOT NULL
        GROUP BY f.id, f.e_id, en.cat
    )
    SELECT cat, count(DISTINCT id) AS n_facts, count(DISTINCT e_id) AS n_ents,
           round(avg(fact_avg)::numeric, 6) AS avg_score
    FROM per_fact
    GROUP BY cat ORDER BY cat
$q$, true);

-- A cancel that arrives between two granules of the overlay ends the query: never a result.
SET sift.test_overlay_cancel = on;
SELECT en.cat, count(*) AS n, round(avg(en.score)::numeric, 6) AS avg_s
FROM facts_b f
CROSS JOIN LATERAL jsonb_to_recordset(f.payload['entries']) AS en(cat text, score float8)
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2025-02-01' AND f.dt <= DATE '2025-03-31'
  AND f.e_id IN (SELECT e_id FROM pairs_b WHERE deleted_at IS NULL AND k_id = 1)
GROUP BY en.cat ORDER BY en.cat;
RESET sift.test_overlay_cancel;

-- =========================================================================
-- Part C: probe_members fact col_delta gate + Pck2Cache overlay with nchanged > 0
-- =========================================================================
CREATE TABLE pairs_c (
    k_id       int NOT NULL,
    e_id       int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
INSERT INTO pairs_c
SELECT 1 + ((e - 1) % 25), e, NULL FROM generate_series(1, 50) e;
CREATE UNIQUE INDEX pairs_c_act ON pairs_c (k_id, e_id) WHERE deleted_at IS NULL;

CREATE TABLE facts_c (
    id         bigint PRIMARY KEY,
    e_id       int NOT NULL,
    dim1       text NOT NULL,
    dt         date NOT NULL,
    val        float8 NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO facts_c
SELECT
    g,
    1 + ((g - 1) % 50),
    'd' || (g % 5),
    DATE '2025-01-01' + ((g - 1) / 50) % 180,
    ((g % 40) + 1)::float8,
    NULL
FROM generate_series(1, 20000) g;

CREATE INDEX facts_c_col ON facts_c
USING sift_col (id, e_id, dim1, dt, val, deleted_at)
WITH (key_order = 'e_id, dt', track_changes = 'id');

CREATE INDEX facts_c_scope ON facts_c
USING sift_scope (e_id, dt)
WITH (
    base = facts_c_col,
    pairs = 'pairs_c(e_id, k_id) using pairs_c_act',
    dims = 'dim1',
    measures = 'val'
) WHERE deleted_at IS NULL;

VACUUM (FREEZE, ANALYZE) facts_c, pairs_c;

-- Non-routing fact col_delta + pair INSERT + pair soft-delete simultaneously
UPDATE facts_c SET dim1 = 'd9' WHERE id = 100;
INSERT INTO pairs_c VALUES (1, 12, NULL);
UPDATE pairs_c SET deleted_at = now() WHERE k_id = 1 AND e_id = 1;

SELECT * FROM pg_temp.check_route('c1_route_probe_coldelta_and_pairs', $q$
    SELECT f.dim1, count(DISTINCT f.id + 0) AS d_id, round(sum(f.val)::numeric, 2) AS s
    FROM facts_c f
    WHERE f.deleted_at IS NULL
      AND f.e_id IN (SELECT e_id FROM pairs_c WHERE k_id = 1 AND deleted_at IS NULL)
    GROUP BY f.dim1 ORDER BY f.dim1
$q$);

DROP SCHEMA sc_unmaint_ov CASCADE;
