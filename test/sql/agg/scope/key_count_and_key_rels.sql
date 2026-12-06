-- count(DISTINCT key) of the scope key, and the relations joined to the scope key, read from the summary (agg/scope/keys.c, agg/scope/key_rels.c, col/f2/agg/scope/keys.c): the keys whose
-- cube holds a row, of every key, of a list (with keys that have no row and keys the summary does not know), of one key, by key and by month, in a window of the time leaf; the keys a relation
-- joined to the key on its unique column gives, through a chain of such relations, intersected with the keys the statement names. Each statement is run with the node and with the normal plan
-- after every change of the facts (a key whose rows are all deleted, a key whose first rows are new); the first word says they agree, the second that the node read the summary.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';
SET sift.agg_force = on;

CREATE TABLE regions (id int PRIMARY KEY, name text NOT NULL);
INSERT INTO regions VALUES (1, 'north'), (2, 'south'), (3, 'east');
CREATE TABLE tenants (id int PRIMARY KEY, region_id int NOT NULL, tier int NOT NULL, code int NOT NULL);
INSERT INTO tenants SELECT t, 1 + t % 3, t % 4, 1000 + t % 6 FROM generate_series(1, 30) t;
CREATE TABLE pairs (member int NOT NULL, tenant int NOT NULL, PRIMARY KEY (member, tenant)) WITH (autovacuum_enabled = false);
INSERT INTO pairs SELECT m, 1 + (m * 7) % 24 FROM generate_series(1, 300) m;
INSERT INTO pairs SELECT m, 1 + (m * 11 + 3) % 24 FROM generate_series(1, 300) m WHERE m % 4 = 0 ON CONFLICT DO NOTHING;
-- tenants 25..28 have pairs whose members have no facts; 29 and 30 have no pair
INSERT INTO pairs SELECT 900 + t, t FROM generate_series(25, 28) t;
CREATE TABLE facts (id int PRIMARY KEY, member int, at date NOT NULL, v int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, CASE WHEN i % 61 = 0 THEN NULL ELSE 1 + (i * 7919) % 320 END, DATE '2026-01-01' + i % 240, i % 17, 'x' FROM generate_series(1, 9000) i;
CREATE INDEX facts_s ON facts USING sift_col (id, member, at, v) WITH (key_order = 'member, at', scope = 'tenant: member -> pairs(member, tenant)', track_changes = 'ctid');
ANALYZE facts, pairs, tenants, regions;

CREATE FUNCTION scope_same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; plan text := ''; l text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		plan := plan || l;
	END LOOP;
	EXECUTE 'SELECT md5(string_agg(r::text, ''|'' ORDER BY r::text)) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(string_agg(r::text, ''|'' ORDER BY r::text)) FROM (' || q || ') r' INTO b;
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' ||
		(CASE WHEN plan ~ 'Sift Scope Summary' AND plan ~ 'Scope Source: Stored summary' THEN 'summary' WHEN plan ~ 'Sift Scope' THEN 'scope join' ELSE 'normal' END);
END $$;

CREATE TABLE stmts (n int, label text, q text);
INSERT INTO stmts VALUES
	(1, 'keys of every key', 'SELECT count(DISTINCT s.tenant), count(*), sum(f.v) FROM facts f JOIN pairs s ON s.member = f.member'),
	(2, 'keys of a list', 'SELECT count(DISTINCT s.tenant), count(*) FROM facts f JOIN pairs s ON s.member = f.member WHERE s.tenant IN (1, 2, 3, 25, 26, 29, 99)'),
	(3, 'a key with rows', 'SELECT count(DISTINCT s.tenant), count(*) FROM facts f JOIN pairs s ON s.member = f.member WHERE s.tenant = 5'),
	(4, 'a key without rows', 'SELECT count(DISTINCT s.tenant), count(*) FROM facts f JOIN pairs s ON s.member = f.member WHERE s.tenant = 26'),
	(5, 'a key without a pair', 'SELECT count(DISTINCT s.tenant), count(*) FROM facts f JOIN pairs s ON s.member = f.member WHERE s.tenant = 30'),
	(6, 'by key', 'SELECT s.tenant, count(DISTINCT s.tenant), count(*) FROM facts f JOIN pairs s ON s.member = f.member GROUP BY s.tenant'),
	(7, 'a window', 'SELECT count(DISTINCT s.tenant), count(*) FROM facts f JOIN pairs s ON s.member = f.member WHERE f.at >= DATE ''2026-03-01'' AND f.at < DATE ''2026-05-01'''),
	(8, 'a list in a window', 'SELECT count(DISTINCT s.tenant), sum(f.v) FROM facts f JOIN pairs s ON s.member = f.member WHERE s.tenant = ANY (ARRAY[4, 7, 21, 27]) AND f.at < DATE ''2026-02-01'''),
	(9, 'a key by month', 'SELECT date_trunc(''month'', f.at), count(DISTINCT s.tenant), count(*) FROM facts f JOIN pairs s ON s.member = f.member WHERE s.tenant = 8 GROUP BY 1'),
	(10, 'a joined key relation', 'SELECT count(*), sum(f.v), count(DISTINCT s.tenant) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant WHERE t.tier = 2'),
	(11, 'a joined key relation by key', 'SELECT s.tenant, count(*), sum(f.v) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant WHERE t.tier IN (1, 3) GROUP BY s.tenant'),
	(12, 'a chain of key relations', 'SELECT count(*), max(f.v), count(DISTINCT s.tenant) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant JOIN regions r ON r.id = t.region_id WHERE r.name = ''north'''),
	(13, 'a chain and a list of keys', 'SELECT count(*), count(DISTINCT s.tenant) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant JOIN regions r ON r.id = t.region_id WHERE r.name <> ''east'' AND s.tenant IN (1, 2, 3, 4, 5, 6, 26)'),
	(14, 'refused: a key relation and the key bound to one constant', 'SELECT date_trunc(''month'', f.at), count(*) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant WHERE t.tier = 1 AND s.tenant = 5 GROUP BY 1'),
	(15, 'a key relation in a window', 'SELECT count(*), sum(f.v) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant WHERE t.tier = 0 AND f.at >= DATE ''2026-04-01'''),
	(16, 'a key relation that keeps no key', 'SELECT count(*), sum(f.v), count(DISTINCT s.tenant) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant WHERE t.tier = 9'),
	(17, 'group by a column of the key relation', 'SELECT t.tier, count(*) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant GROUP BY t.tier'),
	(18, 'refused: ungrouped output names the key relation', 'SELECT min(t.tier), count(*) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant'),
	(19, 'refused: joined on a column that is not unique', 'SELECT count(*) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.code = s.tenant'),
	(20, 'refused: a key relation joined to the facts', 'SELECT count(*) FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant AND t.tier = f.v'),
	(21, 'refused: an outer join of the key relation', 'SELECT count(*) FROM facts f JOIN pairs s ON s.member = f.member LEFT JOIN tenants t ON t.id = s.tenant WHERE t.tier IS NULL');

SELECT n, label, scope_same(q) FROM stmts ORDER BY n;

-- the facts of every member of tenant 1 deleted (its cube holds no row the snapshot sees), new facts of the members of tenants 25 and 26 (their first rows)
DELETE FROM facts WHERE member IN (SELECT member FROM pairs WHERE tenant = 1);
INSERT INTO facts SELECT 20000 + t, 900 + t, DATE '2026-02-10', 5, 'n' FROM generate_series(25, 26) t;
SELECT n, label, scope_same(q) FROM stmts ORDER BY n;
SELECT count(DISTINCT s.tenant) AS keys_after_writes FROM facts f JOIN pairs s ON s.member = f.member;

-- in a transaction that deleted the rows of tenant 2 itself and inserted rows of tenant 27
BEGIN;
DELETE FROM facts WHERE member IN (SELECT member FROM pairs WHERE tenant = 2);
INSERT INTO facts VALUES (30000, 927, DATE '2026-03-03', 1, 't');
SELECT n, label, scope_same(q) FROM stmts WHERE n IN (1, 2, 6, 10, 12) ORDER BY n;
ROLLBACK;

-- a rescan: a key relation as the inner side of a nested loop over the tiers
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT scope_same('SELECT x.tier, a.n, a.k FROM (VALUES (0), (1), (2)) x(tier) CROSS JOIN LATERAL (SELECT count(*) AS n, count(DISTINCT s.tenant) AS k FROM facts f JOIN pairs s ON s.member = f.member JOIN tenants t ON t.id = s.tenant WHERE t.tier = x.tier) a') AS rescan;
RESET enable_hashjoin;
RESET enable_mergejoin;

VACUUM facts;
SELECT n, label, scope_same(q) FROM stmts ORDER BY n;

-- a text scope key joined to a key relation under a nondeterministic collation ('T1' equals 't1') is not the byte equality the summary keys its keys by, and a unique index under "C" keeps
-- 'T1' and 't1' both, so it makes no row unique under that collation: the statement keeps the join; the same join under the key's own collation reads the summary
CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TABLE tpairs (member int NOT NULL, tenant text NOT NULL, PRIMARY KEY (member, tenant)) WITH (autovacuum_enabled = false);
INSERT INTO tpairs SELECT m, 't' || (1 + m % 6) FROM generate_series(1, 300) m;
CREATE TABLE tfacts (id int PRIMARY KEY, member int, at date NOT NULL, v int) WITH (autovacuum_enabled = false);
INSERT INTO tfacts SELECT i, 1 + (i * 7919) % 300, DATE '2026-01-01' + i % 90, i % 17 FROM generate_series(1, 6000) i;
CREATE INDEX tfacts_s ON tfacts USING sift_col (id, member, at, v) WITH (key_order = 'member, at', scope = 'tenant: member -> tpairs(member, tenant)', track_changes = 'ctid');
CREATE TABLE tkeys (id text NOT NULL, tier int NOT NULL);
CREATE UNIQUE INDEX tkeys_id ON tkeys (id COLLATE "C");
INSERT INTO tkeys VALUES ('t1', 1), ('T1', 1), ('t2', 1), ('t3', 2), ('T4', 1), ('t5', 1);
ANALYZE tfacts, tpairs, tkeys;
SELECT n, scope_same(q) FROM (VALUES
	(1, 'SELECT count(*), sum(f.v) FROM tfacts f JOIN tpairs s ON s.member = f.member JOIN tkeys t ON t.id = s.tenant COLLATE ci WHERE t.tier = 1'),
	(2, 'SELECT s.tenant, count(*) FROM tfacts f JOIN tpairs s ON s.member = f.member JOIN tkeys t ON t.id = s.tenant COLLATE ci WHERE t.tier = 1 GROUP BY s.tenant'),
	(3, 'SELECT count(*), sum(f.v) FROM tfacts f JOIN tpairs s ON s.member = f.member JOIN tkeys t ON t.id = s.tenant COLLATE "C" WHERE t.tier = 1')) x(n, q) ORDER BY n;
DROP TABLE tfacts, tpairs, tkeys;
DROP COLLATION ci;

DROP TABLE stmts, facts, pairs, tenants, regions;
DROP FUNCTION scope_same(text);
