-- A delete reads the list of the parts of its table page by page: the memory that marks the same rows deleted is the same, to the byte, in a table with ten times as many parts.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
CREATE TABLE few_parts (id int, v int) USING sift_table;
CREATE TABLE many_parts (id int, v int) USING sift_table;
DO $$ BEGIN
	FOR part IN 0..59 LOOP
		INSERT INTO many_parts SELECT i, i FROM generate_series(part * 9000 + 1, (part + 1) * 9000) i;
		COMMIT;
		CONTINUE WHEN part >= 6;
		INSERT INTO few_parts SELECT i, i FROM generate_series(part * 9000 + 1, (part + 1) * 9000) i;
		COMMIT;
	END LOOP;
END $$;
SELECT (SELECT count(*) FROM sift.parts('few_parts')) AS few, (SELECT count(*) FROM sift.parts('many_parts')) AS many;

-- each delete runs in a backend of its own
\c -
SET sift.async_maintenance = off;
SELECT count(*) AS reset FROM sift._test_mem_highwater(true) \gset
DELETE FROM few_parts WHERE id BETWEEN 100 AND 5000;
SELECT peak AS few_peak FROM sift._test_mem_highwater() WHERE scope = 'f2_bulkdelete' \gset
\c -
SET sift.async_maintenance = off;
SELECT count(*) AS reset FROM sift._test_mem_highwater(true) \gset
DELETE FROM many_parts WHERE id BETWEEN 100 AND 5000;
SELECT peak AS many_peak FROM sift._test_mem_highwater() WHERE scope = 'f2_bulkdelete' \gset
SELECT :few_peak > 0 AS measured, :many_peak - :few_peak AS more_bytes_with_more_parts;
SELECT count(*), min(id) FILTER (WHERE id > 100), sum(v) = 540000::int8 * 540001 / 2 - 4901::int8 * 5100 / 2 AS other_rows_kept FROM many_parts;

DROP TABLE few_parts, many_parts;
DROP EXTENSION pg_sift_test, pg_sift;
