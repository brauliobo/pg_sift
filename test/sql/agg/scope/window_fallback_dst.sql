-- A timestamp column under a timestamptz bound in a zone whose clocks go back an hour: PostgreSQL reads a local time of the repeated hour with the offset
-- after the change, whatever zone calls it daylight time (Europe/Dublin calls its winter offset the daylight one, America/New_York its summer one). The
-- window of the scope summary follows that rule on every bound around the change, against the normal plan.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE wd_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO wd_pairs SELECT m, 1 + m % 2 FROM generate_series(1, 20) m;
CREATE TABLE wd (id int PRIMARY KEY, member_id int NOT NULL, at timestamp NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wd SELECT g, 1 + g % 20, TIMESTAMP '2026-09-01' + (g % 5000) * interval '15 minutes', g % 9 FROM generate_series(1, 20000) g;
INSERT INTO wd SELECT 30000 + 100 * v.n + g, 1 + g % 20, v.d + g * interval '5 minutes', 100 + g % 9
FROM (VALUES (1, TIMESTAMP '2026-10-25 00:00'), (2, TIMESTAMP '2026-11-01 00:00')) v(n, d), generate_series(0, 48) g;
CREATE INDEX wd_col ON wd USING sift_col (id, member_id, at, amount) WITH (scope = 'key_id: member_id -> wd_pairs(member_id, key_id)');
VACUUM ANALYZE wd, wd_pairs;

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

SELECT z.zone, count(*) AS bounds, count(*) FILTER (WHERE NOT ok) AS differences, string_agg(DISTINCT src, ', ') AS sources
FROM (VALUES ('Europe/Dublin', TIMESTAMPTZ '2026-10-24 23:00+00'), ('America/New_York', TIMESTAMPTZ '2026-11-01 04:00+00')) z(zone, t0),
	LATERAL (SELECT set_config('TimeZone', z.zone, false)) s,
	LATERAL (SELECT pg_temp.same(q) AS ok, pg_temp.source(q) AS src
		FROM unnest(ARRAY['>=', '>', '<', '<=']) op, generate_series(0, 24) k,
			LATERAL format('SELECT count(*), sum(f.amount) FROM wd f JOIN wd_pairs p ON p.member_id = f.member_id WHERE p.key_id = 1 AND f.at %s %L::timestamptz AND f.at >= ''2026-09-02''',
				op, z.t0 + k * interval '10 minutes') q) c
GROUP BY 1 ORDER BY 1;
RESET TimeZone;

DROP TABLE wd, wd_pairs;
