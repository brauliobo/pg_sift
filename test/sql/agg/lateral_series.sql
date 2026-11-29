-- CROSS JOIN LATERAL generate_series(lo, hi[, step]) of the fact row, and LEFT JOIN LATERAL ... ON true: the pipe of Sift Aggregate makes the values of each row from its bounds, so the
-- rows are those of the normal plan whatever the format: NULL, zero and negative bounds give no value, a series stops before it would leave its type, and the conditions, FILTERs and
-- keys read the value as a column.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE ser (id int, n int, k int, b bigint, v float8, tag text);
INSERT INTO ser
SELECT g, CASE WHEN g % 11 = 0 THEN NULL ELSE g % 6 - 2 END, g % 7, CASE WHEN g % 13 = 0 THEN NULL ELSE (g % 4) * 3000000000 END, g * 0.5, 't' || g % 3
FROM generate_series(1, 30000) g;
CREATE TABLE kinds (id int PRIMARY KEY, label text);
INSERT INTO kinds SELECT g, 'kind ' || g FROM generate_series(1, 3) g;
CREATE INDEX ser_col ON ser USING sift_col (id, n, k, b, v, tag);
VACUUM (FREEZE, ANALYZE) ser;
ANALYZE kinds;
\ir test/common/sql/agg/check_query.sql

EXPLAIN (COSTS OFF) SELECT g, count(*) FROM ser CROSS JOIN LATERAL generate_series(1, ser.n) g GROUP BY 1;
EXPLAIN (COSTS OFF) SELECT g, count(ser.id) FROM ser LEFT JOIN LATERAL generate_series(1, ser.n) g ON true GROUP BY 1;

CREATE TABLE ser_q (n serial, q text);
INSERT INTO ser_q (q) VALUES
	-- bounds of a column: NULL, 0 and negative ones give no value
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(1, ser.n) g GROUP BY 1$q$),
	($q$SELECT g, count(*) AS c, sum(ser.v) AS s FROM ser CROSS JOIN LATERAL generate_series(ser.n, 3) g GROUP BY 1$q$),
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(ser.n, ser.k) g GROUP BY 1$q$),
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(1, ser.id % 50) g GROUP BY 1$q$),
	-- a step, upward and downward, and int8 bounds
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(ser.n, 9, 2) g GROUP BY 1$q$),
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(ser.k, ser.n, -1) g GROUP BY 1$q$),
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(ser.b, ser.b + ser.k * 1000000000::bigint, 1000000000) g GROUP BY 1$q$),
	-- the last values of the type: the series stops before the next would leave it (each row gives at most three values)
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(2147483645 + ser.k % 3, 2147483647) g GROUP BY 1$q$), -- at most three values a row
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(-2147483646 - ser.k % 3, -2147483648, -1) g GROUP BY 1$q$), -- at most three values a row
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(9223372036854775806 - ser.k % 2, 9223372036854775807) g GROUP BY 1$q$), -- at most two values a row
	-- conditions of the table, of the value and of both; FILTERs; keys of the table and of the value; aggregates of the value
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(1, ser.n) g WHERE ser.k > 2 GROUP BY 1$q$),
	($q$SELECT ser.k, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(1, ser.n) g WHERE g > 1 GROUP BY 1$q$),
	($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(0, ser.n) g WHERE g < ser.k GROUP BY 1$q$),
	($q$SELECT ser.tag, count(*) FILTER (WHERE g = 2) AS two, sum(g) FILTER (WHERE ser.k = 1) AS s, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(1, ser.n) g GROUP BY 1$q$),
	($q$SELECT ser.k, g % 2 AS odd, count(*) AS c, sum(g) AS s, min(g) AS lo, max(g) AS hi, avg(g)::numeric(20, 6) AS a FROM ser CROSS JOIN LATERAL generate_series(1, ser.n) g GROUP BY 1, 2$q$),
	($q$SELECT count(*) AS c, sum(g) AS s, sum(g * ser.v) AS w FROM ser CROSS JOIN LATERAL generate_series(1, ser.n) g$q$),
	($q$SELECT count(DISTINCT g) AS d, count(DISTINCT ser.id) AS ids FROM ser CROSS JOIN LATERAL generate_series(ser.n, 2) g$q$),
	-- LEFT JOIN LATERAL ... ON true: a row with no value is one row with a NULL one
	($q$SELECT g, count(*) AS c, count(ser.id) AS ids, count(g) AS gs FROM ser LEFT JOIN LATERAL generate_series(1, ser.n) g ON true GROUP BY 1$q$),
	($q$SELECT ser.k, count(g) AS gs, sum(g) AS s FROM ser LEFT JOIN LATERAL generate_series(ser.n, 1) g ON true GROUP BY 1$q$),
	-- a dimension keyed by the value
	($q$SELECT d.label, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(1, ser.n) g JOIN kinds d ON d.id = g GROUP BY 1$q$),
	($q$SELECT d.label, count(*) AS c, count(g) AS gs FROM ser CROSS JOIN LATERAL generate_series(0, ser.n) g LEFT JOIN kinds d ON d.id = g GROUP BY 1$q$);
SELECT n, (check_query(q)).* FROM ser_q ORDER BY n;

-- a step of 0 raises, as PostgreSQL's own plan does; a step that is no constant is left to that plan
SELECT g, count(*) FROM ser CROSS JOIN LATERAL generate_series(1, ser.n, 0) g GROUP BY 1;
SELECT * FROM check_query($q$SELECT g, count(*) AS c FROM ser CROSS JOIN LATERAL generate_series(1, 5, ser.k + 1) g GROUP BY 1$q$);

DROP TABLE ser, ser_q, kinds;
DROP FUNCTION check_query(text);
DROP EXTENSION pg_sift;
