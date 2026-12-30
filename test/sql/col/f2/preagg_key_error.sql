-- Stored aggregates are added to the groups in batches. When the group key of a batch cannot be computed, the query fails as it does without stored aggregates:
-- it never returns totals that lack the batch, or its rows under the keys of another grain.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
CREATE FUNCTION pg_temp.outcome(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ DECLARE r text; BEGIN EXECUTE stmt INTO r; RETURN r; EXCEPTION WHEN datetime_field_overflow THEN RETURN SQLERRM; END $$;
CREATE FUNCTION pg_temp.stored_granules(stmt text) RETURNS int LANGUAGE plpgsql AS
$$ DECLARE l text; n int := 0; BEGIN FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || stmt LOOP
n := n + coalesce(substring(l FROM '(\d+) answered from stored aggregates')::int, 0); END LOOP; RETURN n; END $$;

-- the first month of the timestamp range starts before its first day, so date_trunc fails for the 4000 oldest rows; the first batch also holds rows of 2024
CREATE TABLE kb (id int PRIMARY KEY, t timestamp NOT NULL, amount bigint NOT NULL) WITH (autovacuum_enabled = false);
CREATE INDEX kb_col ON kb USING sift_col (t, amount) WITH (preagg = 'cube(t: amount)');
CREATE FUNCTION pg_temp.fill(days int) RETURNS void LANGUAGE sql AS $$
TRUNCATE kb;
INSERT INTO kb SELECT g, CASE WHEN g < 4000 THEN timestamp '4714-11-24 00:00:00 BC' + g % 5 * interval '1 day' ELSE timestamp '2024-01-01' + g % days * interval '1 day' END, 1
FROM generate_series(0, 39999) g $$;
\set by_month 'SELECT date_trunc(''month'', t), count(*) AS c, sum(amount) FROM kb GROUP BY 1'
\set months 'SELECT count(*) || '' groups, '' || sum(c) || '' rows'' FROM (' :by_month ') m'

-- few days
SELECT pg_temp.fill(5);
VACUUM (FREEZE, ANALYZE) kb;
SELECT pg_temp.outcome(:'months') AS few_days;

-- many days
SELECT pg_temp.fill(200);
VACUUM (FREEZE, ANALYZE) kb;
SELECT pg_temp.outcome(:'months') AS many_days;
SET sift.enable_agg = off;
SELECT pg_temp.outcome(:'months') AS postgresql;
RESET sift.enable_agg;

DELETE FROM kb WHERE id < 4000;
VACUUM (FREEZE, ANALYZE) kb;
SELECT pg_temp.stored_granules(:'by_month') > 0 AS uses_stored_aggregates;
SELECT pg_temp.outcome(:'months') AS valid_days;

DROP TABLE kb;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
