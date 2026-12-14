\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=64,l0_slab_flush_rows=64';
SET statement_timeout = '15s';
CREATE TEMP TABLE baseline(k int, v int);
CREATE PROCEDURE pg_temp.exercise(n int, as_table bool DEFAULT false) LANGUAGE plpgsql AS $$
DECLARE
    gate int := 7600 + sift._test_phase('SIFT_F2_GATE_COMPACT');
    held int;
    participants int;
    locked int;
    coordinator int;
    plan jsonb;
    target regclass;
BEGIN
    IF as_table THEN
        CREATE TABLE readings(k int, v int) USING sift_table;
        PERFORM sift.table_set_option('readings', 'key_order', 'k');
        target := 'readings';
    ELSE
        CREATE TABLE readings(k int, v int);
        CREATE INDEX readings_idx ON readings USING sift_col(k, v) WITH (key_order = 'k');
        target := 'readings_idx';
    END IF;
    PERFORM sift._test_f2_split_many(target, 1, NULL, 7, 1024);
    COMMIT;
    FOR b IN 0..7 LOOP
        INSERT INTO readings SELECT p*1024 + b*64 + i, i FROM generate_series(0,7) p, generate_series(0,63) i;
        COMMIT;
        IF NOT as_table THEN
            PERFORM sift._test_f2_slab_flush(target, part_id, key_lo) FROM sift._test_f2_partitions(target);
            COMMIT;
        END IF;
    END LOOP;
    IF (SELECT count(*) FROM sift._test_f2_partitions(target) WHERE nparts > 0 OR has_slab) <> 8 THEN
        RAISE EXCEPTION 'expected eight dirty partitions';
    END IF;
    PERFORM dblink_connect('m', format('dbname=%L user=%L', current_database(), current_user));
    PERFORM dblink_exec('m', format('SET max_parallel_maintenance_workers = %s', n));
    PERFORM dblink_exec('m', 'SET sift.async_maintenance = off');
    PERFORM dblink_exec('m', 'SET sift.test_phase_gate = 7600');
    SELECT pid INTO coordinator FROM dblink('m', 'SELECT pg_backend_pid()') AS t(pid int);
    PERFORM pg_advisory_lock(gate);
    FOR attempt IN 1..CASE WHEN n > 1 AND NOT as_table THEN 2 ELSE 1 END LOOP
        PERFORM dblink_send_query('m', format('SELECT busy FROM sift.maintain(%L)', target));
        LOOP
            WITH locks AS MATERIALIZED (SELECT * FROM pg_locks)
            SELECT count(DISTINCT c.objid), count(DISTINCT c.pid)
            INTO held, participants
            FROM locks c JOIN locks g USING (pid)
            WHERE c.locktype = 'advisory' AND c.classid = target AND c.granted AND c.mode = 'ExclusiveLock'
              AND g.locktype = 'advisory' AND g.classid = 0 AND g.objid = gate AND NOT g.granted;
            EXIT WHEN held = n AND participants = n;
            IF dblink_is_busy('m') = 0 THEN
                PERFORM * FROM dblink_get_result('m') AS r(busy bool);
                RAISE EXCEPTION 'only % of % partitions reached the compaction gate', held, n;
            END IF;
        END LOOP;
        -- Check RowExclusiveLock on a fresh snapshot once all participants are parked at the gate:
        -- GetLockStatusData() reads fastpath relation locks before the main lock table, so a worker
        -- that acquires both during one scan can show advisory locks without its fastpath lock yet.
        IF n > 1 THEN
            WITH locks AS MATERIALIZED (SELECT * FROM pg_locks)
            SELECT count(DISTINCT c.pid), count(DISTINCT r.pid)
            INTO participants, locked
            FROM locks c JOIN locks g USING (pid)
            LEFT JOIN locks r ON r.pid = c.pid AND r.relation = target AND r.granted AND r.mode = 'RowExclusiveLock'
            WHERE c.locktype = 'advisory' AND c.classid = target AND c.granted AND c.mode = 'ExclusiveLock'
              AND g.locktype = 'advisory' AND g.classid = 0 AND g.objid = gate AND NOT g.granted;
            IF locked <> participants THEN
                RAISE EXCEPTION 'compaction reached the gate without a partition worker lock';
            END IF;
        END IF;
        EXIT WHEN n = 1 OR as_table OR attempt = 2;
        PERFORM pg_cancel_backend(coordinator);
        BEGIN
            PERFORM * FROM dblink_get_result('m') AS r(busy bool);
            RAISE EXCEPTION 'maintenance was not cancelled';
        EXCEPTION WHEN query_canceled THEN
            NULL;
        END;
        PERFORM * FROM dblink_get_result('m') AS r(busy bool);
    END LOOP;
    IF NOT as_table AND (SELECT done FROM sift._test_f2_compact(target, 1, NULL,
        ARRAY(SELECT part_gen FROM sift._test_f2_parts(target, 1, NULL)))) THEN
        RAISE EXCEPTION 'a second compactor acquired the same partition';
    END IF;
    DELETE FROM readings WHERE v = 3;
    INSERT INTO readings SELECT p*1024 + 900, 90 FROM generate_series(0,7) p;
    COMMIT;
    PERFORM pg_advisory_unlock(gate);
    IF (SELECT busy FROM dblink_get_result('m') AS r(busy bool)) THEN
        RAISE EXCEPTION 'maintenance skipped';
    END IF;
    PERFORM * FROM dblink_get_result('m') AS r(busy bool);
    IF EXISTS (SELECT FROM sift.check(target, true)) THEN
        RAISE EXCEPTION 'integrity check failed';
    END IF;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_bitmapscan = off;
    IF n = 1 THEN
        INSERT INTO baseline TABLE readings;
    END IF;
    SET LOCAL enable_seqscan = off;
    SET LOCAL enable_bitmapscan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) SELECT * FROM readings WHERE k >= 0' INTO plan;
    IF NOT as_table AND plan::text NOT LIKE '%readings_idx%' THEN
        RAISE EXCEPTION 'index not used';
    END IF;
    CREATE TEMP TABLE actual ON COMMIT DROP AS SELECT * FROM readings WHERE k >= 0;
    IF EXISTS ((TABLE baseline EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE baseline)) THEN
        RAISE EXCEPTION 'different rows';
    END IF;
    IF as_table THEN
        PERFORM dblink_exec('m', 'VACUUM readings');
    END IF;
    IF n > 1 AND NOT (SELECT covered FROM dblink('m', format($query$
        SELECT count(*) = 4 AND bool_and(backend_visits > 0) FROM sift._test_phases()
        WHERE phase_id = 'core.maint.partition' AND unit = 'count'
          AND (resource_id = 'drain.visits' OR CASE WHEN %L::bool
               THEN resource_id IN ('settle_all.visits', 'table_vacuum.visits', 'relation_vacuum.visits')
               ELSE resource_id IN ('compact_foreground.visits', 'index_window.visits', 'index_vacuum.visits')
          END)
    $query$, as_table)) AS t(covered bool)) THEN
        RAISE EXCEPTION 'missing partition maintenance visits';
    END IF;
    PERFORM dblink_disconnect('m');
    DROP TABLE readings;
END $$;
CALL pg_temp.exercise(1);
CALL pg_temp.exercise(4);
CALL pg_temp.exercise(4, true);
SELECT count(*) FROM baseline;
DROP TABLE baseline;
DROP EXTENSION dblink, pg_sift_test, pg_sift;
