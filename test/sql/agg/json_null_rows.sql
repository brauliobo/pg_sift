-- A JSON null in a typed member has no payload in the index. A row that is not compacted yet must be read like a compacted one: as null, not as a document.
SET client_min_messages = warning;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/json_null_rows.sql
