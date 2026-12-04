-- The plan of prepared statements under a generic plan (the parameter is not known) and a custom one. A list of 200 rows of a busy entity takes the b-tree plan
-- under a custom plan. Under a generic plan the Sift ordered scan prunes the granules by the sorted lead key for an entity of the mean size and beats the sift_col
-- index-only scan and its Sort (4.8 against 8.4 ms for the busiest entity, 0.66 against 0.23 ms for a small one); PostgreSQL prices the b-tree for half of the rows
-- of that mean entity. The single-entity aggregates use the scan under both. The generic array uses native planning when its estimated read is cheaper.
-- The rows are those of sift off, and a cached generic plan is made again when the index it was made for goes and when it comes back.
CREATE EXTENSION pg_sift;
-- Format 2 (with the test library the index is Format 2 on every run); agg/generic_plan_shapes_f1 runs the same statements on Format 1.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
\ir test/common/sql/agg/generic_plan_shapes.sql
