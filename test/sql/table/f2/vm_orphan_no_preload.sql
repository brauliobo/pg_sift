-- A server without pg_sift in shared_preload_libraries never turns on the visibility map of a sift_table: the maintenance of a table whose slot of the shared orphan counters
-- another table's dropped parts noted (the counters are hashed into 4096 slots) marks its orphans but leaves the map off, and DML on it goes on.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;

CREATE FUNCTION pg_temp.hash_bytes(bytea) RETURNS int LANGUAGE internal IMMUTABLE STRICT AS 'hashvarlena';
CREATE FUNCTION pg_temp.le32(int) RETURNS bytea LANGUAGE sql IMMUTABLE STRICT AS $$
	SELECT decode(string_agg(substr(lpad(to_hex($1::bigint & 4294967295), 8, '0'), i, 2), '' ORDER BY i DESC), 'hex') FROM generate_series(1, 7, 2) i
$$;
CREATE FUNCTION pg_temp.orphan_slot(t regclass) RETURNS int LANGUAGE sql AS $$
	SELECT pg_temp.hash_bytes(pg_temp.le32(dattablespace::int) || pg_temp.le32(oid::int) || pg_temp.le32(pg_relation_filenode(t)::int)) & 4095
	FROM pg_database WHERE datname = current_database()
$$;

DO $$
DECLARE
	owner text[] := array_fill(NULL::text, ARRAY[4096]);
	tbl text;
	slot int;
BEGIN
	FOR i IN 1..4097 LOOP
		tbl := format('vo_%s', i);
		EXECUTE format('CREATE TABLE %I (id int PRIMARY KEY, ts timestamptz NOT NULL, v int) USING sift_table', tbl);
		slot := 1 + pg_temp.orphan_slot(tbl::regclass);
		IF owner[slot] IS NOT NULL THEN
			EXECUTE format('ALTER TABLE %I RENAME TO vo_source', owner[slot]);
			EXECUTE format('ALTER TABLE %I RENAME TO vo_target', tbl);
			EXIT;
		END IF;
		owner[slot] := tbl;
	END LOOP;
	FOR tbl IN SELECT relname FROM pg_class WHERE relname ~ '^vo_[0-9]+$' LOOP
		EXECUTE format('DROP TABLE %I', tbl);
	END LOOP;
END $$;
SELECT pg_temp.orphan_slot('vo_source') = pg_temp.orphan_slot('vo_target') AS same_slot;

INSERT INTO vo_source SELECT i, '2030-01-01', i FROM generate_series(1, 3000) i;
VACUUM (FREEZE) vo_source;
SELECT parts_dropped, rows_dropped FROM sift.drop_parts_before('vo_source', '2030-01-02');

BEGIN;
INSERT INTO vo_target SELECT i, '2030-01-01', i FROM generate_series(1, 3000) i;
SELECT busy FROM sift.table_maintain('vo_target');
SELECT ro_compat_flags & 32 AS vm_feature, sift._test_f2_state_flags('vo_target') & 16 AS orphan_mark, pg_relation_size('vo_target', 'vm') AS vm_bytes
FROM sift._test_f2_meta_caps('vo_target');
UPDATE vo_target SET v = v + 1 WHERE id % 5 = 0;
COMMIT;
VACUUM vo_target;
SELECT ro_compat_flags & 32 AS vm_feature FROM sift._test_f2_meta_caps('vo_target');
DELETE FROM vo_target WHERE id % 7 = 0;
SELECT count(*), sum(v) FROM vo_target;

DROP TABLE vo_source, vo_target;
DROP EXTENSION pg_sift_test, pg_sift;
