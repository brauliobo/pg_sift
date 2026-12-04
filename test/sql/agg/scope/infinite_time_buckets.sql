-- The infinities of a date or timestamptz time column in a scope summary: 'infinity' and '-infinity' are buckets of their own, never the months of 2032 or
-- 1967 (a date scaled to microseconds without a bound) and never a month whose start is no timestamp. Every statement over the facts with the index equals
-- the normal plan, and the bucket reads come from the stored summary, but for the month and the year of +infinity of a date: the dates from 294277-01-10 on are
-- stored as +infinity, so the join answers them.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE it_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO it_pairs SELECT m, 1 + m % 4 FROM generate_series(1, 40) m;
CREATE TABLE it_date (id int PRIMARY KEY, member_id int NOT NULL, at date NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO it_date SELECT g, 1 + g % 40, DATE '2025-01-01' + g % 90, g % 7 FROM generate_series(1, 6000) g;
INSERT INTO it_date VALUES (7001, 1, 'infinity', 1000), (7002, 1, '-infinity', 2000), (7003, 5, '2032-10-26', 30000), (7004, 9, '1967-03-07', 400000);
CREATE INDEX it_date_col ON it_date USING sift_col (id, member_id, at, amount) WITH (scope = 'key_id: member_id -> it_pairs(member_id, key_id)');
CREATE TABLE it_tz (id int PRIMARY KEY, member_id int NOT NULL, at timestamptz NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO it_tz SELECT id, member_id, at, amount FROM it_date;
CREATE INDEX it_tz_col ON it_tz USING sift_col (id, member_id, at, amount) WITH (scope = 'key_id: member_id -> it_pairs(member_id, key_id)');
VACUUM ANALYZE it_pairs, it_date, it_tz;

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual text; expected text;
BEGIN
	EXECUTE 'SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (' || q || ') r' INTO actual;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (' || q || ') r' INTO expected;
	SET LOCAL sift.enable_agg = on;
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;
CREATE FUNCTION pg_temp.source(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		r := coalesce(r, substring(l from 'Scope Source: (.+)$'));
	END LOOP;
	RETURN r;
END $$;

CREATE TABLE it_q (n int PRIMARY KEY, q text);
INSERT INTO it_q VALUES
	(1, 'SELECT date_trunc(''month'', %2$s) m, count(*), sum(f.amount) FROM %1$s f JOIN it_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 GROUP BY 1'),
	(2, 'SELECT date_trunc(''year'', %2$s) y, count(*), sum(f.amount) FROM %1$s f JOIN it_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 GROUP BY 1'),
	(3, 'SELECT date_trunc(''day'', %2$s) d, count(*), sum(f.amount) FROM %1$s f JOIN it_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 GROUP BY 1'),
	(4, 'SELECT count(*), sum(f.amount) FROM %1$s f JOIN it_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.at >= ''2032-01-01'' AND f.at < ''2033-01-01'''),
	(5, 'SELECT count(*), sum(f.amount) FROM %1$s f JOIN it_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.at >= ''1967-01-01'' AND f.at < ''1968-01-01'''),
	(6, 'SELECT count(*), sum(f.amount) FROM %1$s f JOIN it_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.at < ''2025-02-01'''),
	(7, 'SELECT count(*), sum(f.amount) FROM %1$s f JOIN it_pairs p ON p.member_id = f.member_id WHERE p.key_id = 2 AND f.at >= ''2025-03-01''');
SELECT t.rel, q.n, pg_temp.same(format(q.q, t.rel, t.at)) AS same_as_normal_plan, pg_temp.source(format(q.q, t.rel, t.at)) AS source
FROM (VALUES ('it_date', 'f.at::timestamp'), ('it_tz', 'f.at')) t(rel, at), it_q q ORDER BY 1, 2;
SELECT date_trunc('month', f.at::timestamp) m, count(*), sum(f.amount) FROM it_date f JOIN it_pairs p ON p.member_id = f.member_id
WHERE p.key_id = 2 AND (f.at > '2026-01-01' OR f.at < '2000-01-01') GROUP BY 1 ORDER BY 1;

DROP TABLE it_q, it_date, it_tz, it_pairs;
