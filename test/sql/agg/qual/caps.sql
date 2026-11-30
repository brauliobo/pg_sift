CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
\ir test/common/sql/agg/base.sql

CREATE TABLE qcap AS
SELECT g AS k, g % 7 AS v FROM generate_series(1, 2000) g;
SELECT format('ALTER TABLE qcap ADD COLUMN c%s int GENERATED ALWAYS AS (k %% %s) STORED', i, i + 13)
FROM generate_series(1, 17) i \gexec
CREATE INDEX qcap_idx ON qcap USING sift_col (k, v, c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12, c13, c14, c15, c16, c17);
VACUUM (FREEZE, ANALYZE) qcap;

WITH cases AS (
  SELECT 'insets' AS name, 'SELECT count(*) FROM qcap WHERE ' ||
    string_agg(format('(k %% %s) IN (0, 1, 2)', i), ' AND ' ORDER BY i) AS q FROM generate_series(5, 9) i
  UNION ALL
  SELECT 'ops', 'SELECT count(*) FROM qcap WHERE ' ||
    string_agg(format('(k %% %s) <> 0', i), ' AND ' ORDER BY i) FROM generate_series(5, 34) i
  UNION ALL
  SELECT 'registers', 'SELECT count(*) FROM qcap WHERE ' ||
    string_agg(format('c%s >= v', i), ' AND ' ORDER BY i) FROM generate_series(1, 14) i
  UNION ALL
  SELECT 'columns', 'SELECT count(*) FROM qcap WHERE ' ||
    string_agg(format('c%s >= v', i), ' AND ' ORDER BY i) FROM generate_series(1, 17) i
)
SELECT name, pushed(q) AS scan, outcome(q, true) = outcome(q, false) AS parity
FROM cases ORDER BY name;

DROP TABLE qcap;
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP EXTENSION pg_sift;
