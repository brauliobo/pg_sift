-- A group key that shifts a date is computed after grouping when no shifted date can leave the range of its type. A filter that reaches the last dates of the type
-- does not promise that: the error of a shifted date must stay, also for a group that HAVING or LIMIT drops.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
CREATE SCHEMA date_shift_range;
SET search_path = date_shift_range, public;
\ir test/common/sql/agg/base.sql

CREATE TABLE visits (id int, day date, amount int) WITH (autovacuum_enabled = false);
INSERT INTO visits SELECT i, date '2025-01-01' + i % 30, i % 5 FROM generate_series(1, 3000) i;
CREATE INDEX visits_col ON visits USING sift_col (id, day, amount);
VACUUM (ANALYZE) visits;

CREATE TABLE shapes (name text, q text);
INSERT INTO shapes VALUES
	('days', $$SELECT day + 5 AS d, count(*) FROM visits WHERE day BETWEEN '2020-01-01' AND '%s' GROUP BY 1 HAVING count(*) > 1$$),
	('days before', $$SELECT 5 + day AS d, sum(amount) FROM visits WHERE day >= '2020-01-01' AND day <= '%s' GROUP BY 1 HAVING sum(amount) > 3$$),
	('interval', $$SELECT (day + interval '5 days')::date AS d, count(*) FROM visits WHERE day BETWEEN '2020-01-01' AND '%s' GROUP BY 1 HAVING count(*) > 1$$),
	('timestamp', $$SELECT day + interval '5 days' AS d, count(*) FROM visits WHERE day BETWEEN '2020-01-01' AND '%s' GROUP BY 1 HAVING count(*) > 1$$),
	('limit', $$SELECT day + 5 AS d, count(*) FROM visits WHERE day BETWEEN '2020-01-01' AND '%s' GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 1$$);

-- without a late date every shape gives the answer of the normal plan
SELECT name, bound, outcome(format(q, bound), true) = outcome(format(q, bound), false) AS same
FROM shapes, unnest(ARRAY['2030-01-01', '294276-12-31', '5874897-12-31']) bound ORDER BY 1, 2;

-- one row on the last date that a timestamp can hold, then one on the last date of all
INSERT INTO visits VALUES (0, '294276-12-30', 1);
SELECT name, outcome(format(q, '294276-12-31'), true) = outcome(format(q, '294276-12-31'), false) AS same,
	outcome(format(q, '294276-12-31'), true) LIKE '%out of range%' AS fails FROM shapes ORDER BY 1;
UPDATE visits SET day = '5874897-12-30' WHERE id = 0;
SELECT name, outcome(format(q, '5874897-12-31'), true) = outcome(format(q, '5874897-12-31'), false) AS same,
	outcome(format(q, '5874897-12-31'), true) LIKE '%out of range%' AS fails FROM shapes ORDER BY 1;
DROP SCHEMA date_shift_range CASCADE;
