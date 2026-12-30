-- A value that has no key in an index column is no error: NaN, the infinities and numbers past the key range are kept as they are, and a constant like that only selects no key.
-- Every statement must succeed, and its answer with the index is the answer of the heap, in both formats.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET enable_seqscan = off;

-- a function of a domain result returns its value unchecked, so these columns hold what their type modifier forbids
CREATE DOMAIN narrow_d AS numeric(12, 2);
CREATE DOMAIN wide_d AS numeric(30, 4);
CREATE FUNCTION to_narrow(numeric) RETURNS narrow_d IMMUTABLE STRICT LANGUAGE internal AS 'numeric_uplus';
CREATE FUNCTION to_wide(numeric) RETURNS wide_d IMMUTABLE STRICT LANGUAGE internal AS 'numeric_uplus';

CREATE TABLE columns (name text, type text, usual text, special text[], make text DEFAULT '');
INSERT INTO columns VALUES
	('narrow numeric', 'numeric(12,2)', '(i * 1.25)', ARRAY['NaN', '-9999999999.99', '9999999999.99', '0']),
	('wide numeric', 'numeric(30,4)', '(i * 1000000000000.25)', ARRAY['NaN', '99999999999999999999999999.9999', '-99999999999999999999999999.9999']),
	('free numeric', 'numeric', '(i * 0.5)', ARRAY['NaN', 'Infinity', '-Infinity', '1e40', '-1e40', '1e131071', '-1e131071', '1e-16383', '0.123456789012345678901234567890']),
	('date', 'date', 'date ''2026-01-01'' + i', ARRAY['infinity', '-infinity', '5874897-12-31', '4713-01-01 BC']),
	('timestamp', 'timestamptz', 'timestamptz ''2026-01-01 00:00Z'' + i * interval ''1 hour''', ARRAY['infinity', '-infinity']),
	('interval', 'interval', 'i * interval ''1 hour''', ARRAY['infinity', '-infinity', '178000000 years', '0']),
	('double', 'float8', 'i * 0.5', ARRAY['NaN', 'Infinity', '-Infinity', '-0', '1e308']),
	('integer range', 'int4range', 'int4range(i, i + 5)', ARRAY['empty', '(,)', '[5,)', '(,5]', '[2147483646,2147483647)']),
	('date range', 'daterange', 'daterange(date ''2026-01-01'' + i, date ''2026-01-05'' + i)', ARRAY['empty', '(,)', '[2026-01-03,infinity)', '[-infinity,2026-01-03)']),
	('numeric range', 'numrange', 'numrange(i, i + 1.5)', ARRAY['empty', '(,)', '[NaN,NaN]', '[1,Infinity)']),
	('address', 'inet', '(''10.0.0.0''::inet + i)', ARRAY['::1', '::/0', '0.0.0.0/0', 'ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff', '255.255.255.255']);
INSERT INTO columns SELECT 'unchecked ' || w, w || '_d', 'to_' || w || '(i * 1.25)', ARRAY['NaN', 'Infinity', '-Infinity', '1.23456', '1e30', '-1e30', '1e60', '1e131071', '-1e131071', '1e-16383'], 'to_' || w FROM unnest(ARRAY['narrow', 'wide']) w;

-- the first difference between the index and the heap for one column type, or the error of a statement
CREATE FUNCTION first_difference(c columns, format1 bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE s text; op text; q text; with_index text; heap text;
	value text := CASE c.make WHEN '' THEN 'x::' || c.type ELSE c.make || '(x::numeric)' END;
	compared text := CASE c.make WHEN '' THEN c.type ELSE 'numeric' END;
BEGIN
	PERFORM set_config('sift.test_create_format1', format1::text, false);
	DROP TABLE IF EXISTS t, h;
	EXECUTE format('CREATE TABLE t (id int, v %s) WITH (autovacuum_enabled = false)', c.type);
	EXECUTE format('INSERT INTO t SELECT i, (%s)::%s FROM generate_series(1, 300) i', c.usual, c.type);
	EXECUTE format('INSERT INTO t SELECT 1000 + n, %s FROM unnest(%L::text[]) WITH ORDINALITY u(x, n)', value, c.special);
	INSERT INTO t VALUES (2000, NULL);
	CREATE INDEX t_c ON t USING sift_col (id, v);
	EXECUTE format('INSERT INTO t SELECT 3000 + n, %s FROM unnest(%L::text[]) WITH ORDINALITY u(x, n)', value, c.special);
	CREATE TABLE h AS SELECT * FROM t;
	FOREACH s IN ARRAY c.special || '{NULL}'::text[] LOOP
		FOREACH op IN ARRAY ARRAY['=', '<', '>='] LOOP
			q := CASE WHEN s IS NULL THEN 'SELECT count(*), count(v), min(id), max(id) FROM %I'
				ELSE format('SELECT count(*), sum(id), min(v::text COLLATE "C") FROM %%I WHERE v %s %L::%s', op, s, compared) END;
			EXECUTE format('SELECT r::text FROM (' || q || ') r', 't') INTO with_index;
			EXECUTE format('SELECT r::text FROM (' || q || ') r', 'h') INTO heap;
			IF with_index IS DISTINCT FROM heap THEN
				RETURN format('v %s %s: %s, the heap says %s', op, s, with_index, heap);
			END IF;
		END LOOP;
	END LOOP;
	RETURN 'same';
EXCEPTION WHEN OTHERS THEN
	RETURN 'error: ' || sqlerrm;
END $$;
SELECT name, first_difference(c, false) AS format2, first_difference(c, true) AS format1 FROM columns c ORDER BY name COLLATE "C";

DROP FUNCTION first_difference, to_narrow, to_wide;
DROP TABLE t, h, columns;
DROP DOMAIN narrow_d, wide_d;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift;
