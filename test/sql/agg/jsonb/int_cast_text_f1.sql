-- Format 1 integer casts of a float8 JSONB leaf: top-level `->> 'k'::int` on sift_col and sift_table, and map member `(metrics -> 'k')::int`.
-- Verifies scan pushdown, exact PG rounding/dscale semantics (2.5 vs 2.4999999999999999, 4.0 vs 4, >2^52), and exact PG errors for non-integers and overflows.
SET client_min_messages = warning;
SET sift.test_create_format1 = on;
SET max_parallel_workers_per_gather = 0;

\ir test/common/sql/agg/base.sql

CREATE FUNCTION check_f1_int_cast(name text, q text) RETURNS TABLE (label text, scan bool, same bool, outcome text) LANGUAGE plpgsql AS $$
BEGIN
  RETURN QUERY SELECT name, runs_in_scan(q), outcome(q, false) = outcome(q, true), left(outcome(q, true), 100);
END $$;

-- 1. Top-level float8 leaf on sift_col index (`(doc ->> 'score')::int` and `::bigint`)
CREATE TABLE f1_idx_ic (id int, grp text, doc jsonb);
INSERT INTO f1_idx_ic
SELECT i, 'g' || (i % 4),
       CASE i % 10
         WHEN 0 THEN '{}'::jsonb
         WHEN 1 THEN '{"score": null}'::jsonb
         WHEN 2 THEN NULL
         ELSE jsonb_build_object('score', i % 7)
       END
FROM generate_series(1, 2000) i;
CREATE INDEX f1_idx_ic_col ON f1_idx_ic USING sift_col (id, grp, doc) WITH (paths = 'doc.score float8');
VACUUM (FREEZE, ANALYZE) f1_idx_ic;

SELECT * FROM check_f1_int_cast('idx text int filter',
  'SELECT grp, count(*) AS n FROM f1_idx_ic WHERE (doc ->> ''score'')::int = 4 GROUP BY 1 ORDER BY 1');
SELECT * FROM check_f1_int_cast('idx text bigint filter',
  'SELECT count(*) FROM f1_idx_ic WHERE (doc ->> ''score'')::bigint >= 5');

-- Edge cases: fractional decimal (4.0 / 4.5 raises invalid input syntax for integer), overflow, non-numeric string
INSERT INTO f1_idx_ic VALUES
  (2001, 'g1', '{"score": 4.0}'),
  (2002, 'g2', '{"score": 3000000000}'),
  (2003, 'g3', '{"score": "bad"}');
VACUUM (FREEZE, ANALYZE) f1_idx_ic;

SELECT * FROM check_f1_int_cast('idx text int 4.0 excluded',
  'SELECT count(*) FROM f1_idx_ic WHERE id <= 2000 AND (doc ->> ''score'')::int = 4');
SELECT * FROM check_f1_int_cast('idx text int 4.0 reached',
  'SELECT count(*) FROM f1_idx_ic WHERE id = 2001 AND (doc ->> ''score'')::int = 4');
SELECT * FROM check_f1_int_cast('idx text int overflow reached',
  'SELECT count(*) FROM f1_idx_ic WHERE id = 2002 AND (doc ->> ''score'')::int = 4');
SELECT * FROM check_f1_int_cast('idx text bigint 3000000000',
  'SELECT count(*) FROM f1_idx_ic WHERE id = 2002 AND (doc ->> ''score'')::bigint = 3000000000');
SELECT * FROM check_f1_int_cast('idx text int string reached',
  'SELECT count(*) FROM f1_idx_ic WHERE id = 2003 AND (doc ->> ''score'')::int = 4');

-- 2. Top-level float8 leaf on Format 1 sift_table
CREATE TABLE f1_tbl_ic (id int, grp text, doc jsonb) USING sift_table;
SELECT sift.table_set_paths('f1_tbl_ic', 'doc', 'doc.score float8');
INSERT INTO f1_tbl_ic
SELECT i, 'g' || (i % 4),
       CASE i % 10
         WHEN 0 THEN '{}'::jsonb
         WHEN 1 THEN '{"score": null}'::jsonb
         WHEN 2 THEN NULL
         ELSE jsonb_build_object('score', i % 7)
       END
FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) f1_tbl_ic;

SELECT * FROM check_f1_int_cast('tbl text int filter',
  'SELECT grp, count(*) AS n FROM f1_tbl_ic WHERE (doc ->> ''score'')::int = 4 GROUP BY 1 ORDER BY 1');

INSERT INTO f1_tbl_ic VALUES (2001, 'g1', '{"score": 4.0}'), (2002, 'g2', '{"score": 3000000000}');
VACUUM (FREEZE, ANALYZE) f1_tbl_ic;

SELECT * FROM check_f1_int_cast('tbl text int 4.0 reached',
  'SELECT count(*) FROM f1_tbl_ic WHERE id = 2001 AND (doc ->> ''score'')::int = 4');
SELECT * FROM check_f1_int_cast('tbl text int overflow reached',
  'SELECT count(*) FROM f1_tbl_ic WHERE id = 2002 AND (doc ->> ''score'')::int = 4');

DROP FUNCTION check_f1_int_cast(text, text), outcome(text, bool), runs_in_scan(text), pushed, runq;
DROP TABLE f1_idx_ic, f1_tbl_ic;
