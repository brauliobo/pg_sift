\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\set parts 8
CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
    LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
CREATE TEMP TABLE runs (n serial, label text, wal bigint, more bool);
CREATE TEMP TABLE work (label text, opens bigint, decoded bigint, findings bigint);

\ir test/common/sql/col/f2/derived_refresh_fixture.sql
SELECT 'fixture', sum(nparts - l0_parts), sum(total_rows) FROM sift._test_f2_partitions('events_col');
DELETE FROM events WHERE id = 70128;
VACUUM (FREEZE, ANALYZE) events;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT 'one change', NOT busy, NOT more FROM pg_temp.step('totals', 10, 0);
SELECT 'one change work', base_rows_rescanned, prior_payload_opens FROM sift._test_f2_preagg_dir_stats(true);
SELECT 'one change integrity', count(*) = 0 FROM sift.check('totals', true);
DROP TABLE events;

\ir test/common/sql/col/f2/derived_refresh_fixture.sql
DELETE FROM events WHERE id % 10000 = 128;
VACUUM (FREEZE, ANALYZE) events;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
INSERT INTO runs (label, wal, more) SELECT 'single', wal, more FROM pg_temp.step('totals', 10, 0);
INSERT INTO work SELECT 'single', prior_payload_opens, base_rows_rescanned, (SELECT count(*) FROM sift.check('totals', true))
FROM sift._test_f2_preagg_dir_stats(true);
DROP TABLE events;

\ir test/common/sql/col/f2/derived_refresh_fixture.sql
DELETE FROM events WHERE id % 10000 = 128;
VACUUM (FREEZE, ANALYZE) events;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
INSERT INTO runs (label, wal, more) SELECT 'split', wal, more FROM pg_temp.step('totals', 10, 67068864);
SELECT 'INSERT INTO runs (label, wal, more) SELECT ''split'', s.wal, s.more FROM '
    '(SELECT more FROM runs ORDER BY n DESC LIMIT 1) l, LATERAL pg_temp.step(''totals'', 10, 67068864) s WHERE l.more'
FROM generate_series(1, 2 * :parts) \gexec
INSERT INTO work SELECT 'split', prior_payload_opens, base_rows_rescanned, (SELECT count(*) FROM sift.check('totals', true))
FROM sift._test_f2_preagg_dir_stats(true);
SELECT 'split finished', NOT more FROM runs ORDER BY n DESC LIMIT 1;
SELECT 'owners', bool_and(backend_visits > 0) AND count(*) = 2
FROM sift._test_phases()
WHERE phase_id = 'col.derived.locality' AND unit = 'count' AND resource_id IN (
    'merge_settled_epochs.visits',
    'range_clean_in_plan.visits');
SELECT 'split claims', count(*) > 1 FROM runs WHERE label = 'split';
SELECT label, opens, decoded, findings FROM work ORDER BY label;
SELECT 'split wal within a quarter of one claim', p.wal <= s.wal * 5 / 4
FROM (SELECT sum(wal) wal FROM runs WHERE label = 'split') p, (SELECT sum(wal) wal FROM runs WHERE label = 'single') s;
DROP TABLE events;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
