\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE SCHEMA scope_wildcard_growth;
SET search_path = scope_wildcard_growth, public;
CREATE TABLE links (m int NOT NULL, k int NOT NULL, PRIMARY KEY (m, k));
INSERT INTO links SELECT m, (m - 1) / 128 FROM generate_series(1, 1024) m;
CREATE TABLE facts (m int, day date, kind int, scores jsonb);
INSERT INTO facts SELECT i, date '2025-01-01' + i % 31, i % 5, jsonb_build_object('p', i % 7)
FROM generate_series(1, 1024) i;
VACUUM (FREEZE, ANALYZE) facts, links;
CREATE INDEX facts_base ON facts USING sift_col (m, day, kind, scores)
	WITH (key_order = 'm, day', paths = 'scores.* float8', track_changes = 'ctid');
CREATE INDEX facts_scope ON facts USING sift_scope (m, day)
	WITH (pairs = 'links(m, k)', dims = 'kind', measures = 'scores.*: [2, 4]', refresh = 'manual');
CREATE FUNCTION pg_temp.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
CREATE FUNCTION pg_temp.grow(add jsonb) RETURNS text LANGUAGE plpgsql AS $$
DECLARE more bool;
BEGIN
	INSERT INTO facts SELECT i, '2025-01-02', 1, add FROM generate_series(1, 128) i;
	PERFORM sift._test_f2_slab_flush('facts_base', part_id, key_lo) FROM sift._test_f2_partitions('facts_base') WHERE has_slab;
	PERFORM sift._test_f2_scope_refresh_stats(true);
	PERFORM sift._test_f2_scope_build_stats(true);
	FOR i IN 1..3 LOOP
		SELECT s.more INTO more FROM pg_temp.budgeted_step('facts_scope', 10, 0) s;
		EXIT WHEN NOT more;
	END LOOP;
	RETURN (SELECT concat_ws(' ', 'full', r.full_builds, 'granules', b.granules <= 1, 'more', more)
		FROM sift._test_f2_scope_refresh_stats(false) r, sift._test_f2_scope_build_stats(false) b);
END $$;
SELECT $$SELECT kind, count(*), sum((scores->>'p')::float8), sum((scores->>'r')::float8), sum((scores->>'s')::float8),
	count(*) FILTER (WHERE (scores->>'s')::float8 >= 2 AND (scores->>'s')::float8 < 4)
	FROM facts WHERE m IN (SELECT m FROM links WHERE k = 0) GROUP BY kind$$ AS q \gset
SELECT 'first key', pg_temp.grow('{"r":3}'), pg_temp.derived_same(:'q');
SELECT 'second key', pg_temp.grow('{"s":3}'), pg_temp.derived_same(:'q'),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'facts_scope');
SELECT 'two keys', pg_temp.grow('{"t":1,"u":2}'), pg_temp.derived_same(:'q');
SELECT 'clean', pg_temp.derived_clean('facts_scope');
DROP TABLE facts, links;
DROP SCHEMA scope_wildcard_growth;
DROP EXTENSION pg_sift_test, pg_sift;
