-- Format 1: the segments of agg/group/cost_keys_suite whose plans differ by format, on Format 1 indexes; the rows are the same, the plans those of Format 1.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/group/cost_keys_lookup.sql
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/group/cost_keys_lossy.sql
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift;
