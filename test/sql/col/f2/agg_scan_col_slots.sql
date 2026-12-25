-- Verify scan column slot sizing covers multi-lane columns and vectorized quals
-- whose attributes are not the first column of the index (format major 2).
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET cpu_operator_cost = 0.00001;

CREATE TABLE slot_t (
	id int PRIMARY KEY,
	a int,
	n numeric,
	m numeric,
	t text
) WITH (autovacuum_enabled = false);

INSERT INTO slot_t
SELECT i, i % 5, (i * 1.25)::numeric, (i * 0.5)::numeric, 'k' || (i % 7)
FROM generate_series(1, 500) i;

CREATE INDEX slot_t_col ON slot_t USING sift_col (a, n, m, t, id);
VACUUM ANALYZE slot_t;

SELECT sift._test_index_format('slot_t_col') AS format_major;

SELECT a, count(*), sum(n), sum(m)
FROM slot_t
WHERE m > 10 AND n < 500
GROUP BY a
ORDER BY a;

SELECT t, count(*), min(n), max(m)
FROM slot_t
WHERE n BETWEEN 50 AND 250 AND m >= 30
GROUP BY t
ORDER BY t;

DROP TABLE slot_t;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
