-- Fast end-to-end smoke check: a serial scope summary build over 32,768 members with three text dimensions and wildcard JSON measures at
-- maintenance_work_mem = 3580kB holds the whole build (pairs, scan, builder, output) within it, spills and reloads, and answers as PostgreSQL.
-- The base index is built by one process and its rows are scattered over the granules, so every run spills the same level-2 summaries.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

SET sift.test_limits = 'f2_granule_rows=128,rowbuf_rows=1024';
CREATE TABLE links (m int NOT NULL, k int NOT NULL, active bool NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX direct ON links (m, k) WHERE active;
INSERT INTO links SELECT m, (m - 1) / 2048, true FROM generate_series(1, 32768) m;
CREATE TABLE events WITH (autovacuum_enabled = false) AS
SELECT i id, i m, date '2025-01-01' + i % 31 AS day, i % 5 kind, 'v' || i % 250 a, 'v' || i % 10 b, 'v' || i % 8 c,
       i % 17 x, i % 19 y, jsonb_build_object('p', i % 7, 'q', i % 9) score
FROM generate_series(1, 32768) i ORDER BY i / 128 * 3 % 257, i;
VACUUM (FREEZE, ANALYZE) events, links;
CREATE INDEX base ON events USING sift_col (id, m, day, kind, a, b, c, x, y, score)
	WITH (key_order = 'm,day', paths = 'score.* float8', preagg = 'off', track_changes = 'ctid');

CREATE VIEW totals AS
SELECT l.k, e.a, count(*) n, sum(e.y) s, sum((e.score ->> 'p')::float8) p
FROM events e JOIN links l ON l.m = e.m AND l.active WHERE l.k IN (0, 7) GROUP BY 1, 2;
CREATE TABLE expected AS SELECT * FROM totals;

SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '3580kB';
SELECT count(*) >= 0 AS reset FROM sift._test_mem_highwater(true);
SELECT count(*) >= 0 AS reset FROM sift._test_f2_scope_build_stats(true);
CREATE INDEX rollup ON events USING sift_scope (m, day)
	WITH (pairs = 'links(m,k) using direct', dims = 'kind,a,b,c', measures = 'x,y,score.*: [2, 4]', refresh = 'manual');
SELECT max(peak) <= pg_size_bytes('3580kB') AS build_within_budget
FROM sift._test_mem_highwater() WHERE scope IN ('scope_summary', 'scope_build');
SELECT runs + l2_spills > 0 AS spilled, physical_granule_visits = (SELECT sum(granules) FROM sift.parts('base')) AS visits_once
FROM sift._test_f2_scope_build_stats();
CREATE TABLE live AS SELECT * FROM totals;
SELECT NOT EXISTS (TABLE live EXCEPT ALL TABLE expected) AND NOT EXISTS (TABLE expected EXCEPT ALL TABLE live) AS same_answers,
       (SELECT count(*) FROM live) AS groups;
SELECT count(*) AS check_errors FROM sift.check('rollup', true);
DROP VIEW totals;
DROP TABLE live, expected, events, links;
DROP EXTENSION pg_sift_test, pg_sift;
