\set ECHO none
\set ON_ERROR_STOP on
\set QUIET on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
SET check_function_bodies = off;
CREATE EXTENSION pg_sift_test CASCADE;
\set parts 8
\set tight 67098864
\set loose 67028864
CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
    LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
CREATE FUNCTION pg_temp.ledger_work(OUT pages bigint, OUT records bigint)
    RETURNS record AS '$libdir/pg_sift', 'sift_test_ledger_work' LANGUAGE C;
CREATE TEMP TABLE runs (n serial, label text, wal bigint, more bool, busy bool);
CREATE TEMP TABLE work (label text, claims bigint, decoded bigint, payload bigint, pages bigint, records bigint,
    wal bigint, blocks bigint, findings bigint);
CREATE PROCEDURE pg_temp.claim(text, int, text DEFAULT 'totals') LANGUAGE sql AS $$
    INSERT INTO runs (label, wal, more, busy) SELECT $1, s.wal, s.more, s.busy FROM pg_temp.step($3::regclass, 10, $2) s
    WHERE coalesce((SELECT more FROM runs WHERE label = $1 ORDER BY n DESC LIMIT 1), true);
$$;
CREATE FUNCTION pg_temp.record(text) RETURNS void LANGUAGE sql AS $$
    INSERT INTO work SELECT $1, (SELECT count(*) FROM runs WHERE label = $1), d.base_rows_rescanned, d.payload_bytes_written,
        l.pages, l.records, (SELECT sum(wal) FROM runs WHERE label = $1), pg_relation_size('totals') / 8192,
        (SELECT count(*) FROM sift.check('totals', true))
    FROM sift._test_f2_preagg_dir_stats(true) d, pg_temp.ledger_work() l;
$$;
CREATE FUNCTION pg_temp.start() RETURNS void LANGUAGE sql AS $$
    SELECT sift._test_f2_preagg_dir_stats(true);
    SELECT pg_temp.ledger_work();
$$;
CREATE FUNCTION pg_temp.parity() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    diff bigint;
BEGIN
    SET LOCAL sift.agg_force = on;
    CREATE TEMP TABLE sift_res ON COMMIT DROP AS SELECT item_id, date_trunc('month', day::timestamp) m, category,
        count(*) c, sum(e.value::float8) s FROM events CROSS JOIN LATERAL jsonb_each_text(scores) e GROUP BY 1, 2, 3;
    SET LOCAL sift.agg_force = off;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_bitmapscan = off;
    CREATE TEMP TABLE pg_res ON COMMIT DROP AS SELECT item_id, date_trunc('month', day::timestamp) m, category,
        count(*) c, sum(e.value::float8) s FROM events CROSS JOIN LATERAL jsonb_each_text(scores) e GROUP BY 1, 2, 3;
    SELECT count(*) INTO diff FROM ((TABLE sift_res EXCEPT ALL TABLE pg_res) UNION ALL (TABLE pg_res EXCEPT ALL TABLE sift_res)) d;
    DROP TABLE sift_res, pg_res;
    RETURN diff;
END $$;
CREATE FUNCTION pg_temp.merge(bool) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO events SELECT 9 * 10000 + i, 9 * 1000 + (i - 1) / 128 + 1, DATE '2025-01-01' + i % 100, i % 8,
        jsonb_build_object('m1', i % 10, 'm2', i % 9), 'tail' FROM generate_series(1, 256) i;
    PERFORM sift._test_f2_stage_flush('events_col');
    PERFORM sift._test_f2_slab_flush('events_col', part_id, key_lo) FROM sift._test_f2_partitions('events_col') WHERE has_slab;
    PERFORM sift._test_f2_compact('events_col', p.part_id, p.key_lo,
        ARRAY(SELECT part_gen FROM sift._test_f2_parts('events_col', p.part_id, p.key_lo) WHERE $1 OR level = 0))
    FROM sift._test_f2_partitions('events_col') p WHERE l0_parts > 0;
END $$;

-- Two deleted rows in every source part dirty 16 granules. One claim publishes them at once.
\ir test/common/sql/col/f2/derived_refresh_fixture.sql
SELECT 'fixture', sum(nparts - l0_parts), sum(total_rows) FROM sift._test_f2_partitions('events_col');
DELETE FROM events WHERE id % 10000 IN (128, 1152);
VACUUM (FREEZE, ANALYZE) events;
SELECT pg_temp.start() \g /dev/null
SELECT format('CALL pg_temp.claim(%L, %s)', 'single', 0) FROM generate_series(1, 1) \gexec
SELECT pg_temp.record('single') \g /dev/null
SELECT 'single parity', pg_temp.parity();
DROP TABLE events;

