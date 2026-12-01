CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
\ir test/common/sql/agg/base.sql

SELECT format(
  'CREATE TABLE qcap USING sift_table AS SELECT g AS k, g %% 7 AS v, %s FROM generate_series(1, 2000) g',
  string_agg(format('(g %% %s)::int AS c%s', i + 13, i), ', ' ORDER BY i)
) FROM generate_series(1, 65) i \gexec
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
    string_agg(format('c%s >= v', i), ' AND ' ORDER BY i) FROM generate_series(1, 65) i
)
SELECT name, pushed(q) AS scan, outcome(q, true) = outcome(q, false) AS parity
FROM cases ORDER BY name;

DROP TABLE qcap;
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP EXTENSION pg_sift;
