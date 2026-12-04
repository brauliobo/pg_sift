-- Rows at +infinity in the reads of a scope summary that take rows by their time: the newest rows of a key past the 64 of its ring (read month by month from the
-- month of +infinity, whose strides hold nothing but +infinity), and the rows a slab or a part written since the summary holds, under a window open above, a month
-- of +infinity and a year of it. A window below +infinity and the month before it leave +infinity out, and the finite dates of the month of +infinity are not +infinity.
-- Each statement is run with the node and with the heap (sift.enable_agg) after every change; the first word says they agree, the second where the node read.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE ts_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO ts_pairs SELECT m, 1 + m % 4 FROM generate_series(1, 40) m;
CREATE TABLE ts_facts (id int PRIMARY KEY, member_id int NOT NULL, at timestamp NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO ts_facts SELECT g, 1 + g % 40, TIMESTAMP '2025-01-01' + g % 90 * interval '1 day', g % 7 FROM generate_series(1, 6000) g;
INSERT INTO ts_facts SELECT 10000 + g, 4 + (g * 4) % 40, 'infinity', 100 + g FROM generate_series(1, 700) g;
INSERT INTO ts_facts VALUES (20001, 1, '-infinity', 5000);
INSERT INTO ts_facts SELECT 25000 + g, 4 * (1 + g % 10), TIMESTAMP '294276-12-01' + g * interval '1 hour', 3 FROM generate_series(1, 50) g;
CREATE INDEX ts_facts_col ON ts_facts USING sift_col (id, member_id, at, amount) WITH (scope = 'key_id: member_id -> ts_pairs(member_id, key_id)', track_changes = 'ctid');
CREATE TABLE td_facts (id int PRIMARY KEY, member_id int NOT NULL, at date NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO td_facts SELECT g, 1 + g % 40, DATE '2025-01-01' + g % 90, g % 7 FROM generate_series(1, 6000) g;
INSERT INTO td_facts SELECT 10000 + g, 4 + (g * 4) % 40, 'infinity', 100 + g FROM generate_series(1, 700) g;
INSERT INTO td_facts SELECT 15000 + g, 4 + (g * 4) % 40, DATE '294277-01-01' + g % 8, 3 FROM generate_series(1, 80) g;
INSERT INTO td_facts SELECT 16000 + g, 4 + (g * 4) % 40, (ARRAY[DATE '294277-01-09', DATE '294277-01-10', DATE '5874897-12-31'])[1 + g % 3], 5 FROM generate_series(1, 30) g;
CREATE INDEX td_facts_col ON td_facts USING sift_col (id, member_id, at, amount) WITH (scope = 'key_id: member_id -> ts_pairs(member_id, key_id)', track_changes = 'ctid');
CREATE TABLE tz_facts (LIKE ts_facts INCLUDING ALL) WITH (autovacuum_enabled = false);
ALTER TABLE tz_facts ALTER COLUMN at TYPE timestamptz;
INSERT INTO tz_facts SELECT * FROM ts_facts;
CREATE INDEX tz_facts_col ON tz_facts USING sift_col (id, member_id, at, amount) WITH (scope = 'key_id: member_id -> ts_pairs(member_id, key_id)', track_changes = 'ctid');
VACUUM ANALYZE ts_pairs, ts_facts, td_facts, tz_facts;

CREATE FUNCTION pg_temp.same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; l text; read text := '-';
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		read := coalesce(substring(l from 'Scope Source: ([^(]+)'), read);
	END LOOP;
	EXECUTE 'SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (' || q || ') r' INTO b;
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' || trim(read);
END $$;

CREATE TABLE ts_q (n int PRIMARY KEY, q text);
INSERT INTO ts_q VALUES
	(1, 'SELECT count(*) FROM (SELECT f.at FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 ORDER BY f.at DESC LIMIT 300) s WHERE s.at = ''infinity'''),
	(2, 'SELECT count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''2025-02-01'''),
	(3, 'SELECT date_trunc(''month'', f.at) m, count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1'),
	(4, 'SELECT date_trunc(''year'', f.at) y, count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1'),
	(5, 'SELECT p.key_id, count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id IN (1, 2) AND f.at >= ''2025-03-01'' GROUP BY 1'),
	(6, 'SELECT count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at < ''infinity'''),
	(7, 'SELECT count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''294276-12-01'' AND f.at < ''infinity'''),
	(8, 'SELECT date_trunc(''month'', f.at) m, count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''294276-12-01'' GROUP BY 1'),
	(9, 'SELECT date_trunc(''year'', f.at) y, count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''infinity'' GROUP BY 1'),
	(10, 'SELECT count(*), sum(f.amount) FROM td_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at < ''infinity'''),
	(11, 'SELECT count(*), sum(f.amount) FROM td_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''294277-01-01'' AND f.at < ''294277-01-09'''),
	(12, 'SELECT count(*), sum(f.amount) FROM td_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''294277-01-01'''),
	(13, 'SELECT count(*), sum(f.amount) FROM td_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''infinity'''),
	(14, 'SELECT date_trunc(''day'', f.at) d, count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''infinity'' GROUP BY 1'),
	(15, 'SELECT date_trunc(''month'', f.at) m, count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''infinity'' GROUP BY 1'),
	(16, 'SELECT date_trunc(''day'', f.at) d, count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''294276-12-31 23:59:59.999999'' GROUP BY 1'),
	(17, 'SELECT date_trunc(''day'', f.at) d, count(*), sum(f.amount) FROM ts_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at <= ''-infinity'' GROUP BY 1'),
	(18, 'SELECT date_trunc(''day'', f.at) d, count(*), sum(f.amount) FROM tz_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''infinity'' GROUP BY 1'),
	(19, 'SELECT date_trunc(''month'', f.at) m, count(*), sum(f.amount) FROM tz_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''294276-12-01'' GROUP BY 1'),
	(20, 'SELECT count(*), sum(f.amount) FROM tz_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at < ''infinity'''),
	(21, 'SELECT count(*), sum(f.amount) FROM td_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= ''294277-01-10'' AND f.at < ''infinity'''),
	(22, 'SELECT count(*), sum(f.amount) FROM td_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at > ''294277-01-09'''),
	(23, 'SELECT date_trunc(''month'', f.at) m, count(*), sum(f.amount) FROM td_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 GROUP BY 1');
\set check 'SELECT n, pg_temp.same(q) FROM ts_q ORDER BY n'

-- clean
:check;
-- some of the rows at +infinity are gone
DELETE FROM ts_facts WHERE id BETWEEN 10600 AND 10700 AND id % 2 = 0;
:check;
-- single-row inserts at +infinity: a slab the summary does not hold
INSERT INTO ts_facts VALUES (30001, 4, 'infinity', 7);
INSERT INTO ts_facts VALUES (30002, 8, 'infinity', 11);
:check;
-- one statement at +infinity: a part the summary does not name
INSERT INTO ts_facts SELECT 40000 + g, 4 * g, 'infinity', 13 * g FROM generate_series(1, 10) g;
:check;
-- a day or a month of the dates of 294277-01 is no timestamp: PostgreSQL raises, and so does the node, which leaves them to the join
SET sift.enable_agg = on;
SELECT date_trunc('day', f.at) d, count(*) FROM td_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at >= '294277-01-01' GROUP BY 1;
SELECT date_trunc('month', f.at) m, count(*) FROM td_facts f JOIN ts_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 GROUP BY 1;
RESET sift.enable_agg;

DROP TABLE ts_q, tz_facts, td_facts, ts_facts, ts_pairs;
