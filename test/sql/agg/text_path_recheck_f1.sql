-- Format 1: the statements of agg/text_path_recheck on a Format 1 index.
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/text_path_recheck.sql
