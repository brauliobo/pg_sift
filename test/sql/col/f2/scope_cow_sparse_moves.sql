\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=128,rowbuf_rows=1024';
CREATE SCHEMA scope_cow_sparse_moves;
SET search_path = scope_cow_sparse_moves, public;
CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
CREATE TABLE grants (id int, grp int, cat int NOT NULL);
CREATE UNIQUE INDEX grants_direct ON grants (id, cat);
CREATE UNIQUE INDEX grants_group ON grants (grp, cat);
CREATE TABLE members (grp int, id int, PRIMARY KEY (grp, id));
INSERT INTO grants SELECT NULL, g, (g - 1) / 8 FROM generate_series(1, 64) g;
INSERT INTO members SELECT 1 + (i - 1) / 32, i FROM generate_series(1, 2048) i;
CREATE TABLE events AS
SELECT i AS id, date '2025-01-01' + i % 31 AS day, i % 5 AS kind, 'v' || i % 50 AS a, i % 17 AS x,
	jsonb_build_object('p', i % 7, 'q', i % 9) AS score
FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) events, grants, members;
CREATE INDEX events_base ON events USING sift_col (id, day, kind, a, x, score)
	WITH (key_order = 'id, day', paths = 'score.* float8', preagg = 'off', track_changes = 'ctid');
CREATE INDEX events_scope ON events USING sift_scope (id, day)
	WITH (pairs = 'grants(id, cat) | grants(grp, cat) via members(grp, id)', dims = 'kind, a',
		  measures = 'x, score.*: [2, 4]', refresh = 'manual');
CREATE FUNCTION pg_temp.publish() RETURNS boolean LANGUAGE sql AS $$
	SELECT sift._test_f2_slab_flush('events_base', part_id, key_lo) FROM sift._test_f2_partitions('events_base') WHERE has_slab;
	SELECT wal_bytes > 0 FROM pg_temp.step('events_scope', 10, 0)
$$;
CREATE FUNCTION pg_temp.idle() RETURNS text LANGUAGE sql AS $$
	SELECT concat_ws('|', more, busy, wal_bytes) FROM pg_temp.step('events_scope', 10, 0)
$$;
SELECT $$SELECT g.cat, count(*), sum(e.x), sum((e.score->>'p')::int)
	FROM events e JOIN (SELECT id, cat FROM grants WHERE id IS NOT NULL
		UNION SELECT m.id, g.cat FROM grants g JOIN members m USING (grp)) g USING (id) GROUP BY 1$$ AS totals_q \gset
SELECT pg_temp.publish() \g /dev/null
SELECT 'settled', pg_temp.idle();

SELECT format($$INSERT INTO events SELECT i %% 2048 + 1, date '2025-02-01' + i %% 28, i %% 5, 'v' || i %% 50, i %% 17,
		jsonb_build_object('p', i %% 7, 'q', i %% 9) FROM generate_series(%s, %s) i$$, r * 128, r * 128 + 127),
	$$SELECT 'appended', pg_temp.publish()$$, $$SELECT 'appended then idle', pg_temp.idle()$$,
	format('UPDATE members SET grp = %s WHERE id = %s', 64 - r, 2 + r * 97),
	$$SELECT 'moved', pg_temp.publish()$$, $$SELECT 'moved then idle', pg_temp.idle()$$
FROM generate_series(1, 3) r \gexec
SELECT 'totals match and the summary verifies', pg_temp.derived_same(:'totals_q'), pg_temp.derived_clean('events_scope');

DROP TABLE events, grants, members;
DROP SCHEMA scope_cow_sparse_moves;
DROP EXTENSION pg_sift_test, pg_sift;
\set ECHO none
