-- The pairs of a scope of two paths are read from the btrees of its relations as an index only scan reads them: an entry on a page the visibility map does not hold all-visible is followed into
-- the heap, along its HOT chain to the version the snapshot sees. Rows updated in place (HOT) on such pages leave every pair in the summary a build writes: every key reads the join's rows.
-- The node keeps the locks it took on the relations it reads until the transaction ends, as the executor does: a generic plan (whose indexes the plan cache does not lock) and a closed cursor
-- leave facts_col locked to the COMMIT.
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
-- the scope summary is Format 2.0; the testing library builds new indexes in Format 1.0 when told to
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE links (id serial PRIMARY KEY, k int NOT NULL, member_id int, group_id int, meta int NOT NULL DEFAULT 0) WITH (autovacuum_enabled = false, fillfactor = 50);
CREATE UNIQUE INDEX links_direct ON links (member_id, k);
CREATE UNIQUE INDEX links_group ON links (group_id, k);
CREATE TABLE via (id serial PRIMARY KEY, g int NOT NULL, member_id int NOT NULL, meta int NOT NULL DEFAULT 0) WITH (autovacuum_enabled = false, fillfactor = 50);
CREATE UNIQUE INDEX via_by_group ON via (g, member_id);
CREATE TABLE facts (id int PRIMARY KEY, member_id int, amount int) WITH (autovacuum_enabled = false);
-- groups 1..6 of ten members each; key k has group k and the members 61..66 directly
INSERT INTO via (g, member_id) SELECT 1 + (m - 1) / 10, m FROM generate_series(1, 60) m;
INSERT INTO links (k, group_id) SELECT g, g FROM generate_series(1, 6) g;
INSERT INTO links (k, member_id) SELECT k, 60 + k FROM generate_series(1, 6) k;
INSERT INTO facts SELECT i, 1 + (i * 7) % 66, i % 10 FROM generate_series(1, 3000) i;
VACUUM (FREEZE, ANALYZE) facts, links, via;
SET sift.test_create_format1 = on;
CREATE INDEX links_by_member ON links USING sift_col (member_id, k) WITH (track_changes = 'ctid');
CREATE INDEX links_by_group ON links USING sift_col (group_id, k) WITH (track_changes = 'ctid');
CREATE INDEX via_by_member ON via USING sift_col (member_id, g) WITH (track_changes = 'ctid');
SET sift.test_create_format1 = off;
CREATE INDEX facts_col ON facts USING sift_col (id, member_id, amount)
	WITH (scope = 'k: member_id -> links(member_id, k) | links(group_id, k) via via(g, member_id)');
VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION pairs_query(k int) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT count(*), sum(amount) FROM facts f WHERE f.member_id IN (SELECT member_id FROM links WHERE k = %s AND member_id IS NOT NULL '
		'UNION SELECT v.member_id FROM links l JOIN via v ON v.g = l.group_id WHERE l.k = %s)', k, k)
$$;
-- the keys 1..6: is every read's answer the join's (sift.enable_agg off), and the Summary Coverage of each (c: Current, d: Corrected with changes, -: none)
CREATE FUNCTION keys_line(OUT same boolean, OUT cubes text) LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	a text;
	b text;
	c text;
BEGIN
	same := true;
	cubes := '';
	FOR k IN 1..6 LOOP
		SET LOCAL sift.enable_agg = on;
		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || pairs_query(k) INTO p;
		EXECUTE pairs_query(k) INTO a;
		SET LOCAL sift.enable_agg = off;
		EXECUTE pairs_query(k) INTO b;
		SET LOCAL sift.enable_agg = on;
		c := jsonb_path_query_first(p, '$.**."Summary Coverage"') #>> '{}';
		same := same AND a = b;
		cubes := cubes || CASE c WHEN 'Current' THEN 'c' WHEN 'Corrected with changes' THEN 'd' ELSE '-' END;
	END LOOP;
END $$;

SELECT 'clean' AS state, * FROM keys_line();
-- HOT updates of a column of no index: each row is the root of a chain whose live version is a heap-only tuple, on pages no longer all-visible
UPDATE via SET meta = meta + 1;
UPDATE links SET meta = meta + 1;
UPDATE via SET meta = meta + 1 WHERE g <= 3;
SELECT n_tup_upd = n_tup_hot_upd AS all_hot FROM pg_stat_xact_user_tables WHERE relname IN ('links', 'via') ORDER BY relname;
SELECT 'after HOT updates' AS state, * FROM keys_line();
REINDEX INDEX facts_col;
SELECT 'rebuilt over HOT chains' AS state, * FROM keys_line();
SELECT sift.col_verify('facts_col', true);

