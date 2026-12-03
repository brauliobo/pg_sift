-- Edges of the BM25 engine that the index and a scan of the heap must answer alike: field names with a trailing comma, words over a term in a
-- field, prefixes between the start a long term keeps and the term cap, a keyed search under a volatile qual, the BM25 parameters of the index in
-- the Sift BM25 Score Scan, a ranked search of many terms, the quals of another table a policy or a security barrier view guards, wide prefixes
-- longer than a term, the matches of a policy in the Score Scan and phrases of long words of a field.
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

-- a security barrier view over a join keeps a leaky qual out of the search: its barrier is a qual of the join, not of the table the qual reads
CREATE TABLE ev_dim (key int PRIMARY KEY, tag text);
INSERT INTO ev_dim SELECT i, 't' || i FROM generate_series(0, 99) i;
CREATE TABLE ev_own (key int PRIMARY KEY, owner text);
INSERT INTO ev_own SELECT i, CASE WHEN i % 2 = 0 THEN 'other' ELSE current_user END FROM generate_series(0, 99) i;
VACUUM ANALYZE ev_dim;
VACUUM ANALYZE ev_own;
CREATE VIEW ev_v WITH (security_barrier) AS SELECT d.key, d.tag FROM ev_dim d JOIN ev_own o ON o.key = d.key AND o.owner = current_user;
SET client_min_messages = notice;
SELECT es_pushed($$SELECT s.id FROM es s JOIN ev_v v USING (key) WHERE s.body @@> 'common' AND es_leak(v.tag)
	ORDER BY sift.score(s.ctid) DESC LIMIT 5$$) IS FALSE AS view_leaky_kept_out;
SELECT count(*) AS view_leaky_rows FROM (SELECT s.id FROM es s JOIN ev_v v USING (key) WHERE s.body @@> 'common' AND es_leak(v.tag)
	ORDER BY sift.score(s.ctid) DESC LIMIT 5) x;
RESET client_min_messages;

-- a prefix longer than a term goes wide as any other (a name too long for the cache of unions is not cached), and ** after it is the same prefix
CREATE TABLE ew (id int PRIMARY KEY, body text);
INSERT INTO ew SELECT i, repeat('a', 300) || 'b' || i FROM generate_series(1, 60) i;
INSERT INTO ew VALUES (100, repeat('a', 280)), (101, 'other');
CREATE INDEX ew_idx ON ew USING sift (body);
VACUUM ANALYZE ew;
CREATE TABLE ew_q (label text, q text);
INSERT INTO ew_q VALUES ('prefix', repeat('a', 300) || '*'), ('double star', repeat('a', 300) || '**'), ('long prefix', repeat('a', 1000) || '*');
SET sift.max_expansions = 4;
SELECT label, (SELECT count(*) FROM ew WHERE body @@> q) AS matched,
	(SELECT count(*) FROM (SELECT id FROM ew WHERE body @@> q ORDER BY sift.score(ctid) DESC LIMIT 5) r) AS ranked FROM ew_q ORDER BY label;
SET sift.enable_scan = off;
SET enable_bitmapscan = off;
SELECT label, (SELECT count(*) FROM ew WHERE body @@> q) AS heap_matched FROM ew_q ORDER BY label;
RESET sift.enable_scan;
RESET enable_bitmapscan;
RESET sift.max_expansions;

-- the Score Scan scores the match of a policy, as it filters by it
CREATE TABLE er (id int PRIMARY KEY, body text);
INSERT INTO er SELECT i, repeat('fox ', 1 + i % 3) || 'w' || i FROM generate_series(1, 50) i;
CREATE INDEX er_idx ON er USING sift (body);
VACUUM ANALYZE er;
GRANT SELECT ON er TO ee_bob;
ALTER TABLE er ENABLE ROW LEVEL SECURITY;
CREATE POLICY foxes ON er USING (body @@> 'fox' AND id <= 30);
SET sift.enable_scan = off;
SET ROLE ee_bob;
SELECT count(*) AS policy_rows, bool_and(sift.score(ctid) > 0) AS policy_scored FROM er;
RESET ROLE;
RESET sift.enable_scan;

-- a phrase of a word of a field over a term scores in the Score Scan as a phrase of short words does
CREATE TABLE ef (id int PRIMARY KEY, name text, city text);
CREATE INDEX ef_idx ON ef USING sift ((name || chr(29) || city)) WITH (fields = 'name,city');
INSERT INTO ef VALUES (1, repeat('q', 255) || ' bb', 'lima'), (2, 'pp bb', 'lima'), (3, repeat('x', 240) || repeat('y', 15), 'paris'),
	(4, repeat('x', 235) || repeat('z', 20), 'rome'), (5, repeat('x', 240), 'oslo');
VACUUM ANALYZE ef;
SET sift.enable_scan = off;
SET enable_bitmapscan = off;
SELECT (SELECT sift.score(ctid) FROM ef WHERE (name || chr(29) || city) @@> format('name:"%s bb"', repeat('q', 255)))
	= (SELECT sift.score(ctid) FROM ef WHERE (name || chr(29) || city) @@> 'name:"pp bb"') AS long_phrase_scored;
SELECT array_agg(id ORDER BY id) AS heap_field_prefix FROM ef WHERE (name || chr(29) || city) @@> format('name:%s*', repeat('x', 240));
RESET sift.enable_scan;
RESET enable_bitmapscan;
SELECT array_agg(id ORDER BY id) AS field_prefix FROM ef WHERE (name || chr(29) || city) @@> format('name:%s*', repeat('x', 240));

-- an empty field of sift.field_query is an error, a trailing one too
SELECT sift.field_query('alpha', 'name^3, ');
SELECT sift.field_query('alpha', 'name,,city');

REVOKE USAGE ON SCHEMA sift FROM ee_bob;
DROP VIEW ev_v;
DROP TABLE ee, ee_q, ep, ek, eb, em, es, es_dim, ev_dim, ev_own, ew, ew_q, er, ef;
DROP SEQUENCE ek_seq;
DROP FUNCTION ee_ids(text), ek_flip(), es_leak(text), es_pushed(text);
DROP ROLE ee_bob;
