-- TABLESAMPLE BERNOULLI over a Format 1 table leaves rows of each page unpicked: sampling again, and an error in the middle of a page, keep the session and give the same rows.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET max_parallel_workers_per_gather = 0;

SET sift.test_create_format1 = on;
CREATE TABLE sampled (id int, v text) USING sift_table;
RESET sift.test_create_format1;
INSERT INTO sampled SELECT g, repeat('v', 40) FROM generate_series(1, 3000) g;

SELECT count(*) AS first_count, sum(id) AS first_sum, min(id) AS first_id FROM sampled TABLESAMPLE BERNOULLI (50) REPEATABLE (1) \gset
SELECT count(*) BETWEEN 1200 AND 1800 AS about_half, count(*) = :first_count AND sum(id) = :first_sum AS same_rows
FROM sampled TABLESAMPLE BERNOULLI (50) REPEATABLE (1);
SELECT count(1 / (id - :first_id)) FROM sampled TABLESAMPLE BERNOULLI (50) REPEATABLE (1);
SELECT count(*) = :first_count AND sum(id) = :first_sum AS same_rows_after_error FROM sampled TABLESAMPLE BERNOULLI (50) REPEATABLE (1);

DROP TABLE sampled;
DROP EXTENSION pg_sift;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
