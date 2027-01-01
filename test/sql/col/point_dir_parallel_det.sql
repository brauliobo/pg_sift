-- Point directory selection on a half-NULL high-cardinality text or integer
-- column must not depend on whether the index build runs serially or in parallel.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE pdir_text (id int NOT NULL, code text, a float8, b float8, c float8, d float8) WITH (autovacuum_enabled = false);
INSERT INTO pdir_text
SELECT i, CASE WHEN i % 2 = 0 THEN 'code-' || i END, sin(i), cos(i), sin(i * 7), cos(i * 7)
-- Half the rows are NULL. Keep 55000 distinct values across parallel scan batches.
FROM generate_series(1, 110000) i;
VACUUM (FREEZE, ANALYZE) pdir_text;

CREATE TABLE pdir_int (id int NOT NULL, num bigint, a float8, b float8, c float8, d float8) WITH (autovacuum_enabled = false);
INSERT INTO pdir_int
SELECT i, CASE WHEN i % 2 = 0 THEN i::bigint END, sin(i), cos(i), sin(i * 7), cos(i * 7)
-- Half the rows are NULL. Keep 55000 distinct values across parallel scan batches.
FROM generate_series(1, 110000) i;
VACUUM (FREEZE, ANALYZE) pdir_int;

CREATE FUNCTION has_point_dir(idx regclass) RETURNS bool LANGUAGE sql AS $$
	SELECT EXISTS (SELECT 1 FROM sift.index_choices(idx) WHERE choice = 'point_directory')
$$;

SET max_parallel_maintenance_workers = 0;
CREATE UNIQUE INDEX pdir_text_idx ON pdir_text USING sift_col (id) INCLUDE (code, a, b, c, d);
CREATE UNIQUE INDEX pdir_int_idx ON pdir_int USING sift_col (id) INCLUDE (num, a, b, c, d);
SELECT 'serial' AS mode, has_point_dir('pdir_text_idx') AS text_dir, has_point_dir('pdir_int_idx') AS int_dir;
DROP INDEX pdir_text_idx, pdir_int_idx;

SET max_parallel_maintenance_workers = 2;
CREATE UNIQUE INDEX pdir_text_idx ON pdir_text USING sift_col (id) INCLUDE (code, a, b, c, d);
CREATE UNIQUE INDEX pdir_int_idx ON pdir_int USING sift_col (id) INCLUDE (num, a, b, c, d);
SELECT 'parallel' AS mode, has_point_dir('pdir_text_idx') AS text_dir, has_point_dir('pdir_int_idx') AS int_dir;
DROP INDEX pdir_text_idx, pdir_int_idx;

DROP FUNCTION has_point_dir(regclass);
DROP TABLE pdir_text, pdir_int;
