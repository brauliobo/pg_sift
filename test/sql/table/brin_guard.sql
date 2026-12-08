-- BRIN indexes on sift_table are rejected on CREATE INDEX ... USING brin and ALTER TABLE ... SET ACCESS METHOD sift_table (both Format 1 and Format 2.0).
SET client_min_messages = warning;

CREATE TABLE items_f2 (k int, v int) USING sift_table;
INSERT INTO items_f2 SELECT g, g FROM generate_series(1, 100) g;
CREATE INDEX items_f2_brin ON items_f2 USING brin (v);

CREATE TABLE items_heap (k int, v int) USING heap;
INSERT INTO items_heap SELECT g, g FROM generate_series(1, 100) g;
CREATE INDEX items_heap_brin ON items_heap USING brin (v);
ALTER TABLE items_heap SET ACCESS METHOD sift_table;
DROP INDEX items_heap_brin;
ALTER TABLE items_heap SET ACCESS METHOD sift_table;
CREATE INDEX items_heap_brin ON items_heap USING brin (v);

-- Verify both Format 1 and Format 2.0 when the testing GUC is available; on the release build, Format 2.0 is tested above.
DO $$
DECLARE
	has_f1 bool := current_setting('sift.test_create_format1', true) IS NOT NULL;
	f text;
	modes text[];
BEGIN
	modes := CASE WHEN has_f1 THEN ARRAY['off', 'on'] ELSE ARRAY['off'] END;
	FOREACH f IN ARRAY modes LOOP
		IF has_f1 THEN
			PERFORM set_config('sift.test_create_format1', f, false);
		END IF;
		EXECUTE 'CREATE TABLE items_chk (k int, v int) USING sift_table';
		EXECUTE 'INSERT INTO items_chk SELECT g, g FROM generate_series(1, 50) g';
		BEGIN
			EXECUTE 'CREATE INDEX items_chk_brin ON items_chk USING brin (v)';
			RAISE EXCEPTION 'expected FEATURE_NOT_SUPPORTED for CREATE INDEX USING brin (format1=%)', f;
		EXCEPTION WHEN feature_not_supported THEN
			NULL;
		END;
		EXECUTE 'DROP TABLE items_chk';

		EXECUTE 'CREATE TABLE items_am (k int, v int) USING heap';
		EXECUTE 'INSERT INTO items_am SELECT g, g FROM generate_series(1, 50) g';
		EXECUTE 'CREATE INDEX items_am_brin ON items_am USING brin (v)';
		BEGIN
			EXECUTE 'ALTER TABLE items_am SET ACCESS METHOD sift_table';
			RAISE EXCEPTION 'expected FEATURE_NOT_SUPPORTED for SET ACCESS METHOD sift_table with BRIN (format1=%)', f;
		EXCEPTION WHEN feature_not_supported THEN
			NULL;
		END;
		EXECUTE 'DROP TABLE items_am';
	END LOOP;
	IF has_f1 THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;

DROP TABLE items_f2, items_heap;

BEGIN;
CREATE TEMP TABLE rollback_brin_guard (id int);
CREATE INDEX ON rollback_brin_guard USING sift (id);
SELECT 1 / 0;
ROLLBACK;
DO $$ BEGIN
	IF to_regclass('rollback_brin_guard') IS NOT NULL THEN
		RAISE EXCEPTION 'temporary table survived rollback';
	END IF;
END $$;
