\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=128';
CREATE SCHEMA scope_shared_dictionary;
SET search_path = scope_shared_dictionary, public;
CREATE TABLE members (id int, grp int, PRIMARY KEY (id, grp));
INSERT INTO members SELECT i, i % 4 FROM generate_series(1, 32) i;
CREATE TABLE events (id int, day date, kind int, a text, b text, c text, metrics jsonb);
INSERT INTO events
SELECT i % 32 + 1, date '2025-01-01', i % 3, 'a' || i % 238, 'b' || i % 10, 'c' || i % 8,
	jsonb_build_object('x', i % 9) FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) events, members;
CREATE INDEX events_base ON events USING sift_col (id, day, kind, a, b, c, metrics)
	WITH (key_order = 'id, day', paths = 'metrics.* float8', track_changes = 'ctid');
CREATE INDEX events_scope ON events USING sift_scope (id, day)
	WITH (pairs = 'members(id, grp)', dims = 'kind, a, b, c', measures = 'metrics.*: [2, 4]', refresh = 'async');
CREATE FUNCTION pg_temp.refresh_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

PREPARE add_rows(int, int) AS
	INSERT INTO events
	SELECT 1, date '2025-01-02', 1, 'a' || ($1 + i % $2), 'b1', 'c1', '{"x":3}'
	FROM generate_series(1, 128) i;
CREATE FUNCTION pg_temp.refresh_part(OUT flushed bool, OUT busy bool, OUT rebuilds int, OUT incremental int, OUT granules int8,
	OUT pair_maps int8, OUT clean bool) RETURNS record LANGUAGE plpgsql AS $$
BEGIN
	SELECT bool_or(sift._test_f2_slab_flush('events_base', part_id, key_lo)) INTO flushed
	FROM sift._test_f2_partitions('events_base') WHERE has_slab;
	PERFORM sift._test_f2_scope_build_stats(true);
	PERFORM sift._test_mem_highwater(true);
	SELECT s.busy INTO busy FROM pg_temp.refresh_step('events_scope', 10, 0) s;
	SELECT s.full, s.parts, s.granules INTO rebuilds, incremental, granules FROM sift._test_f2_scope_build_stats(false) s;
	SELECT coalesce(sum(h.begins), 0) INTO pair_maps FROM sift._test_mem_highwater() h WHERE h.scope = 'scope pair map';
	clean := pg_temp.derived_clean('events_scope');
END
$$;
SELECT $$SELECT m.grp, e.a, e.b, e.c, count(*), sum((e.metrics->>'x')::float8) FROM events e JOIN members m USING (id)
	GROUP BY 1, 2, 3, 4$$ AS groups_q \gset

EXECUTE add_rows(1, 1);
SELECT 'reuse 256 values', * FROM pg_temp.refresh_part();
EXECUTE add_rows(238, 1);
SELECT 'grow to 257 values', * FROM pg_temp.refresh_part();
EXECUTE add_rows(239, 11);
SELECT 'grow to 268 values', * FROM pg_temp.refresh_part();
EXECUTE add_rows(1, 1);
SELECT 'reuse 268 values', * FROM pg_temp.refresh_part();
EXECUTE add_rows(250, 1);
SELECT 'grow to 269 values', * FROM pg_temp.refresh_part();
EXECUTE add_rows(251, 128);
SELECT 'overflow 384 values', * FROM pg_temp.refresh_part();
SELECT 'answers', pg_temp.derived_same(:'groups_q');
CREATE FUNCTION pg_temp.routing(q text) RETURNS text LANGUAGE sql AS $$
	SELECT format('summary=%s route=%s', jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")'),
		jsonb_path_exists(p, '$.**."Scope Route"'))
	FROM pg_temp.derived_plan(q) p
$$;
SELECT $$SELECT e.a, count(*) FROM events e JOIN members m USING (id) WHERE m.grp = 1 GROUP BY 1$$ AS a_q \gset
SELECT pg_temp.routing(:'a_q') AS refreshed \gset
REINDEX INDEX events_scope;
SELECT 'overflow rebuilt', pg_temp.derived_same(:'a_q'), :'refreshed', pg_temp.routing(:'a_q');

DEALLOCATE add_rows;
DROP TABLE events, members;
DROP SCHEMA scope_shared_dictionary;
DROP EXTENSION pg_sift_test, pg_sift;
