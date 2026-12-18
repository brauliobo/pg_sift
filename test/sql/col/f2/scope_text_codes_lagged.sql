\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=128';
CREATE SCHEMA scope_text_codes_lagged;
SET search_path = scope_text_codes_lagged, public;
CREATE TABLE members (id int, grp int, PRIMARY KEY (id, grp));
INSERT INTO members SELECT i, i % 4 FROM generate_series(1, 64) i;
CREATE TABLE events (id int, day date, kind int, a text, b text, score int);
INSERT INTO events
SELECT i % 64 + 1, date '2025-01-01', i % 3, 'a' || i % 40, CASE WHEN i % 7 = 0 THEN NULL ELSE 'b' || i % 6 END, i % 11
FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) events, members;
CREATE INDEX events_base ON events USING sift_col (id, day, kind, a, b, score)
	WITH (key_order = 'id, day', preagg = 'off', track_changes = 'ctid');
CREATE INDEX events_scope ON events USING sift_scope (id, day)
	WITH (pairs = 'members(id, grp)', dims = 'kind, a, b', measures = 'score', refresh = 'manual');
CREATE FUNCTION pg_temp.flush() RETURNS void LANGUAGE sql AS $$
	SELECT sift._test_f2_slab_flush('events_base', part_id, key_lo) FROM sift._test_f2_partitions('events_base') WHERE has_slab
$$;
CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
	SET LOCAL sift.agg_force = on;
	RETURN pg_temp.derived_same(q);
END $$;
SELECT $$SELECT e.a, e.b, count(*), sum(e.score) FROM events e JOIN members m USING (id) WHERE m.grp = 2 GROUP BY 1, 2$$ AS groups_q \gset
SELECT $$SELECT e.b, count(*) FROM events e JOIN members m USING (id) WHERE m.grp = 1 GROUP BY 1$$ AS one_q \gset

INSERT INTO events SELECT i % 64 + 1, date '2025-01-02', 1, 'a' || (39 - i % 40), 'b' || (5 - i % 6), 3 FROM generate_series(1, 256) i;
SELECT pg_temp.flush() \g /dev/null
SELECT 'stored values in another order', pg_temp.same(:'groups_q'), pg_temp.same(:'one_q');
INSERT INTO events SELECT i % 64 + 1, date '2025-01-03', 2, CASE WHEN i % 5 = 0 THEN NULL ELSE 'new' || i % 9 END, 'unseen' || i % 3, 5
FROM generate_series(1, 256) i;
SELECT pg_temp.flush() \g /dev/null
SELECT 'nulls and values the summary lacks', pg_temp.same(:'groups_q'), pg_temp.same(:'one_q');
SELECT status FROM sift.maintain('events_scope') \g /dev/null
SELECT 'refreshed with new values', pg_temp.same(:'groups_q'), pg_temp.same(:'one_q'), pg_temp.derived_clean('events_scope');
INSERT INTO events SELECT i % 64 + 1, date '2025-01-04', 0, 'new' || (8 - i % 9), NULL, 7 FROM generate_series(1, 256) i;
SELECT pg_temp.flush() \g /dev/null
SELECT 'appended values after refresh', pg_temp.same(:'groups_q'), pg_temp.same(:'one_q');
SELECT status FROM sift.maintain('events_scope') \g /dev/null
SELECT 'refreshed with reused values', pg_temp.same(:'groups_q'), pg_temp.same(:'one_q'), pg_temp.derived_clean('events_scope');

DROP TABLE events, members;
DROP SCHEMA scope_text_codes_lagged;
DROP EXTENSION pg_sift_test, pg_sift;
\set ECHO none
