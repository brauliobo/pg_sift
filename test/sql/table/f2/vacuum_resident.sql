-- requires: build col
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
CREATE TABLE resident (id bigint PRIMARY KEY, payload bytea) USING sift_table WITH (autovacuum_enabled = false);
CREATE PROCEDURE pg_temp.fill_resident() LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN 0..31 LOOP
		INSERT INTO resident SELECT i * 1024 + g, int8send(g) FROM generate_series(1,1024) g;
		COMMIT;
	END LOOP;
END $$;
CALL pg_temp.fill_resident();
DROP PROCEDURE pg_temp.fill_resident();
CREATE TEMP TABLE twin USING heap AS TABLE resident;
\pset format unaligned
SELECT count(*) = 32 AS separate_parts FROM sift.parts('resident');
SET maintenance_work_mem = '2MB';
SET temp_file_limit = 0;
VACUUM (FREEZE, TRUNCATE OFF) resident;
RESET temp_file_limit;
SELECT bool_and(NOT unfrozen) AS frozen FROM sift.parts('resident');
SELECT count(*) AS differences FROM ((TABLE resident EXCEPT ALL TABLE twin) UNION ALL (TABLE twin EXCEPT ALL TABLE resident)) d;
DROP TABLE resident, twin;
DROP EXTENSION pg_sift CASCADE;
