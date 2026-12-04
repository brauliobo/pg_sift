-- SUM and AVG of numeric(38, s) values near 9e37, and of products of numeric(18) values past 128 and 192 bits, whose member belongs to three of the keys a statement names: the scan of the members counts such a row three
-- times, a total past 2^127 that a 128-bit sum would wrap. Plain, derived and filtered forms, on the summary and on the scan, equal the heap's.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE wn_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO wn_pairs SELECT m, k FROM generate_series(1, 40) m, generate_series(1, 4) k WHERE m % 4 <> k - 1 OR k = 1;
CREATE TABLE wn (id int PRIMARY KEY, member_id int NOT NULL, at date NOT NULL, w numeric(38, 0) NOT NULL, w2 numeric(38, 2) NOT NULL, n18 numeric(18, 0) NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wn SELECT g, 1 + g % 40, DATE '2025-01-01' + g % 90,
	CASE WHEN g % 40 = 0 THEN 90000000000000000000000000000000000000 ELSE g END,
	CASE WHEN g % 40 = 0 THEN 900000000000000000000000000000000000.00 ELSE g / 4.0 END,
	CASE WHEN g % 40 = 0 THEN 900000000000000000 ELSE g END
FROM generate_series(1, 6000) g;
CREATE INDEX wn_col ON wn USING sift_col (id, member_id, at, w, w2, n18) WITH (scope = 'key_id: member_id -> wn_pairs(member_id, key_id) max_multiplicity(4)');
VACUUM ANALYZE wn_pairs, wn;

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

SELECT c, x, pg_temp.same(format('SELECT sum(%s), avg(%s), count(*) FROM wn f JOIN wn_pairs p ON p.member_id = f.member_id WHERE p.key_id IN (1, 2, 3, 4) %s', c, c, x))
FROM unnest(ARRAY['f.w', 'f.w2', 'f.n18', 'f.w * 1', 'f.n18 * 3', 'f.n18 * f.n18', 'f.n18 * f.n18 * f.n18']) WITH ORDINALITY c(c, i), unnest(ARRAY['', 'AND f.id > 0']) WITH ORDINALITY x(x, j) ORDER BY i, j;
SELECT pg_temp.same('SELECT date_trunc(''month'', f.at::timestamp), sum(f.w), avg(f.w2) FROM wn f JOIN wn_pairs p ON p.member_id = f.member_id WHERE p.key_id IN (1, 2, 3, 4) GROUP BY 1') AS by_month;

DROP TABLE wn, wn_pairs;
