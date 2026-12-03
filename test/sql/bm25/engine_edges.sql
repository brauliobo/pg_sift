-- Edges of the BM25 engine that the index and a scan of the heap must answer alike: field names with a trailing comma, words over a term in a
-- field, prefixes between the start a long term keeps and the term cap, a keyed search under a volatile qual, the BM25 parameters of the index in
-- the Sift BM25 Score Scan, a ranked search of many terms, and the quals of another table a policy guards.
SET client_min_messages = warning;

-- an empty field name, a trailing comma's, names no section
CREATE TABLE ee (id int PRIMARY KEY, name text, city text);
CREATE INDEX ee_bad ON ee USING sift ((name || chr(29) || city)) WITH (fields = 'name,');
CREATE INDEX ee_bad ON ee USING sift ((name || chr(29) || city)) WITH (fields = 'a1,b2,c3,d4,e5,f6,g7,h8,i9,j10,k11,l12,m13,n14,');

-- a word of a field over a term is a term of the field (hashed), and the index finds it as a scan of the heap does
CREATE INDEX ee_idx ON ee USING sift ((name || chr(29) || city)) WITH (fields = 'name,city');
INSERT INTO ee VALUES (1, repeat('x', 300), 'paris'), (2, repeat('x', 299) || 'y', 'rome'), (3, 'short', repeat('x', 300)),
	(4, repeat('x', 300) || ' ' || repeat('z', 280), 'oslo');
CREATE FUNCTION ee_ids(q text) RETURNS int[] LANGUAGE sql AS
	$$ SELECT array_agg(id ORDER BY id) FROM ee WHERE (name || chr(29) || city) @@> q $$;
CREATE TABLE ee_q (label text, q text);
INSERT INTO ee_q VALUES ('name word', format('name:%s', repeat('x', 300))), ('city word', format('city:%s', repeat('x', 300))),
	('name phrase', format('name:"%s %s"', repeat('x', 300), repeat('z', 280))), ('plain word', repeat('x', 300));
SELECT label, ee_ids(q) AS indexed FROM ee_q ORDER BY label;
SET sift.enable_scan = off;
SET enable_bitmapscan = off;
SELECT label, ee_ids(q) AS heap FROM ee_q ORDER BY label;
RESET sift.enable_scan;
RESET enable_bitmapscan;

-- a prefix longer than the start a hashed term keeps matches the words it starts and the hashed terms of that start, not a shorter word of that start
CREATE TABLE ep (id int PRIMARY KEY, body text);
CREATE INDEX ep_idx ON ep USING sift (body);
INSERT INTO ep VALUES (1, repeat('a', 240) || 'b'), (2, repeat('a', 236) || 'c'), (3, repeat('a', 300));
SELECT array_agg(id ORDER BY id) AS long_prefix FROM ep WHERE body @@> (repeat('a', 240) || '*');
SELECT array_agg(id ORDER BY id) AS over_term FROM ep WHERE body @@> (repeat('a', 256) || '*');
SET sift.enable_scan = off;
SET enable_bitmapscan = off;
SELECT array_agg(id ORDER BY id) AS heap_long_prefix FROM ep WHERE body @@> (repeat('a', 240) || '*');
RESET sift.enable_scan;
RESET enable_bitmapscan;

-- a keyed search checks a volatile qual once per row: the ranker scores the rows the first pass kept
CREATE TABLE ek (id int PRIMARY KEY, body text, key int);
INSERT INTO ek SELECT i, 'common w' || i % 7, i % 100 FROM generate_series(1, 2000) i;
CREATE INDEX ek_idx ON ek USING sift (body) INCLUDE (key);
VACUUM ANALYZE ek;
CREATE SEQUENCE ek_seq;
CREATE FUNCTION ek_flip() RETURNS bool LANGUAGE sql VOLATILE AS $$ SELECT nextval('ek_seq') % 2 = 1 $$;
SET enable_sort = off;
SET enable_incremental_sort = off;
SELECT count(*) AS keyed_rows FROM (SELECT id FROM ek WHERE body @@> 'common' AND ek_flip() ORDER BY key, sift.score(ctid) DESC LIMIT 5) s;
RESET enable_sort;
RESET enable_incremental_sort;

