-- A unique index proves a key matches one row only for an equality that is its own or finer: under its collation, or a deterministic one. A unique index on
-- code COLLATE "C" holds 'a' and 'A', which a nondeterministic collation compares equal: a sub-select of one code is not one row there, and the scalar
-- sub-select, the EXISTS, the join and the lateral lookup answer as PostgreSQL does (the scalar one raises), while the deterministic comparison keeps the one-row plan.
-- requires: build col
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
CREATE COLLATION uk_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);

CREATE TABLE events (id int, grp int, k text COLLATE "C") WITH (autovacuum_enabled = off);
INSERT INTO events SELECT i, i % 5, (ARRAY['a', 'b', 'A', 'z'])[1 + i % 4] FROM generate_series(1, 20000) i;
CREATE INDEX events_col ON events USING sift_col (id, grp, k);
CREATE TABLE lookup_map (code text COLLATE "C" NOT NULL, label text);
INSERT INTO lookup_map VALUES ('a', 'lower'), ('A', 'upper'), ('b', 'bee');
CREATE UNIQUE INDEX lookup_map_code ON lookup_map (code);
VACUUM (FREEZE, ANALYZE) events, lookup_map;

-- whether the plan runs the aggregate scan
CREATE FUNCTION uk_scan(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

-- the sorted rows of q, or the error it raises, with the aggregate scan on, and whether PostgreSQL's own plan gives the same
CREATE FUNCTION uk_same(q text, OUT answer text, OUT same boolean) LANGUAGE plpgsql AS $$
DECLARE
	native text;
BEGIN
	BEGIN
		EXECUTE format('SELECT array_agg(x ORDER BY x::text)::text FROM (%s) x', q) INTO answer;
	EXCEPTION WHEN OTHERS THEN
		answer := SQLERRM;
	END;
	PERFORM set_config('sift.enable_agg', 'off', true);
	BEGIN
		EXECUTE format('SELECT array_agg(x ORDER BY x::text)::text FROM (%s) x', q) INTO native;
	EXCEPTION WHEN OTHERS THEN
		native := SQLERRM;
	END;
	PERFORM set_config('sift.enable_agg', 'on', true);
	same := answer IS NOT DISTINCT FROM native;
END $$;

CREATE TABLE uk_stmts (what text PRIMARY KEY, q text);
INSERT INTO uk_stmts VALUES
	('initplan, deterministic', $$SELECT grp, count(*) FILTER (WHERE k = (SELECT c.label FROM lookup_map c WHERE c.code = 'a')) FROM events GROUP BY 1$$),
	('initplan, nondeterministic', $$SELECT grp, count(*) FILTER (WHERE k = (SELECT c.label FROM lookup_map c WHERE c.code = 'a' COLLATE uk_ci)) FROM events GROUP BY 1$$),
	('scalar sub-select', $$SELECT grp, count(*), max((SELECT c.label FROM lookup_map c WHERE c.code = e.k COLLATE uk_ci)) FROM events e GROUP BY 1$$),
	('exists', $$SELECT grp, count(*) FROM events e WHERE EXISTS (SELECT 1 FROM lookup_map c WHERE c.code = e.k COLLATE uk_ci) GROUP BY 1$$),
	('exists beside a join', $$SELECT grp, count(*) FROM events e JOIN lookup_map c ON c.code = e.k
		WHERE EXISTS (SELECT 1 FROM lookup_map d WHERE d.code = e.k COLLATE uk_ci) GROUP BY 1$$),
	('join', $$SELECT grp, count(*) FROM events e JOIN lookup_map c ON c.code = e.k COLLATE uk_ci GROUP BY 1$$),
	('lateral lookup', $$SELECT grp, count(*), count(lm.label) FROM events e
		LEFT JOIN LATERAL (SELECT c.label FROM lookup_map c WHERE c.code = e.k COLLATE uk_ci ORDER BY c.label LIMIT 1) lm ON true GROUP BY 1$$);

-- the one-row initplan keeps the scan only where the index proves it
SELECT what, uk_scan(q) AS scan FROM uk_stmts WHERE what LIKE 'initplan%' ORDER BY what;
SELECT what, answer, same FROM uk_stmts, uk_same(q) ORDER BY what;

DROP TABLE events, lookup_map, uk_stmts;
DROP FUNCTION uk_scan(text), uk_same(text);
DROP COLLATION uk_ci;
