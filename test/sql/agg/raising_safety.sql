-- The errors a statement may raise, as the planner proves them: SQL functions PostgreSQL inlines or whose statements it runs, constant patterns, bounded sums, rows a LEFT
-- or FULL join matches to nothing beside a lateral, and periods of outer joins (test/common/sql/agg/raising_safety.sql). Format 2: agg/raising_safety_f1 runs Format 1.
-- requires: build col
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
\ir test/common/sql/agg/raising_safety.sql
