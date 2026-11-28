-- Format 1: the statements of agg/scope/sublink on a Format 1 index. The sublink of the links alone and the scope of no link find no key, and the index-only scan
-- of a Format 1 index ties the scan on them (0.30 against 0.29 ms, best of 51): they keep the normal plan.
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/scope/sublink.sql
