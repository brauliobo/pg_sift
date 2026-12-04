-- The keys the table cannot group by their bytes (src/agg/datum.c): a numeric, a uuid, a float8 and a text under a nondeterministic collation. A key of a numeric of one integer lane or of a uuid is read
-- as its native vector, any other numeric as datums; the interner of the key makes the datum of a value once and finds the code of a later row
-- by its bytes. Values the type calls equal and whose bytes differ (1.0 and 1.00, -0 and 0, the NaNs, 'apple' and 'APPLE' under a case-insensitive collation) are one group, as without the pushdown,
-- alone or with other keys, serial, parallel and spilled.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.agg_force = on;
SET jit = off;

CREATE COLLATION vk_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);

CREATE TABLE vk (id int, nf numeric(10, 2), nu numeric, u uuid, f float8, t text COLLATE "und-x-icu", tci text COLLATE vk_ci) WITH (autovacuum_enabled = false);
INSERT INTO vk SELECT i,
	CASE WHEN i % 97 = 0 THEN NULL WHEN i % 89 = 0 THEN -0.00 ELSE (i % 300) / 4.0 END,
	CASE i % 11 WHEN 0 THEN 1.0 WHEN 1 THEN 1.00 WHEN 2 THEN -0.000 WHEN 3 THEN 0 WHEN 4 THEN NULL WHEN 5 THEN 'NaN' ELSE (i % 50) * 1.5 END,
	CASE WHEN i % 13 = 0 THEN NULL ELSE ('00000000-0000-4000-8000-' || lpad(to_hex(i % 400), 12, '0'))::uuid END,
	CASE i % 9 WHEN 0 THEN '-0'::float8 WHEN 1 THEN '0'::float8 WHEN 2 THEN 'NaN'::float8 WHEN 3 THEN NULL ELSE (i % 70) * 0.5 END,
	CASE WHEN i % 17 = 0 THEN NULL ELSE 'name ' || (i % 120) END,
	CASE i % 4 WHEN 0 THEN 'Apple ' || (i % 60) WHEN 1 THEN 'apple ' || (i % 60) WHEN 2 THEN 'APPLE ' || (i % 60) ELSE NULL END
FROM generate_series(1, 40000) i;
-- the last granules: infinities, a number of 31 digits and NaNs, in groups the values before them are in too
INSERT INTO vk SELECT 40000 + i, CASE i % 3 WHEN 0 THEN 'NaN' WHEN 1 THEN -0.00 ELSE (i % 300) / 4.0 END,
	CASE i % 4 WHEN 0 THEN 'Infinity' WHEN 1 THEN '-Infinity' WHEN 2 THEN 1e30 ELSE 1.000 END,
	('00000000-0000-4000-8000-' || lpad(to_hex(i % 400), 12, '0'))::uuid, CASE i % 3 WHEN 0 THEN 'Infinity'::float8 WHEN 1 THEN '-Infinity'::float8 ELSE '-0'::float8 END,
	'name ' || (i % 120), 'APPLE ' || (i % 60)
FROM generate_series(1, 12000) i;
CREATE INDEX vk_col ON vk USING sift_col (id, nf, nu, u, f, t, tci);
VACUUM (FREEZE, ANALYZE) vk;
-- a sift_table keeps the datum of each attribute in a cell
CREATE TABLE vkt (LIKE vk) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO vkt SELECT * FROM vk ORDER BY id;
VACUUM (FREEZE, ANALYZE) vkt;

CREATE FUNCTION same_rows(q text) RETURNS TABLE (scan text, rows_pushed bigint, differences bigint) LANGUAGE sql AS $$ SELECT * FROM sift_helpers.agg_scan_kind_rows_and_differences(q) $$;
CREATE TABLE vk_queries (n int, q text);
INSERT INTO vk_queries VALUES
	(1, 'SELECT nf, count(*) AS n, sum(id) AS s FROM vk GROUP BY nf'),
	(2, 'SELECT nu, count(*) AS n, sum(id) AS s FROM vk GROUP BY nu'),
	(3, 'SELECT u, count(*) AS n, sum(id) AS s FROM vk GROUP BY u'),
	(4, 'SELECT f, count(*) AS n, sum(id) AS s FROM vk GROUP BY f'),
	(5, 'SELECT t, count(*) AS n, sum(id) AS s FROM vk GROUP BY t'),
	(6, 'SELECT tci, count(*) AS n, sum(id) AS s FROM vk GROUP BY tci'),
	(7, 'SELECT u, nf, f, tci, count(*) AS n, sum(id) AS s FROM vk GROUP BY u, nf, f, tci'),
	(8, 'SELECT nu, f, t, count(*) AS n, max(id) AS m FROM vk GROUP BY nu, f, t'),
	(9, 'SELECT nf, u, count(*) AS n FROM vk WHERE id % 5 <> 0 GROUP BY nf, u'),
	(10, 'SELECT nf, count(*) AS n, sum(id) AS s FROM vkt GROUP BY nf'),
	(11, 'SELECT nu, u, f, tci, count(*) AS n FROM vkt GROUP BY nu, u, f, tci');

-- serial
SET max_parallel_workers_per_gather = 0;
SELECT n, d.* FROM vk_queries, same_rows(q) d ORDER BY n;
-- the groups spilled: the codes of a key go out as its values and come back as the codes of the interner
SET work_mem = '64kB';
SELECT n, d.* FROM vk_queries, same_rows(q) d ORDER BY n;
RESET work_mem;
-- parallel workers, each with an interner of its own
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SELECT n, d.* FROM vk_queries, same_rows(q) d ORDER BY n;
SET work_mem = '64kB';
SELECT n, d.* FROM vk_queries, same_rows(q) d ORDER BY n;
RESET work_mem;
RESET max_parallel_workers_per_gather;

-- the keys whose groups have one spelling leave as the same text as without the pushdown
SET max_parallel_workers_per_gather = 0;
SELECT n, e.* FROM vk_queries, sift_helpers.plan_engaged_and_answers_same(q) e WHERE n IN (1, 3, 5, 9, 10) ORDER BY n;
-- one group for each value the type calls equal
SELECT count(*) FILTER (WHERE nu = 1) AS one, count(*) FILTER (WHERE nu = 0) AS zero, count(*) FILTER (WHERE nu = 'NaN') AS nan, count(*) FILTER (WHERE nu IS NULL) AS nulls
FROM (SELECT nu FROM vk GROUP BY nu) g;
SELECT count(*) FILTER (WHERE f = 0) AS zero, count(*) FILTER (WHERE f = 'NaN') AS nan, count(*) FILTER (WHERE f IS NULL) AS nulls FROM (SELECT f FROM vk GROUP BY f) g;
SELECT count(*) AS groups, count(*) FILTER (WHERE lower(tci) = 'apple 7') AS apple_7 FROM (SELECT tci FROM vk GROUP BY tci) g;

DROP TABLE vk_queries;
DROP FUNCTION same_rows(text);
DROP TABLE vk, vkt;
DROP COLLATION vk_ci;
RESET sift.agg_force;
RESET jit;
DROP EXTENSION pg_sift_helpers;
