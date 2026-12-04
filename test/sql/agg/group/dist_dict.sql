-- count(DISTINCT text) of a set of keys whose rows are codes of the dictionary of their part: a (group, code) pair already seen in a batch of the part does not make its string
-- again. The pairs persist across the batches of one part dictionary and are forgotten when the dictionary changes, so the codes of two parts never name each other's strings:
-- the second part reuses the codes of the first for other strings. The rows must be those of the normal plan with NULLs, groups whose rows are all NULL, a filter that leaves
-- small batches, ORDER BY, grouping sets, two columns, a nondeterministic collation, workers, and a work_mem small enough to spill. Equal codes are equal
-- bytes, so the pairs skipped under a nondeterministic collation are pairs the exact set already holds.
SET work_mem = '256MB';
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;
CREATE COLLATION dd_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);

CREATE TABLE dd (id int, g int, h int, f int, t text, u text, c text COLLATE dd_ci) WITH (autovacuum_enabled = false);
INSERT INTO dd
SELECT i, i % 37, i % 5, i % 100, CASE WHEN i % 37 = 3 OR i % 53 = 0 THEN NULL ELSE 'v' || lpad(((hashint4(i) & 2147483647) % 700)::text, 4, '0') END,
       CASE WHEN i % 41 = 0 THEN NULL ELSE 'u' || i % 90 END, CASE WHEN i % 2 = 0 THEN 'k' ELSE 'K' END || i % 30
-- parts of many granules: a group meets the same codes in many batches of one part dictionary, then in the batches of the next part
FROM generate_series(1, 150000) i;
CREATE INDEX dd_col ON dd USING sift_col (id, g, h, f, t, u, c);
VACUUM (FREEZE, ANALYZE) dd;
INSERT INTO dd
SELECT 150000 + i, i % 37, i % 5, i % 100, 'v' || lpad(((hashint4(i) & 2147483647) % 300 + 650)::text, 4, '0'), 'a' || i % 60, 'K' || i % 45
-- the second part, of many granules too
FROM generate_series(1, 100000) i;
VACUUM (FREEZE, ANALYZE) dd;

\ir test/common/sql/agg/base.sql

CREATE TEMP TABLE queries (n int, q text);
INSERT INTO queries VALUES
	(1, 'SELECT g, count(DISTINCT t) FROM dd GROUP BY g'),
	(2, 'SELECT g, count(DISTINCT t), count(*) FROM dd WHERE f < 3 GROUP BY g'),
	(3, 'SELECT g, count(DISTINCT t) FROM dd WHERE id > 140000 AND id < 160000 GROUP BY g ORDER BY g'),
	(4, 'SELECT h, g, count(DISTINCT t), count(DISTINCT u) FROM dd GROUP BY h, g'),
	(5, 'SELECT g, h, count(DISTINCT t) FROM dd GROUP BY GROUPING SETS ((g), (h), ())'),
	(6, 'SELECT g, count(DISTINCT t) FROM dd WHERE t IS NULL OR g = 5 GROUP BY g'),
	(7, 'SELECT g, count(DISTINCT c) FROM dd GROUP BY g'),
	(8, 'SELECT id % 9000 AS k, count(DISTINCT t) FROM dd GROUP BY id % 9000');

SELECT n, pushed(q) AS scan, outcome(q, false) = outcome(q, true) AS same FROM queries ORDER BY n;
SET work_mem = '64kB';
SELECT n, outcome(q, false) = outcome(q, true) AS same FROM queries ORDER BY n;
RESET work_mem;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
SET min_parallel_table_scan_size = 0;
SELECT n, outcome(q, false) = outcome(q, true) AS same FROM queries ORDER BY n;
-- a worker hands its groups to the leader and empties its table: the numbers of its next groups are those of the groups it handed, so its pairs are forgotten (runs differ in timing)
SELECT n, count(*) FILTER (WHERE outcome(q, true) <> want) AS wrong FROM (SELECT n, q, outcome(q, false) AS want FROM queries WHERE n IN (1, 4)) w, generate_series(1, 12) GROUP BY n ORDER BY n;
RESET max_parallel_workers_per_gather;
SELECT g, count(DISTINCT t) FROM dd WHERE g IN (0, 3, 5) GROUP BY g ORDER BY g;

DROP FUNCTION outcome, runq, runs_in_scan, pushed;
DROP TABLE dd;
DROP COLLATION dd_ci;
