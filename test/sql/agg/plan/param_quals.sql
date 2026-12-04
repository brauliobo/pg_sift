-- The quals of a Sift Aggregate whose operand a generic plan leaves a parameter: <> of an int4 column and an int8 parameter (a key of no operator class, the scan's own) takes the value
-- of each execution, and a NULL passes no row; a FILTER on a numeric expression the index stores, = ANY of a domain over an array, and a security
-- barrier view over a partitioned table.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/agg/base.sql

\ir test/common/sql/agg/same.sql

CREATE TABLE pq (id bigint, k int, d date, price numeric(10,2), qty int);
INSERT INTO pq SELECT i, i % 5, DATE '2025-01-01' + i % 5, (i % 50) + 0.5, 1 + i % 3 FROM generate_series(1, 5000) i;
CREATE INDEX pq_col ON pq USING sift_col (id, k, d, price, qty, ((price * qty)::numeric(12,2)));
VACUUM ANALYZE pq;

SET plan_cache_mode = force_generic_plan;
SET enable_seqscan = off;
PREPARE ne8(bigint) AS SELECT k, count(*) FROM pq WHERE k <> $1 GROUP BY k ORDER BY k;
SELECT runs_in_scan('EXECUTE ne8(2)') AS scan;
EXECUTE ne8(2);
EXECUTE ne8(4);
EXECUTE ne8(NULL);
PREPARE ne2(smallint) AS SELECT count(*) FROM pq WHERE k <> $1;
EXECUTE ne2(0);
DEALLOCATE ALL;
RESET enable_seqscan;

-- the outer row's value of a LATERAL probe is a parameter of the scan too
SELECT name, runs_in_scan(q) AS scan, same(q) FROM (VALUES
	('lateral <>', $$SELECT o.x, s.n FROM (VALUES (1::bigint), (3::bigint), (NULL::bigint)) o(x) CROSS JOIN LATERAL (SELECT count(*) AS n FROM pq WHERE k <> o.x) s$$),
	('filter on a numeric expression', $$SELECT k, count(*) FILTER (WHERE (price * qty)::numeric(12,2) = 21.00) AS a, count(*) FILTER (WHERE (price * qty)::numeric(12,2) IN (21.00, 63.00)) AS b FROM pq GROUP BY k$$)
) v(name, q) ORDER BY 1;

-- = ANY of a parameter of a domain over an array prunes the partitions as of its base type
CREATE DOMAIN pq_ints AS int[];
CREATE TABLE pqp (id bigint, k int, v int) PARTITION BY LIST (k);
CREATE TABLE pqp0 PARTITION OF pqp FOR VALUES IN (0);
CREATE TABLE pqp1 PARTITION OF pqp FOR VALUES IN (1);
CREATE TABLE pqp2 PARTITION OF pqp FOR VALUES IN (2);
INSERT INTO pqp SELECT i, 1 + i % 2, i % 10 FROM generate_series(1, 30000) i;
CREATE INDEX pqp_col ON pqp USING sift_col (id, k, v);
VACUUM ANALYZE pqp;
SET plan_cache_mode = force_generic_plan;
SET enable_seqscan = off;
PREPARE pa(pq_ints) AS SELECT k, count(*) FROM pqp WHERE k = ANY ($1) GROUP BY k ORDER BY k;
EXECUTE pa('{0,2}');
EXECUTE pa(NULL);
DEALLOCATE ALL;
RESET plan_cache_mode;

-- a security barrier view over the partitioned table: its own quals pass first, a leaky function of the statement sees no row they hide
CREATE FUNCTION pq_leak(k int) RETURNS bool LANGUAGE plpgsql COST 0.0001 AS $$ BEGIN IF k <> 1 THEN RAISE EXCEPTION 'leaked %', k; END IF; RETURN true; END $$;
CREATE VIEW pqp_one WITH (security_barrier) AS SELECT * FROM pqp WHERE k = 1;
SELECT v, count(*) FROM pqp_one WHERE pq_leak(k) GROUP BY v ORDER BY v LIMIT 2;

DROP VIEW pqp_one;
DROP TABLE pq, pqp;
DROP DOMAIN pq_ints;
DROP FUNCTION pq_leak(int), same(text), runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
