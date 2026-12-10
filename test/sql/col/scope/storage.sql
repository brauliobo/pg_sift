\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
CREATE FUNCTION test_scope_storage(regclass, regclass, regclass, text, text, integer, text, boolean DEFAULT true)
RETURNS jsonb AS '$libdir/pg_sift', 'sift_test_scope_storage' LANGUAGE C STRICT;

CREATE TABLE events (member int, at date, kind int, score int, seq int, label text, metrics jsonb);
INSERT INTO events
SELECT 1 + (i % 5 = 0)::int, DATE '2026-01-01' + i % 19, i % 3, i, i,
       CASE i % 7 WHEN 0 THEN NULL WHEN 1 THEN 'keep' ELSE 'drop' END,
       jsonb_build_object('a', 1.5, 'b', 4.5)
FROM generate_series(1, 4800) i;
CREATE INDEX events_filter ON events (member) WHERE (label = 'keep' OR kind = 2) AND score % 7 < 5 AND at <> DATE '2026-01-19';
CREATE INDEX events_all ON events (member);
CREATE INDEX events_summaries ON events USING sift_col (member) WHERE false;
CREATE INDEX events_off ON events USING sift_col (member, at, kind, score, seq, label, metrics)
WITH (paths = 'metrics.* float8', preagg = 'off');
CREATE INDEX events_default ON events USING sift_col (member, at, kind, score, seq, label, metrics)
WITH (paths = 'metrics.* float8', track_changes = 'ctid');

WITH actual AS MATERIALIZED (
  SELECT test_scope_storage('events_off', 'events_summaries', 'events_filter',
                            'kind', 'score, metrics.*: [2, 4]', 3, 'seq') AS v
), expected AS (
  SELECT count(*) AS n, sum(score) AS total FROM events
  WHERE member = 1 AND (label = 'keep' OR kind = 2) AND score % 7 < 5 AND at <> DATE '2026-01-19'
)
SELECT v->>'rows' = n::text AND v->>'sum' = total::text AS partial_cube,
       v->>'slice_rows' = n::text AND v->>'slice_sum' = total::text AS partial_l0,
       v @> '{"dims":1,"measures":3,"map_measures":2,"map_bins":1,"ring_leaf":4,"topk":3,"stored_topk":3}' AS custom_spec
FROM actual, expected;

WITH actual AS MATERIALIZED (
  SELECT test_scope_storage('events_default', 'events_summaries', 'events_all', '', 'score: [2, 4]', 5, '') AS v
), expected AS (
  SELECT count(*) AS n, sum(score) AS total FROM events WHERE member = 1
)
SELECT v->>'rows' = n::text AND v->>'sum' = total::text AS replacement_cube,
       v->>'slice_rows' = n::text AND v->>'slice_sum' = total::text AS full_l0,
       v @> '{"dims":0,"measures":1,"map_measures":0,"ring_leaf":-1,"topk":5,"stored_topk":5,"bins":[1,1,1,1,3836]}' AS explicit_empty_lists
FROM actual, expected;

CREATE INDEX events_other ON events (member) WHERE label = 'drop';
CREATE INDEX events_filter_summary ON events USING sift_col (member) WHERE false;
CREATE INDEX events_other_summary ON events USING sift_col (member) WHERE false;
SELECT (test_scope_storage('events_default', 'events_filter_summary', 'events_filter', '', 'score', 3, 'seq')->>'rows')::int > 0 AS built;
SELECT (test_scope_storage('events_default', 'events_other_summary', 'events_other', '', 'score', 3, 'seq')->>'rows')::int > 0 AS built;

DELETE FROM events WHERE score IN (1, 2, 4);
INSERT INTO events
SELECT 1, DATE '2026-02-01', i % 3, i, i, CASE WHEN i % 2 = 0 THEN 'keep' ELSE 'drop' END, '{}'
FROM generate_series(4801, 4824) i;
SELECT l0_slabs > 0 AS has_slab, dirty_rows > 0 AS has_deletes FROM sift.status('events_default');

