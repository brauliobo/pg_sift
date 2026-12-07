CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.on_corruption = quarantine;
SET client_min_messages = warning;
\set VERBOSITY terse
\set SHOW_CONTEXT never
\pset format unaligned
\pset tuples_only on

CREATE TABLE adopt_dv (id bigint, v int) WITH (autovacuum_enabled = false);
CREATE INDEX adopt_dv_idx ON adopt_dv USING sift_col (id, v) WITH (key_order = 'id');
INSERT INTO adopt_dv SELECT i, i % 17 FROM generate_series(1, 6000) i;
INSERT INTO adopt_dv SELECT i, i % 17 FROM generate_series(6001, 12000) i;
INSERT INTO adopt_dv SELECT i, i % 17 FROM generate_series(12001, 18000) i;
-- The join preserves the existing DV of its frozen inputs.
SELECT bool_and(sift._test_f2_compact_racing('adopt_dv_idx', 1, NULL, ARRAY[part_gen], 0)) AS frozen_parts
FROM sift._test_f2_parts('adopt_dv_idx', 1, NULL);
DELETE FROM adopt_dv WHERE id BETWEEN 7001 AND 7100;
SELECT count(*) = 3 AND sum(ndead) = 100 AS has_base_dv
FROM sift._test_f2_parts('adopt_dv_idx', 1, NULL);
SELECT array_agg(part_gen ORDER BY part_gen) AS gens, count(*) AS parts
FROM sift._test_f2_parts('adopt_dv_idx', 1, NULL) \gset

SET sift.test_dsm_fail = 'dv_replace_write';
DO $$
BEGIN
	PERFORM sift._test_f2_compact_racing('adopt_dv_idx', 1, NULL,
		(SELECT array_agg(part_gen ORDER BY part_gen) FROM sift._test_f2_parts('adopt_dv_idx', 1, NULL)), 1, false, true, 0);
	RAISE EXCEPTION 'expected a replacement DV write failure';
EXCEPTION WHEN disk_full THEN
	IF position('dv_replace_write' IN SQLERRM) = 0 THEN RAISE; END IF;
END
$$;
RESET sift.test_dsm_fail;

SELECT count(*) = :parts AND array_agg(part_gen ORDER BY part_gen) = :'gens'::bigint[] AS inputs_intact
FROM sift._test_f2_parts('adopt_dv_idx', 1, NULL);
SELECT count(*) = 0 AS no_duplicate_release FROM sift._quarantine() WHERE index = 'adopt_dv_idx'::regclass;
SELECT sift._test_f2_sweep('adopt_dv_idx') = 0 AS no_orphan_blocks;
SELECT count(*) AS problems FROM sift.check('adopt_dv_idx', true);
BEGIN;
DELETE FROM adopt_dv WHERE id = 1;
SELECT sift._test_f2_compact_racing('adopt_dv_idx', 1, NULL, :'gens'::bigint[], 1, false, true, 0) AS retry_done;
COMMIT;
SELECT count(*) AS problems FROM sift.check('adopt_dv_idx', true);

DROP TABLE adopt_dv;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