CREATE VIEW own_locks AS
	SELECT l.mode FROM pg_locks l WHERE l.pid = pg_backend_pid() AND l.locktype = 'relation' AND l.relation::regclass::text = 'facts_col';
SET plan_cache_mode = force_generic_plan;
PREPARE q(int) AS SELECT count(*), sum(amount) FROM facts f WHERE f.member_id IN (SELECT member_id FROM links WHERE k = $1 AND member_id IS NOT NULL
	UNION SELECT v.member_id FROM links l JOIN via v ON v.g = l.group_id WHERE l.k = $1);
EXPLAIN (COSTS OFF) EXECUTE q(1);
EXECUTE q(1);
BEGIN;
EXECUTE q(1);
SELECT * FROM own_locks;
COMMIT;
RESET plan_cache_mode;
BEGIN;
DECLARE c CURSOR FOR SELECT count(*), sum(amount) FROM facts f WHERE f.member_id IN (SELECT member_id FROM links WHERE k = 2 AND member_id IS NOT NULL
	UNION SELECT v.member_id FROM links l JOIN via v ON v.g = l.group_id WHERE l.k = 2);
FETCH c;
CLOSE c;
SELECT * FROM own_locks;
COMMIT;
SELECT count(*) AS after_commit FROM own_locks;

-- a qual on a leaf of the facts that no summary answers: the scan of the members of the key (Sift Scope Scan) keeps its locks to the COMMIT the same way
CREATE FUNCTION top_node(q text, OUT node text) LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO node;
	node := node::jsonb #>> '{0,Plan,Custom Plan Provider}';
END $$;
CREATE FUNCTION scan_line(k int, OUT node text, OUT same boolean) LANGUAGE plpgsql AS $$
DECLARE
	q text := replace(pairs_query(k), 'WHERE f.member_id', 'WHERE f.amount > 3 AND f.member_id');
	a text;
	b text;
BEGIN
	node := top_node(q);
	EXECUTE q INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE q INTO b;
	SET LOCAL sift.enable_agg = on;
	same := a = b;
END $$;
SET sift.agg_force = on;
SELECT 'Format 2' AS format, * FROM scan_line(3);
SET plan_cache_mode = force_generic_plan;
PREPARE s(int) AS SELECT count(*), sum(amount) FROM facts f WHERE f.amount > 3 AND f.member_id IN (SELECT member_id FROM links WHERE k = $1 AND member_id IS NOT NULL
	UNION SELECT v.member_id FROM links l JOIN via v ON v.g = l.group_id WHERE l.k = $1);
SELECT top_node('EXECUTE s(1)') AS generic;
BEGIN;
EXECUTE s(1);
SELECT * FROM own_locks;
COMMIT;
RESET plan_cache_mode;
BEGIN;
DECLARE c CURSOR FOR SELECT count(*), sum(amount) FROM facts f WHERE f.amount > 3 AND f.member_id IN (SELECT member_id FROM links WHERE k = 2 AND member_id IS NOT NULL
	UNION SELECT v.member_id FROM links l JOIN via v ON v.g = l.group_id WHERE l.k = 2);
FETCH c;
CLOSE c;
SELECT * FROM own_locks;
COMMIT;
SELECT count(*) AS after_commit FROM own_locks;

-- Format 1 reads the pairs from the btrees of the relations for its build and for each read of a key (no summary): over the HOT chains, every key reads the join's rows
DROP INDEX facts_col;
SET sift.test_create_format1 = on;
CREATE INDEX facts_col ON facts USING sift_col (id, member_id, amount)
	WITH (scope = 'k: member_id -> links(member_id, k) | links(group_id, k) via via(g, member_id)');
SET sift.test_create_format1 = off;
SELECT sift.col_verify('facts_col', true);
SELECT 'Format 1' AS format, k, s.* FROM generate_series(1, 6) k, scan_line(k) s;
BEGIN;
DECLARE c CURSOR FOR SELECT count(*), sum(amount) FROM facts f WHERE f.amount > 3 AND f.member_id IN (SELECT member_id FROM links WHERE k = 4 AND member_id IS NOT NULL
	UNION SELECT v.member_id FROM links l JOIN via v ON v.g = l.group_id WHERE l.k = 4);
FETCH c;
CLOSE c;
SELECT * FROM own_locks;
COMMIT;
RESET sift.agg_force;

DEALLOCATE s;
DROP FUNCTION scan_line(int), top_node(text);
DEALLOCATE q;
DROP VIEW own_locks;
DROP FUNCTION keys_line();
DROP FUNCTION pairs_query(int);
DROP TABLE facts, links, via;
DROP EXTENSION pg_sift_test;
