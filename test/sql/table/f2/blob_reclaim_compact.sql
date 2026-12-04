-- The wide values of a sift_table go with their rows when a compaction drops them (a DELETE, an UPDATE that writes the row again) and with their column when it is dropped: VACUUM gives their
-- pages back at once, and the values of the rows kept read back as they were.
-- requires: build col
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;

CREATE FUNCTION brc_val(i int) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT string_agg(md5((i * 10000 + j)::text), '') FROM generate_series(1, 2048) j $$;
CREATE TABLE brc (id int, v text, w text) USING sift_table;
INSERT INTO brc SELECT i, brc_val(i), brc_val(-i) FROM generate_series(1, 120) i;
VACUUM brc;
SELECT used_blocks AS full_blocks FROM sift.space('brc') \gset

DELETE FROM brc WHERE id % 2 = 0;
VACUUM brc;
SELECT used_blocks < :full_blocks * 0.6 AS delete_reclaimed FROM sift.space('brc');
SELECT used_blocks AS half_blocks FROM sift.space('brc') \gset

UPDATE brc SET id = id + 1000 WHERE id % 4 = 1;
VACUUM brc;
SELECT used_blocks < :half_blocks * 1.2 AS update_reclaimed FROM sift.space('brc');
SELECT used_blocks AS upd_blocks FROM sift.space('brc') \gset

-- the next compaction rewrites the part without the dropped column: the values of w go for the rows it keeps, both values for those it drops
ALTER TABLE brc DROP COLUMN w;
DELETE FROM brc WHERE id % 4 = 3;
VACUUM brc;
SELECT used_blocks < :upd_blocks * 0.4 AS drop_column_reclaimed FROM sift.space('brc');

SELECT count(*) AS rows, bool_and(v = brc_val(id % 1000)) AS same FROM brc;
SELECT count(*) AS findings FROM sift.check('brc', false, 100);

DROP TABLE brc;
DROP FUNCTION brc_val(int);
RESET client_min_messages;