-- The same change under a budget that fits one granule per claim: each claim checkpoints a resume cursor.
\ir test/common/sql/col/f2/derived_refresh_fixture.sql
DELETE FROM events WHERE id % 10000 IN (128, 1152);
VACUUM (FREEZE, ANALYZE) events;
SELECT pg_temp.start() \g /dev/null
SELECT format('CALL pg_temp.claim(%L, %s)', 'split', :tight) FROM generate_series(1, 40) \gexec
SELECT pg_temp.record('split') \g /dev/null
SELECT 'split parity', pg_temp.parity();
DROP TABLE events;

-- A compaction lands between checkpoints: new rows merge into a new source (compatible), or every source
-- merges into one (incompatible), so the resume cursor names a source that no longer exists.
\ir test/common/sql/col/f2/derived_refresh_fixture.sql
DELETE FROM events WHERE id % 10000 IN (128, 1152);
VACUUM (FREEZE, ANALYZE) events;
SELECT pg_temp.start() \g /dev/null
SELECT format('CALL pg_temp.claim(%L, %s)', 'new source', :tight) FROM generate_series(1, 6) \gexec
SELECT pg_temp.merge(false) \g /dev/null
SELECT format('CALL pg_temp.claim(%L, %s)', 'new source', :tight) FROM generate_series(1, 40) \gexec
SELECT pg_temp.record('new source') \g /dev/null
SELECT 'new source parity', pg_temp.parity();
DROP TABLE events;

\ir test/common/sql/col/f2/derived_refresh_fixture.sql
DELETE FROM events WHERE id % 10000 IN (128, 1152);
VACUUM (FREEZE, ANALYZE) events;
SELECT pg_temp.start() \g /dev/null
SELECT format('CALL pg_temp.claim(%L, %s)', 'one source', :tight) FROM generate_series(1, 6) \gexec
SELECT pg_temp.merge(true) \g /dev/null
SELECT 'one source', count(*) FROM sift._test_f2_parts('events_col', 1, NULL);
SELECT format('CALL pg_temp.claim(%L, %s)', 'one source', :loose) FROM generate_series(1, 80) \gexec
SELECT pg_temp.record('one source') \g /dev/null
SELECT 'one source parity', pg_temp.parity();
DROP TABLE events;

-- A second index checkpoints before every source merges into one, and resumes after the first index caught up.
\ir test/common/sql/col/f2/derived_refresh_fixture.sql
CREATE INDEX later ON events USING sift_preagg (item_id, date_trunc('month', day::timestamp), category)
    WITH (granularity = 'granule', unnest = 'scores.*', measures = 'avg(value), count(distinct id)', refresh = 'manual');
DELETE FROM events WHERE id % 10000 IN (128, 1152);
VACUUM (FREEZE, ANALYZE) events;
SELECT format('CALL pg_temp.claim(%L, %s, %L)', 'later', :tight, 'later') FROM generate_series(1, 6) \gexec
SELECT 'later resumes', bool_and(more), count(*) FROM runs WHERE label = 'later';
SELECT pg_temp.merge(true) \g /dev/null
SELECT format('CALL pg_temp.claim(%L, %s)', 'first', :loose) FROM generate_series(1, 80) \gexec
SELECT format('CALL pg_temp.claim(%L, %s, %L)', 'later', :loose, 'later') FROM generate_series(1, 80) \gexec
SELECT 'later findings', (SELECT count(*) FROM sift.check('later', true)), (SELECT count(*) FROM sift.check('totals', true));
DROP INDEX totals;
SELECT 'later parity', pg_temp.parity();
DROP TABLE events;

SELECT label, NOT bool_or(busy), NOT (array_agg(more ORDER BY n DESC))[1] FROM runs GROUP BY label ORDER BY label;
SELECT label, decoded, findings FROM work ORDER BY label;
SELECT 'checkpoints', count(*) - 1 >= 12 FROM runs WHERE label = 'split';
SELECT 'each changed granule decoded once', p.decoded = s.decoded AND p.payload = s.payload
FROM work s, work p WHERE s.label = 'single' AND p.label = 'split';
-- Published ceilings: a checkpoint reads the whole directory once and writes about one directory page.
SELECT 'directory read once per claim', p.pages <= p.claims * (s.pages + 2) AND p.records <= p.claims * (s.records + 8)
FROM work s, work p WHERE s.label = 'single' AND p.label = 'split';
SELECT 'one directory page of wal per checkpoint', p.wal <= s.wal + (p.claims - 1) * 8192
FROM work s, work p WHERE s.label = 'single' AND p.label = 'split';
SELECT 'index blocks', p.blocks <= s.blocks + 4
FROM work s, work p WHERE s.label = 'single' AND p.label = 'split';
SELECT 'new source decoded once', n.decoded = s.decoded + 256 FROM work s, work n WHERE s.label = 'single' AND n.label = 'new source';
SELECT 'one source decoded once', o.decoded <= s.decoded + 16384 + 256 FROM work s, work o WHERE s.label = 'single' AND o.label = 'one source';
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
