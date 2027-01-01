-- A sift_proj that stores every scalar column of a wide table has more than 104 layout columns.
-- Building, filling and compacting that projection writes one CColIn record per column.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
\set VERBOSITY terse

SELECT format('CREATE TABLE wide (%s) USING sift_table',
	string_agg(format('c%s int', i), ', ')) FROM generate_series(1, 110) i \gexec
SELECT format('INSERT INTO wide SELECT %s FROM generate_series(1, 20000) i',
	string_agg(format('i + %s', i), ', ')) FROM generate_series(1, 110) i \gexec
VACUUM (ANALYZE) wide;
CREATE INDEX wide_proj ON wide USING sift_proj (c1);
SELECT count(*) AS parts FROM sift.parts('wide_proj');
SELECT count(*) AS rows, sum(c1) AS s1, sum(c110) AS s110 FROM wide;
SELECT format('INSERT INTO wide SELECT %s FROM generate_series(20001, 28000) i',
	string_agg(format('i + %s', i), ', ')) FROM generate_series(1, 110) i \gexec
VACUUM (ANALYZE) wide;
SELECT status FROM sift.maintain('wide_proj');
SELECT count(*) AS rows, sum(c1) AS s1, sum(c110) AS s110 FROM wide;
SELECT count(*) AS parts FROM sift.parts('wide_proj');

DROP TABLE wide;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
