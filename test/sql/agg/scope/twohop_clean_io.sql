-- A clean read of a scope of two paths on an index keyed by the member first reads the summary alone: it does not load the pairs of the scope relations to prune slabs or pending deletes it
-- does not have (no block of members, links or via in a new backend). A read reports Summary Coverage: Current when the changes since the summary leave its key as it was: rows added for
-- members of other keys, and pair edits of other keys whose journal tags collide with its own (key 17712 shares the tag of key 1), for integer and text members. A key whose pairs did change
-- is read with the changes. Every read returns the rows of the join (sift.enable_agg = off).
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE members (m int NOT NULL, k int NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX members_cov ON members (k, m);
CREATE TABLE links (sub int NOT NULL, k int NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX links_cov ON links (sub, k);
CREATE TABLE via (sub int NOT NULL, m int NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX via_cov ON via (sub, m);
INSERT INTO members SELECT m, 1 + m % 50 FROM generate_series(1, 50000) m;
INSERT INTO via SELECT 1 + m % 100, m FROM generate_series(1, 50000) m;
INSERT INTO links SELECT g, 1 + g % 50 FROM generate_series(1, 100) g;
CREATE TABLE facts (id bigserial PRIMARY KEY, m int NOT NULL, ts timestamptz NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts (m, ts, amount) SELECT 1 + i % 50000, timestamptz '2025-01-01' + (i % 365) * interval '1 day', i % 1000 FROM generate_series(1, 50000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, m, ts, amount)
	WITH (key_order = 'm, ts', scope = 'kid: m -> members(m, k) using members_cov | links(sub, k) via via(sub, m)');
CREATE VIEW pairs AS SELECT m, k FROM members UNION SELECT v.m, l.k FROM via v JOIN links l ON l.sub = v.sub;

CREATE TABLE text_members (code text NOT NULL, k int NOT NULL) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX text_members_cov ON text_members (k, code);
INSERT INTO text_members SELECT 'c' || m, 1 + m % 50 FROM generate_series(1, 5000) m;
CREATE TABLE text_facts (id bigserial PRIMARY KEY, code text NOT NULL, ts timestamptz NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO text_facts (code, ts, amount) SELECT 'c' || (1 + i % 5000), timestamptz '2025-01-01' + (i % 365) * interval '1 day', i % 1000 FROM generate_series(1, 50000) i;
CREATE INDEX text_facts_col ON text_facts USING sift_col (id, code, ts, amount)
	WITH (key_order = 'code, ts', scope = 'k: code -> text_members(code, k) using text_members_cov');
VACUUM (FREEZE, ANALYZE) facts, members, links, via, text_facts, text_members;

\c
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
CREATE FUNCTION pg_temp.pair_blocks() RETURNS bigint LANGUAGE sql AS $$
	SELECT sum(pg_stat_get_xact_blocks_fetched(c.oid))::bigint FROM pg_class c
	WHERE c.relname IN ('members', 'members_cov', 'links', 'links_cov', 'via', 'via_cov') $$;
CREATE FUNCTION pg_temp.read_key(q text, OUT same bool, OUT node text, OUT coverage text) LANGUAGE plpgsql AS $$
DECLARE
	a jsonb;
	b jsonb;
	p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	node := p -> 0 -> 'Plan' ->> 'Custom Plan Provider';
	coverage := jsonb_path_query_first(p, '$.**."Summary Coverage"') #>> '{}';
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO b;
	SET LOCAL sift.enable_agg = on;
	same := a = b;
END $$;
CREATE FUNCTION pg_temp.int_key(key int) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT count(*), sum(f.amount) FROM facts f JOIN pairs p ON p.m = f.m WHERE p.k = %s', key) $$;
CREATE FUNCTION pg_temp.text_key(key int) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT count(*), sum(f.amount) FROM text_facts f JOIN text_members p ON p.code = f.code WHERE p.k = %s', key) $$;

-- the clean read in a new backend: the blocks of the scope relations its execution reads (the plan is made first)
PREPARE clean_read AS SELECT count(*), sum(f.amount) FROM facts f JOIN pairs p ON p.m = f.m WHERE p.k = 1;
BEGIN;
DO $$ DECLARE plan text; BEGIN EXECUTE 'EXPLAIN (COSTS OFF) EXECUTE clean_read' INTO plan; END $$;
SELECT pg_temp.pair_blocks() AS planned \gset
EXECUTE clean_read;
SELECT pg_temp.pair_blocks() - :planned AS pair_blocks_read;
COMMIT;

SELECT 'clean' AS state, * FROM pg_temp.read_key(pg_temp.int_key(1));
INSERT INTO facts (m, ts, amount) VALUES (2, '2025-02-01', 7);
SELECT 'rows of another key' AS state, k, r.* FROM unnest(ARRAY[1, 3]) k, pg_temp.read_key(pg_temp.int_key(k)) r;
INSERT INTO members VALUES (5, 17712);
SELECT 'pair of a key of the same tag' AS state, k, r.* FROM unnest(ARRAY[1, 17712]) k, pg_temp.read_key(pg_temp.int_key(k)) r;
INSERT INTO members VALUES (5, 1);
SELECT 'pair added to the key' AS state, * FROM pg_temp.read_key(pg_temp.int_key(1));
DELETE FROM members WHERE m = 51 AND k = 2;
SELECT 'pair removed from the key' AS state, * FROM pg_temp.read_key(pg_temp.int_key(2));

SELECT 'text clean' AS state, * FROM pg_temp.read_key(pg_temp.text_key(1));
INSERT INTO text_members VALUES ('c3', 1);
DELETE FROM text_members WHERE code = 'c3' AND k = 1;
SELECT 'text pair added and removed' AS state, * FROM pg_temp.read_key(pg_temp.text_key(1));
INSERT INTO text_members VALUES ('c3', 17712);
SELECT 'text pair of a key of the same tag' AS state, k, r.* FROM unnest(ARRAY[1, 17712]) k, pg_temp.read_key(pg_temp.text_key(k)) r;
INSERT INTO text_members VALUES ('c2', 1);
SELECT 'text pair added to the key' AS state, * FROM pg_temp.read_key(pg_temp.text_key(1));

DROP VIEW pairs;
DROP TABLE facts, members, links, via, text_facts, text_members;