-- the Sift BM25 Score Scan scores with the k1 and b of the index of the column
CREATE TABLE eb (id int PRIMARY KEY, body text);
INSERT INTO eb SELECT i, repeat('fox ', 1 + i % 5) || 'w' || i FROM generate_series(1, 200) i;
CREATE INDEX eb_idx ON eb USING sift (body) WITH (k1 = 3.0, b = 0.2);
VACUUM ANALYZE eb;
CREATE TEMP TABLE eb_index AS SELECT id, sift.score(ctid) AS s FROM eb WHERE body @@> 'fox';
SET sift.enable_scan = off;
SELECT count(*) AS scored, bool_and(h.s = i.s) AS same_scores
FROM (SELECT id, sift.score(ctid) AS s FROM eb WHERE body @@> 'fox') h JOIN eb_index i USING (id);
RESET sift.enable_scan;

-- the top 10 of a query of 200 terms are those of ranking every match: the bounds of many leaves cover the rounding of their sums
CREATE TABLE em (id int PRIMARY KEY, body text);
INSERT INTO em SELECT i, (SELECT string_agg('t' || ((i * 7 + j * 13) % 200), ' ') FROM generate_series(1, 1 + i % 40) j) FROM generate_series(1, 3000) i;
CREATE INDEX em_idx ON em USING sift (body);
VACUUM ANALYZE em;
SELECT string_agg('t' || j, ' OR ') AS q FROM generate_series(0, 199) j \gset
SELECT (SELECT array_agg(id) FROM (SELECT id FROM em WHERE body @@> :'q' ORDER BY sift.score(ctid) DESC, id LIMIT 10) a)
	= (SELECT array_agg(id) FROM (SELECT id FROM (SELECT id, sift.score(ctid) AS s FROM em WHERE body @@> :'q') r ORDER BY s DESC, id LIMIT 10) b)
	AS same_top10;

-- the quals on a table a policy guards are pushed into the search only when they leak nothing about the rows the policy hides
CREATE TABLE es (id int PRIMARY KEY, body text, key int);
INSERT INTO es SELECT i, 'common w' || i % 7, i % 100 FROM generate_series(1, 5000) i;
CREATE INDEX es_idx ON es USING sift (body) INCLUDE (key);
CREATE TABLE es_dim (key int PRIMARY KEY, owner text, tag text);
INSERT INTO es_dim SELECT i, CASE WHEN i % 2 = 0 THEN 'other' ELSE 'ee_bob' END, 't' || i FROM generate_series(0, 99) i;
VACUUM ANALYZE es;
VACUUM ANALYZE es_dim;
CREATE ROLE ee_bob;
GRANT SELECT ON es, es_dim TO ee_bob;
GRANT USAGE ON SCHEMA sift TO ee_bob;
ALTER TABLE es_dim ENABLE ROW LEVEL SECURITY;
CREATE POLICY own ON es_dim USING (owner = current_user);
CREATE FUNCTION es_leak(t text) RETURNS bool LANGUAGE plpgsql COST 0.0001 AS
	$$ BEGIN IF t = 't4' THEN RAISE NOTICE 'es_leak saw %', t; END IF; RETURN true; END $$;
CREATE FUNCTION es_pushed(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	plan json;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON, COSTS OFF) ' || q INTO plan;
	RETURN plan::text LIKE '%Join Tests%';
END $$;
SET ROLE ee_bob;
SET client_min_messages = notice;
SELECT es_pushed($$SELECT s.id FROM es s JOIN es_dim d USING (key) WHERE s.body @@> 'common' AND es_leak(d.tag)
	ORDER BY sift.score(s.ctid) DESC LIMIT 5$$) IS FALSE AS leaky_kept_out;
SELECT count(*) AS leaky_rows FROM (SELECT s.id FROM es s JOIN es_dim d USING (key) WHERE s.body @@> 'common' AND es_leak(d.tag)
	ORDER BY sift.score(s.ctid) DESC LIMIT 5) x;
SELECT es_pushed($$SELECT s.id FROM es s JOIN es_dim d USING (key) WHERE s.body @@> 'common' AND d.tag = 't5'
	ORDER BY sift.score(s.ctid) DESC LIMIT 5$$) AS leakproof_pushed;
RESET client_min_messages;
RESET ROLE;
REVOKE USAGE ON SCHEMA sift FROM ee_bob;
DROP TABLE ee, ee_q, ep, ek, eb, em, es, es_dim;
DROP SEQUENCE ek_seq;
DROP FUNCTION ee_ids(text), ek_flip(), es_leak(text), es_pushed(text);
DROP ROLE ee_bob;
