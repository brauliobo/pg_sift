-- Regression test for Wave 16 10x Speed Batch 4A:
-- 1. v3_days_scan() L1/root time pruning, need_c measure filtering, and
--    single-pass coalesced DayBlock on cross-month rolling windows.
-- 2. out_price_delta() has_cover_probe cost fix for registered covering scopes
--    (no +0.5225 * pairs_rows cost cliff).
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
SET TimeZone = 'UTC';

CREATE SCHEMA v3_days_prune_and_cover_cost;
SET search_path TO v3_days_prune_and_cover_cost, public;

-- ============================================================================
-- Part 1: V3 day-range scan (cross-month coalescing, L1/root pruning, need_c)
-- ============================================================================
CREATE TABLE bucket_members (
    bucket_id int NOT NULL,
    member_id int NOT NULL,
    removed_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX bucket_members_active_idx
    ON bucket_members (bucket_id, member_id)
    WHERE removed_at IS NULL;

CREATE TABLE events (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    channel_id int NOT NULL,
    event_date date NOT NULL,
    removed_at timestamp,
    metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO bucket_members (bucket_id, member_id, removed_at)
SELECT 10 + (m % 4), m, NULL FROM generate_series(1, 80) m;

INSERT INTO events (id, member_id, channel_id, event_date, removed_at, metrics)
SELECT
    g,
    1 + (g % 80),
    1 + (g % 4),
    DATE '2024-01-01' + (g % 730),
    NULL,
    jsonb_build_object(
        'm0', round((4.0 + ((g * 7) % 60) / 10.0)::numeric, 1),
        'm1', round((3.0 + ((g * 11) % 70) / 10.0)::numeric, 1),
        'm2', round((5.0 + ((g * 13) % 50) / 10.0)::numeric, 1),
        'm3', round((2.0 + ((g * 17) % 80) / 10.0)::numeric, 1)
    )
FROM generate_series(1, 14400) g;

CREATE INDEX events_col ON events USING sift_col (
    id, member_id, channel_id, event_date, removed_at, metrics
) WITH (
    key_order = 'member_id, event_date',
    paths = 'metrics.* float8',
    preagg = basic
);

CREATE INDEX events_scope_bucket ON events USING sift_scope (member_id, event_date) WITH (
    base = events_col,
    pairs = 'bucket_members(member_id, bucket_id) using bucket_members_active_idx',
    dims = 'channel_id',
    measures = 'channel_id, metrics.*: [6.0, 8.0]'
) WHERE removed_at IS NULL;

VACUUM (FREEZE, ANALYZE) bucket_members, events;

CREATE FUNCTION check_dayrange(p_label text, p_sql text, p_expect_dayblocks int)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    l text;
    has_sift_explain boolean := current_setting('server_version_num')::int >= 180000;
    saw_summary boolean := false;
    saw_work text := '';
    d1 int;
    d2 int;
BEGIN
    IF has_sift_explain THEN
        FOR l IN EXECUTE 'EXPLAIN (ANALYZE, SIFT, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || p_sql LOOP
            IF l LIKE '%Custom Scan (Sift Scope Summary)%' THEN
                saw_summary := true;
            END IF;
            IF l LIKE '%Scope Summary Work:%' THEN
                saw_work := btrim(l);
            END IF;
        END LOOP;
    ELSE
        FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || p_sql LOOP
            IF l LIKE '%Custom Scan (Sift Scope Summary)%' THEN
                saw_summary := true;
            END IF;
        END LOOP;
    END IF;
    IF NOT saw_summary THEN
        RAISE EXCEPTION '%: expected Sift Scope Summary', p_label;
    END IF;
    IF has_sift_explain AND p_expect_dayblocks >= 0 AND saw_work NOT LIKE ('%dayblocks=' || p_expect_dayblocks || ',%') THEN
        RAISE EXCEPTION '%: expected dayblocks=%, got %', p_label, p_expect_dayblocks, saw_work;
    END IF;

    EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || p_sql;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || p_sql;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO d1 FROM (SELECT * FROM _on EXCEPT ALL SELECT * FROM _off) x;
    SELECT count(*) INTO d2 FROM (SELECT * FROM _off EXCEPT ALL SELECT * FROM _on) x;
    DROP TABLE _on;
    DROP TABLE _off;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION '%: parity mismatch on_minus_off=% off_minus_on=%', p_label, d1, d2;
    END IF;
    RETURN p_label || ': ok';
END $$;

SELECT check_dayrange(
    'cross_month_single_dayblock',
    $q$
    SELECT count(*) AS cnt, round(avg((metrics->>'m0')::float8)::numeric, 6) AS avg_m0
    FROM events
    WHERE removed_at IS NULL
      AND event_date >= DATE '2025-11-15' AND event_date <= DATE '2025-12-15'
      AND member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
    $q$,
    1
);

SELECT check_dayrange(
    'single_day_count_only',
    $q$
    SELECT count(*) AS cnt
    FROM events
    WHERE removed_at IS NULL
      AND event_date >= DATE '2025-11-15' AND event_date <= DATE '2025-11-15'
      AND member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
    $q$,
    1
);

SELECT check_dayrange(
    'partial_month_partial',
    $q$
    SELECT count(*) AS cnt,
           round(avg((metrics->>'m0')::float8)::numeric, 6) AS avg_m0,
           round(avg((metrics->>'m2')::float8)::numeric, 6) AS avg_m2
    FROM events
    WHERE removed_at IS NULL
      AND event_date >= DATE '2025-10-15' AND event_date <= DATE '2025-12-15'
      AND member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
    $q$,
    2
);

SELECT check_dayrange(
    'out_of_range_before',
    $q$
    SELECT count(*) AS cnt, round(avg((metrics->>'m0')::float8)::numeric, 6) AS avg_m0
    FROM events
    WHERE removed_at IS NULL
      AND event_date >= DATE '2023-01-01' AND event_date <= DATE '2023-01-10'
      AND member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
    $q$,
    -1
);

SELECT check_dayrange(
    'out_of_range_after',
    $q$
    SELECT count(*) AS cnt, round(avg((metrics->>'m0')::float8)::numeric, 6) AS avg_m0
    FROM events
    WHERE removed_at IS NULL
      AND event_date >= DATE '2027-01-01' AND event_date <= DATE '2027-01-10'
      AND member_id IN (SELECT member_id FROM bucket_members WHERE removed_at IS NULL AND bucket_id IN (10))
    $q$,
    -1
);

-- ============================================================================
-- Part 2: Two-scope cover-probe cost fix (no +0.5225 * pairs_rows cost cliff)
-- ============================================================================
CREATE TABLE big_bucket_members (
    bucket_id int NOT NULL,
    member_id int NOT NULL,
    removed_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX big_bucket_members_active_idx
    ON big_bucket_members (bucket_id, member_id)
    WHERE removed_at IS NULL;
CREATE INDEX big_bucket_members_rev_idx
    ON big_bucket_members (member_id, bucket_id)
    WHERE removed_at IS NULL;

CREATE TABLE owner_links (
    owner_id int NOT NULL,
    member_id int,
    bucket_id int,
    removed_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX owner_links_member_idx
    ON owner_links (member_id, owner_id)
    WHERE removed_at IS NULL AND member_id IS NOT NULL;
CREATE UNIQUE INDEX owner_links_bucket_idx
    ON owner_links (bucket_id, owner_id)
    WHERE removed_at IS NULL AND bucket_id IS NOT NULL;

CREATE TABLE events2 (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    channel_id int NOT NULL,
    event_date date NOT NULL,
    removed_at timestamp,
    metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO big_bucket_members (bucket_id, member_id, removed_at)
SELECT 100, g, NULL FROM generate_series(1, 3000) g;

INSERT INTO owner_links (owner_id, member_id, bucket_id, removed_at)
VALUES (7, NULL, 100, NULL);

INSERT INTO events2 (id, member_id, channel_id, event_date, removed_at, metrics)
SELECT
    g,
    1 + (g % 3000),
    1 + (g % 3),
    DATE '2025-11-01' + (g % 30),
    NULL,
    jsonb_build_object('m0', round((4.0 + (g % 60) / 10.0)::numeric, 1))
FROM generate_series(1, 12000) g;

CREATE INDEX events2_col ON events2 USING sift_col (
    id, member_id, channel_id, event_date, removed_at, metrics
) WITH (
    key_order = 'member_id, event_date',
    paths = 'metrics.* float8',
    preagg = basic
);

CREATE INDEX events2_scope_bucket ON events2 USING sift_scope (member_id, event_date) WITH (
    base = events2_col,
    pairs = 'big_bucket_members(member_id, bucket_id) using big_bucket_members_active_idx',
    dims = 'channel_id',
    measures = 'channel_id, metrics.*: [6.0, 8.0]'
) WHERE removed_at IS NULL;

CREATE INDEX events2_scope_owner ON events2 USING sift_scope (member_id, event_date) WITH (
    base = events2_col,
    pairs = 'owner_links(member_id, owner_id) using owner_links_member_idx | owner_links(bucket_id, owner_id) using owner_links_bucket_idx via big_bucket_members(bucket_id, member_id) using big_bucket_members_active_idx',
    dims = 'channel_id',
    measures = 'channel_id, metrics.*: [6.0, 8.0]'
) WHERE removed_at IS NULL;

VACUUM (FREEZE, ANALYZE) big_bucket_members, owner_links, events2;

CREATE FUNCTION check_two_scope_cover() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q text := $q$
        SELECT count(*) AS cnt, round(avg((metrics->>'m0')::float8)::numeric, 6) AS avg_m0
        FROM events2
        WHERE removed_at IS NULL
          AND event_date >= DATE '2025-11-01' AND event_date <= DATE '2025-11-30'
          AND member_id IN (
              SELECT member_id FROM owner_links WHERE removed_at IS NULL AND owner_id IN (7) AND member_id IS NOT NULL
              UNION
              SELECT bm.member_id FROM owner_links ol
              INNER JOIN big_bucket_members bm ON bm.bucket_id = ol.bucket_id AND bm.removed_at IS NULL
              WHERE ol.removed_at IS NULL AND ol.owner_id IN (7)
          )
          AND member_id IN (SELECT member_id FROM big_bucket_members WHERE removed_at IS NULL AND bucket_id IN (100))
    $q$;
    j jsonb;
    custom_name text;
    total_cost numeric;
    d1 int;
    d2 int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    custom_name := j->0->'Plan'->>'Custom Plan Provider';
    total_cost := (j->0->'Plan'->>'Total Cost')::numeric;
    IF custom_name IS DISTINCT FROM 'Sift Scope Summary' THEN
        RAISE EXCEPTION 'two_scope_cover_probe: expected Sift Scope Summary, got % (cost=%)', custom_name, total_cost;
    END IF;
    IF total_cost > 50 THEN
        RAISE EXCEPTION 'two_scope_cover_probe: unexpected cost cliff: %', total_cost;
    END IF;

    EXECUTE 'CREATE TEMP TABLE _on2 ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _off2 ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO d1 FROM (SELECT * FROM _on2 EXCEPT ALL SELECT * FROM _off2) x;
    SELECT count(*) INTO d2 FROM (SELECT * FROM _off2 EXCEPT ALL SELECT * FROM _on2) x;
    DROP TABLE _on2;
    DROP TABLE _off2;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION 'two_scope_cover_probe: parity mismatch % / %', d1, d2;
    END IF;
    RETURN 'two_scope_cover_probe: ok';
END $$;

SELECT check_two_scope_cover();

DROP SCHEMA v3_days_prune_and_cover_cost CASCADE;
