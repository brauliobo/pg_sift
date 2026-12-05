-- Format 1: the statements of agg/raising_safety on a Format 1 index, whose answers are the same.
-- requires: build col
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/raising_safety.sql
DROP EXTENSION pg_sift_helpers;
