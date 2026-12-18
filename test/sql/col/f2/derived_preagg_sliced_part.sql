\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
CREATE SCHEMA sliced_part;
SET search_path = sliced_part, public;

CREATE TABLE readings (seq int PRIMARY KEY, rack int, tick int NOT NULL, volts int NOT NULL);
INSERT INTO readings
SELECT i, CASE WHEN i % 19 <> 0 THEN i % 900 END, i / 2048, CASE WHEN i % 13 = 0 THEN i % 6 ELSE ((i * 7919) % 1000000) + 6 END
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) readings;
CREATE INDEX readings_col ON readings USING sift_col (seq, rack, tick, volts)
WITH (key_order = 'tick, seq', preagg = 'off', track_changes = 'ctid');
CREATE INDEX readings_pa ON readings USING sift_preagg (rack, tick) INCLUDE (volts)
WITH (base = 'readings_col', measures = 'count(*), sum(volts) FILTER (WHERE volts > 5)', granularity = 'granule', refresh = 'manual');

CREATE FUNCTION pg_temp.stored(label text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	q text := 'SELECT rack, sum(volts) FILTER (WHERE volts > 5) FROM readings GROUP BY 1';
	p jsonb := pg_temp.derived_plan(q);
BEGIN
	RETURN concat_ws('|', label, p->>'Derived Index', (SELECT count(*) FROM sift.parts('readings_pa')),
		p#>>'{Sift,Granules,Scanned}', pg_temp.derived_same(q));
END $$;

SELECT pg_temp.stored('built');
UPDATE readings SET volts = 3333 WHERE seq = 5;
DELETE FROM readings WHERE seq = 16400;
VACUUM readings;
SELECT FROM sift.maintain('readings_col'::regclass);
SELECT FROM sift.maintain('readings_pa'::regclass);
SELECT pg_temp.stored('two apart granules rewritten');
SELECT 'clean', pg_temp.derived_clean('readings_col', 'readings_pa');

DROP SCHEMA sliced_part CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
