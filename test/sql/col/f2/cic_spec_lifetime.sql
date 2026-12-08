\set ON_ERROR_STOP on
\pset format unaligned
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
CREATE FUNCTION spec_owns_declarations(regclass) RETURNS bool
	AS 'pg_sift', 'sift_test_f2_spec_owns_declarations' LANGUAGE C STRICT;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE spec_members (member_id int, group_id int, PRIMARY KEY (member_id, group_id));
INSERT INTO spec_members SELECT i, i % 4 FROM generate_series(1, 16) i;
CREATE TABLE spec_facts (id int, member_id int, day date, metric int, tag text, doc jsonb DEFAULT '{"a": 1}');
INSERT INTO spec_facts (id, member_id, day, metric, tag)
SELECT i, 1 + i % 16, date '2026-01-01' + i % 8, i, 'tag' || i % 7
FROM generate_series(1, 256) i;

CREATE INDEX spec_idx ON spec_facts USING sift_col (id, member_id, day, metric, tag)
	WITH (sketches = 'kll(metric)');
SELECT count(*) FROM sift.check('spec_idx', true);
DROP INDEX spec_idx;

CREATE INDEX spec_idx ON spec_facts USING sift_col (id, member_id, day, metric, tag, doc)
	WITH (sketches = 'kll(metric)', skip_index = 'tag: bloom', preagg = 'cube(member_id: metric)', paths = 'doc.* int4');
SELECT spec_owns_declarations('spec_idx');
SELECT count(*) FROM sift.check('spec_idx', true);
DROP INDEX spec_idx;

INSERT INTO spec_facts (id, member_id, day, metric, tag)
SELECT i, 1 + i % 16, date '2026-01-01' + i % 8, i, 'tag' || i % 7
FROM generate_series(257, 32768) i;

CREATE INDEX CONCURRENTLY spec_idx ON spec_facts USING sift_col (id, member_id, day, metric, tag)
	WITH (sketches = 'kll(metric)', scope = 'group_id: member_id -> spec_members(member_id, group_id)',
	      skip_index = 'tag: bloom', preagg = 'cube(member_id: metric)');
SELECT count(*) FROM sift.check('spec_idx', true);

DROP TABLE spec_facts, spec_members;
DROP FUNCTION spec_owns_declarations(regclass);
DROP EXTENSION pg_sift;