WITH filters AS (
  SELECT 'events_filter_summary'::regclass AS target, 'events_filter'::regclass AS predicate, true AS first
  UNION ALL SELECT 'events_other_summary'::regclass, 'events_other'::regclass, false
), compare AS (
  SELECT first, test_scope_storage('events_default', target, predicate, '', 'score', 3, 'seq', false) AS v,
         (SELECT count(*) FROM events WHERE member = 1 AND
            CASE WHEN first THEN (label = 'keep' OR kind = 2) AND score % 7 < 5 AND at <> DATE '2026-01-19' ELSE label = 'drop' END) AS n,
         (SELECT sum(score) FROM events WHERE member = 1 AND
            CASE WHEN first THEN (label = 'keep' OR kind = 2) AND score % 7 < 5 AND at <> DATE '2026-01-19' ELSE label = 'drop' END) AS total
  FROM filters
)
SELECT first, (v->>'live_rows')::int = n AND (v->>'live_sum')::int = total AS live_parity
FROM compare ORDER BY first;

WITH actual AS MATERIALIZED (
  SELECT test_scope_storage('events_default', 'events_filter_summary', 'events_filter', '', 'score', 3, 'seq', false) AS v
), named AS (
  SELECT at, seq FROM events WHERE score <= 4800 AND member = 1 AND (label = 'keep' OR kind = 2) AND score % 7 < 5 AND at <> DATE '2026-01-19'
)
SELECT (v->>'latest_days')::int = (SELECT sum(at - DATE '2000-01-01') FROM (SELECT at FROM named ORDER BY at DESC LIMIT 6) AS t) AS latest_time,
       (v->>'latest_extra')::int = (SELECT sum(seq) FROM (SELECT seq FROM named ORDER BY seq DESC LIMIT 6) AS t) AS latest_extra
FROM actual;

CREATE TABLE empty_events (member int, at date, score int, f float8, n numeric);
CREATE INDEX empty_base ON empty_events USING sift_col (member, at, score, f, n);
CREATE INDEX empty_predicate ON empty_events (member);
SELECT test_scope_storage('empty_base', 'events_summaries', 'empty_predicate', 'f', 'score', 3, '');
SELECT test_scope_storage('empty_base', 'events_summaries', 'empty_predicate', 'at', 'score', 3, '');
SELECT test_scope_storage('empty_base', 'events_summaries', 'empty_predicate', 'n', 'score', 3, '');

CREATE TABLE doc_events (member int, at date, score int, doc jsonb);
INSERT INTO doc_events
SELECT 1, DATE '2026-01-01', i,
       CASE i % 3 WHEN 0 THEN '{}' WHEN 1 THEN '{"label":"a"}' ELSE '{"label":"b"}' END::jsonb
FROM generate_series(1, 2048) AS i;
CREATE INDEX doc_base ON doc_events USING sift_col (member, at, score, doc)
WITH (paths = 'doc.label text', preagg = 'cube("doc.label": score)');
CREATE INDEX doc_predicate ON doc_events (member);
SELECT test_scope_storage('doc_base', 'events_summaries', 'doc_predicate', '"doc.label"', 'score', 3, '') @> '{"rows":2048,"dims":1}' AS shredded_text;
SELECT bool_and(has_preagg) AS has_preagg FROM sift.col_granules('doc_base');
SELECT test_scope_storage('doc_base', 'events_summaries', 'doc_predicate', '', 'score: [2, 4]', 3, '')
       @> '{"rows":2048,"dims":0,"bins":[1,1,1,1,2044]}' AS single_day_bins;

CREATE TABLE wide_events USING sift_table AS
SELECT 1 AS member, DATE '2026-01-01' AS at, score, label
FROM (VALUES (1, repeat('a', 20000)), (2, NULL), (3, repeat('b', 20000))) AS v(score, label);
VACUUM (FREEZE) wide_events;
SELECT granules > 0 AS has_granules FROM sift.status('wide_events');
CREATE INDEX wide_predicate ON wide_events (member) WHERE label = repeat('a', 20000);
SELECT test_scope_storage('wide_events', 'events_summaries', 'wide_predicate', '', 'score', 3, '') @> '{"rows":1,"sum":1}' AS wide_predicate;
INSERT INTO wide_events VALUES (1, DATE '2026-01-02', 4, repeat('a', 20000)), (1, DATE '2026-01-02', 5, repeat('c', 20000));
SELECT test_scope_storage('wide_events', 'events_summaries', 'wide_predicate', '', 'score', 3, '', false)
       @> '{"live_rows":2,"live_sum":5}' AS wide_slab_predicate;

DROP TABLE events, empty_events, doc_events, wide_events;
DROP FUNCTION test_scope_storage(regclass, regclass, regclass, text, text, integer, text, boolean);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
