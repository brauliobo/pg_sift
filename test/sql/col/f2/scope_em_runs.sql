\set ECHO none
\pset format unaligned
\pset tuples_only on
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET min_parallel_table_scan_size = 0;
SET maintenance_work_mem = '32MB';
SET jit = off;
SET timezone = 'UTC';

CREATE TABLE members (member_id int, grp int, PRIMARY KEY (member_id, grp));
INSERT INTO members SELECT i, i % 8 FROM generate_series(0, 4095) i;
CREATE TABLE events (id int PRIMARY KEY, member_id int, day date, amount int)
    WITH (parallel_workers = 2, autovacuum_enabled = false);
CREATE FUNCTION pg_temp.populate(stride int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    -- 131,072 rows (8 days x 16,384) needed to force multi-run scope EM partitioning.
    INSERT INTO events
    SELECT i, i % 512 + stride * (i / 16384),
           -- 8 days x 16,384 rows to force multi-run scope EM partitioning.
           date '2025-01-01' + i / 16384, i % 97 FROM generate_series(0, 131071) i;
    CREATE INDEX events_base ON events USING sift_col (day, id, member_id, amount)
        WITH (key_order = 'day, id', time_slice = 'day', preagg = 'off', track_changes = 'ctid');
END $$;
CREATE FUNCTION pg_temp.trial(workers int, budget int) RETURNS TABLE
    (launched int, retained boolean, stored boolean, correct boolean) LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    q text := 'SELECT count(*), sum(amount) FROM events JOIN members USING (member_id) WHERE grp = 0';
    actual record;
BEGIN
    PERFORM set_config('max_parallel_maintenance_workers', workers::text, true);
    PERFORM set_config('sift.test_limits', 'scope_build_mem_min=1048576,scope_em_budget=' || budget, true);
    SET LOCAL sift.test_par_workers = 0;
    CREATE INDEX events_scope ON events USING sift_scope (member_id, day)
        WITH (base = 'events_base', pairs = 'members(member_id, grp)', measures = 'amount');
    launched := current_setting('sift.test_par_workers')::int;
    SELECT entity_month_raw_bytes > 0 INTO retained FROM sift.scope_section_sizes('events_scope');
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) ' || q INTO plan;
    stored := jsonb_path_exists(plan, '$.**."Scope Source" ? (@ == "Stored summary")');
    EXECUTE q INTO actual;
    -- Matches the 131,072-row event table created above for exact parity check.
    SELECT actual = ROW(count(*), sum(i % 97)) INTO correct FROM generate_series(0, 131071, 8) i;
    DROP INDEX events_scope;
    PERFORM pg_stat_force_next_flush();
    RETURN NEXT;
END $$;

SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=128';
-- Each of eight days adds 512 distinct members, twice the full-build limit in total.
SELECT pg_temp.populate(512);
VACUUM (FREEZE, ANALYZE) events, members;
SELECT count(*) FROM sift.parts('events_base') WHERE level > 0;
SELECT * FROM pg_temp.trial(0, 2097152);
SELECT temp_bytes AS b FROM pg_stat_database WHERE datname = current_database() \gset
SELECT * FROM pg_temp.trial(2, 65536);
SELECT temp_bytes - :b BETWEEN 1 AND 330000 AS sparse_bytes FROM pg_stat_database WHERE datname = current_database();

DROP INDEX events_base;
TRUNCATE events;
-- Overlap leaves 1856 member-months. Each batch contains both repeated and new members.
SELECT pg_temp.populate(192);
VACUUM (FREEZE, ANALYZE) events;
SELECT * FROM pg_temp.trial(0, 2097152);
SELECT * FROM pg_temp.trial(2, 65536);
SELECT temp_bytes AS b FROM pg_stat_database WHERE datname = current_database() \gset
SELECT * FROM pg_temp.trial(0, 65536);
SELECT temp_bytes - :b BETWEEN 1 AND 460000 AS spill_bytes FROM pg_stat_database WHERE datname = current_database();
-- The leader stitches every member range, even if workers claimed all of them.
SELECT count(*) = 7 AND bool_and(backend_visits > 0) FILTER (WHERE resource_id <> 'merge_members.visits')
    AND sum(backend_visits) FILTER (WHERE resource_id = 'em_stitch.visits') = 3
FROM sift._test_phases()
WHERE phase_id = 'scope.build.members' AND unit = 'count'
    AND resource_id IN ('em_hll_union.visits', 'em_finish.visits', 'em_spill.visits', 'em_split.visits',
                        'em_stitch.visits', 'merge_members.visits', 'stitch_members.visits');
DROP INDEX events_base;
TRUNCATE events;
-- 2304 entries exceed the exact cutoff of 2048 but lie below the early rejection threshold.
SELECT pg_temp.populate(256);
VACUUM (FREEZE, ANALYZE) events;
SELECT * FROM pg_temp.trial(0, 2097152);
SELECT * FROM pg_temp.trial(2, 65536);
DROP TABLE events, members;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
