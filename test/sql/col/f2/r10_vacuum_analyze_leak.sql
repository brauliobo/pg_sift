-- ANALYZE asks every index for its cleanup with analyze_only set: a sift_col index answers with nothing done and makes no memory context of its compaction, so that the
-- contexts of a session that analyzes a table again and again stay as many as they were.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET sift.async_maintenance = off;

CREATE TABLE items (id bigint, grp int, v int);
INSERT INTO items SELECT i, i % 100, i % 1000 FROM generate_series(1, 5000) i;
CREATE INDEX items_idx ON items USING sift_col (id, grp, v) WITH (key_order = 'grp, id');

CREATE FUNCTION compaction_contexts() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM pg_backend_memory_contexts WHERE name = 'sift compaction'
$$;

-- in one transaction, where a context left behind by each pass would pile up until the end
BEGIN;
SELECT compaction_contexts() AS before \gset
DO $$
BEGIN
	FOR i IN 1..200 LOOP
		ANALYZE items;
	END LOOP;
END $$;
SELECT compaction_contexts() - :before AS contexts_left;
COMMIT;

-- a VACUUM still compacts, and leaves no context of its own either
VACUUM items;
SELECT compaction_contexts() AS contexts_after_vacuum;
SELECT count(*) = 0 AS check_clean FROM sift.check('items_idx', true);

DROP TABLE items;
DROP FUNCTION compaction_contexts();
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
