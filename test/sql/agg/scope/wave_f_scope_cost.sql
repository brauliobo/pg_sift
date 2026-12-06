-- Format 2 (with the test library the index is Format 2 on every run); agg/scope/wave_f_scope_cost_f1 runs the same statements on Format 1.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
\ir test/common/sql/agg/scope/wave_f_scope_cost.sql
