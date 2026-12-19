-- Format 2 compaction test helpers must reject Format 1 indexes and NULL
-- generation arrays with a clean ERROR instead of dereferencing NULL or
-- reading Format 1 storage as Format 2.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;

SET sift.test_create_format1 = on;
CREATE TABLE f1c_t (x int NOT NULL, y int NOT NULL);
CREATE INDEX f1c_idx ON f1c_t USING sift_col (x, y) WITH (preagg = 'off');
INSERT INTO f1c_t SELECT i, i % 17 FROM generate_series(1, 256) i;

-- Previously segfaulted in pg_detoast_datum on NULL generations from sift.parts() on F1
SELECT done FROM sift._test_f2_compact('f1c_idx', 1, NULL,
	(SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift.parts('f1c_idx') WHERE part_id = 1 AND part_gen > 0));
SELECT done FROM sift._test_f2_compact('f1c_idx', 1, NULL, ARRAY[1]::bigint[]);
SELECT sift._test_f2_compact_racing('f1c_idx', 1, NULL, NULL, 0);
SELECT sift._test_f2_scope_compact_bridged('f1c_idx', 1, NULL, NULL);

-- NULL / NULL-element generation arrays on a Format 2 index also raise clean ERRORs
SET sift.test_create_format1 = off;
CREATE TABLE f2c_t (x int NOT NULL, y int NOT NULL);
CREATE INDEX f2c_idx ON f2c_t USING sift_col (x, y) WITH (preagg = 'off');
INSERT INTO f2c_t SELECT i, i % 17 FROM generate_series(1, 64) i;

SELECT done FROM sift._test_f2_compact('f2c_idx', 1, NULL, NULL);
SELECT done FROM sift._test_f2_compact('f2c_idx', 1, NULL, ARRAY[NULL::bigint]);
SELECT sift._test_f2_compact_racing('f2c_idx', 1, NULL, NULL, 0);
SELECT sift._test_f2_scope_compact_bridged('f2c_idx', 1, NULL, NULL);

-- Backend remains healthy after all refusals
SELECT count(*) FROM f1c_t;
SELECT count(*) FROM f2c_t;

DROP TABLE f1c_t, f2c_t;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
RESET sift.test_create_format1;
