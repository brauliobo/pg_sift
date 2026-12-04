-- ADD COLUMN numeric(p,s) DEFAULT 'NaN', a value the scaled integer of the column cannot hold, keeps it in the defaults a part is written under (SEC_SCHEMA_DEFAULTS),
-- as the numeric itself. After the column is widened in place to a numeric the parts keep as text, the default of the old parts is the same numeric the catalog has: a compaction
-- and every read agree with the catalog, and the rows written before the column answer its default.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE dn (id int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO dn VALUES (1);
ALTER TABLE dn ADD COLUMN x numeric(10, 2) DEFAULT 'NaN'::numeric;
INSERT INTO dn VALUES (2, 1.25);
INSERT INTO dn VALUES (3, 'NaN');
RESET client_min_messages;
SELECT relfilenode AS before FROM pg_class WHERE relname = 'dn' \gset
ALTER TABLE dn ALTER COLUMN x TYPE numeric(20, 2);
SELECT relfilenode = :before AS in_place FROM pg_class WHERE relname = 'dn';
SELECT * FROM dn ORDER BY id;
VACUUM dn;
SELECT * FROM dn ORDER BY id;
SELECT count(*) FILTER (WHERE x = 'NaN') AS nan, sum(x) FILTER (WHERE x <> 'NaN') AS other FROM dn;
DROP TABLE dn;
