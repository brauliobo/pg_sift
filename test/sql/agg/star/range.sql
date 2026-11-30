CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
\ir test/common/sql/agg/base.sql

CREATE TABLE rs_fact AS
SELECT g AS k, CASE WHEN g % 31 <> 0 THEN date '2026-01-01' + g % 20 END AS d
FROM generate_series(1, 2000) g;
CREATE INDEX rs_fact_idx ON rs_fact USING sift_col (k, d);
CREATE TABLE rs_dim AS
SELECT g AS k, daterange(date '2026-01-01' - g % 3, date '2026-01-16' + g % 3) AS r
FROM generate_series(1, 600) g;
INSERT INTO rs_dim VALUES (601, NULL), (602, 'empty');
VACUUM (FREEZE, ANALYZE) rs_fact, rs_dim;

\set q 'SELECT b.k, count(*), sum(a.k) FROM rs_fact a JOIN rs_dim b ON a.d <@ b.r GROUP BY b.k'
SELECT runs_in_scan(:'q') AS scan, outcome(:'q', true) = outcome(:'q', false) AS parity;

DROP TABLE rs_fact, rs_dim;
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP EXTENSION pg_sift;
