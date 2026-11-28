-- A whole-array condition that needs unstored dimensions keeps the normal plan. Format 1 can combine a stored length with a test of a second element stream.
-- Compare each path with the normal plan.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\ir test/common/sql/agg/base.sql

CREATE TABLE arw (id int PRIMARY KEY, org int, ta text[], tb text[], na numeric[], ma int[]) WITH (autovacuum_enabled = false);
INSERT INTO arw
SELECT i, i % 12,
       CASE WHEN i % 11 = 0 THEN NULL WHEN i % 7 = 0 THEN '{}' ELSE ARRAY(SELECT 't' || (i * k) % 30 FROM generate_series(1, 1 + i % 5) k) END,
       CASE WHEN i % 3 = 0 THEN NULL ELSE ARRAY['u' || i % 4, NULL, 'u0'] END,
       CASE WHEN i % 10 = 0 THEN NULL ELSE ARRAY[(i % 3)::numeric, 1.50] END,
       CASE WHEN i % 4 = 0 THEN ARRAY[[1, 2], [3, 4]] WHEN i % 4 = 1 THEN NULL ELSE ARRAY[i % 9] END
FROM generate_series(1, 3000) i;
CREATE INDEX arw_col ON arw USING sift_col (id, org, ta, tb, na, ma) WITH (paths = '+ta[] text, +tb[] text');
VACUUM (FREEZE, ANALYZE) arw;

SELECT n, runs_in_scan(q) = want_scan AS plan_ok, outcome(q, false) = outcome(q, true) AS same
FROM (VALUES
	('length of the unnested array', 'SELECT count(*) FROM arw e, unnest(e.ta) u WHERE array_length(e.ta, CASE WHEN e.org = 0 THEN 2 ELSE 1 END) = 4', false),
	('length of another array', 'SELECT count(*) FROM arw e, unnest(e.tb) u WHERE array_length(e.ma, 2) IS NOT NULL', false),
	('cardinality and containment', 'SELECT min(u), count(DISTINCT e.id) FROM arw e, unnest(e.tb) u WHERE (cardinality(e.na) > 1 OR e.org = 9) AND e.ta @> ARRAY[''t3'']', coalesce(current_setting('sift.test_create_format1', true), 'off') = 'on'),
	('plain column', 'SELECT u, count(*) FROM arw e, unnest(e.ta) u WHERE e.org < 5 GROUP BY 1', true)) s(n, q, want_scan)
ORDER BY n;

DROP TABLE arw;
DROP FUNCTION outcome, runs_in_scan, runq, pushed;
DROP EXTENSION pg_sift;
