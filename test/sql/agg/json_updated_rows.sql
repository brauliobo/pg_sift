-- An update that changes how many members or elements a document has moves those of the rows behind it: each query must end as the normal plan does.
SET client_min_messages = warning;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
\ir test/common/sql/agg/json_updated_rows.sql
