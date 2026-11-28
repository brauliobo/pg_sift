-- Format 2 (with the test library the index is Format 2 on every run); agg/text_path_recheck_f1 runs the same statements on Format 1.
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
\ir test/common/sql/agg/text_path_recheck.sql
