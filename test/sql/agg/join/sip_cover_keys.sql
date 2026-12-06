-- Sift Join Filter: never chosen over the probes of a primary key for a few keys of an index the key does not sort, even when the cache holds the index and the pages of a
-- sequential read cost more than those of a probe; when chosen, it gives the columns of its index without reading the heap again. Results match those without Sift Aggregate,
-- also after updates and deletes of the transaction.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION sip_plan(q text)
RETURNS TABLE (sip bool, rereads bigint, parity_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	node jsonb;
	diff bigint;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
	SELECT p INTO node FROM jsonb_path_query(j, 'strict $.**') p
		WHERE jsonb_typeof(p) = 'object' AND p ->> 'Custom Plan Provider' = 'Sift Join Filter' LIMIT 1;
	sip := node IS NOT NULL;
	rereads := (node ->> 'Rows Reread From Heap')::bigint;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) d;
	DROP TABLE r_on, r_off;
	parity_ok := diff = 0;
	RETURN NEXT;
END $$;

-- 1. 50 keys of a primary key over an index sorted by another column: the probes of attrs_pkey, not a filtered read of every row of attrs_col
CREATE TABLE attrs (id int PRIMARY KEY, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO attrs SELECT g, 'l' || (g % 97) FROM generate_series(1, 50000) g;
CREATE INDEX attrs_col ON attrs USING sift_col (label, id) WITH (key_order = 'label');
CREATE TABLE members (grp_id int NOT NULL, attr_id int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO members SELECT 1, g * 1000 FROM generate_series(1, 50) g;
INSERT INTO members SELECT 2, g FROM generate_series(1, 5000) g;
CREATE TABLE facts (id int PRIMARY KEY, attr_id int NOT NULL, dt date NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, (g * 7) % 50000 + 1, date '2020-01-01' + g % 1000 FROM generate_series(1, 50000) g;
CREATE INDEX facts_attr ON facts (attr_id);
VACUUM (FREEZE, ANALYZE) attrs, members, facts;

BEGIN;
SET LOCAL seq_page_cost = 100;
SET LOCAL random_page_cost = 4;
SELECT NOT sip AS pk_probes, parity_ok FROM sip_plan('SELECT f.id FROM facts f JOIN attrs a ON a.id = f.attr_id WHERE f.attr_id IN (SELECT attr_id FROM members WHERE grp_id = 1) ORDER BY f.dt DESC, f.id DESC LIMIT 20');
SELECT NOT sip AS pk_probes, parity_ok FROM sip_plan('SELECT a.id, a.label FROM attrs a WHERE a.id IN (SELECT attr_id FROM members WHERE grp_id = 1)');
SELECT NOT sip AS pk_probes, parity_ok FROM sip_plan('SELECT a.id, a.label FROM attrs a WHERE a.id IN (SELECT attr_id FROM members WHERE grp_id = 1) AND a.label <> ''zzz''');
COMMIT;

-- 2. many keys: the filter reads id and kind from entities_col, no row read again from the heap
CREATE TABLE entities (id int PRIMARY KEY, kind text NOT NULL, w numeric(10, 2), pad text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO entities SELECT g, 'k' || (g % 7), g / 100.0, repeat('x', 200) FROM generate_series(1, 50000) g;
CREATE INDEX entities_col ON entities USING sift_col (id, kind, w);
CREATE TABLE memberships (group_id int NOT NULL, entity_id int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO memberships SELECT g % 50, g * 3 FROM generate_series(1, 15000) g;
CREATE INDEX memberships_group ON memberships (group_id, entity_id);
VACUUM (FREEZE, ANALYZE) entities, memberships;

SELECT * FROM sip_plan('SELECT e.id, e.kind FROM entities e WHERE e.id IN (SELECT entity_id FROM memberships WHERE group_id = 7)');
SELECT * FROM sip_plan('SELECT e.id, e.kind, e.w FROM entities e WHERE e.id IN (SELECT entity_id FROM memberships WHERE group_id = 7) AND e.kind <> ''k3''');
-- a column outside the index: each row the filter keeps is read from the heap
SELECT sip, rereads > 0 AS reread, parity_ok FROM sip_plan('SELECT e.id, length(e.pad) FROM entities e WHERE e.id IN (SELECT entity_id FROM memberships WHERE group_id = 7)');

-- the updates and deletes of the transaction, of rows the filter keeps
BEGIN;
UPDATE entities SET kind = 'moved' WHERE id IN (21, 171, 321);
DELETE FROM entities WHERE id IN (471, 621);
INSERT INTO entities VALUES (50001, 'new', 1, 'y');
INSERT INTO memberships VALUES (7, 50001);
SELECT sip, parity_ok FROM sip_plan('SELECT e.id, e.kind FROM entities e WHERE e.id IN (SELECT entity_id FROM memberships WHERE group_id = 7)');
SELECT count(*), count(*) FILTER (WHERE kind = 'moved') AS moved FROM entities e WHERE e.id IN (SELECT entity_id FROM memberships WHERE group_id = 7);
ROLLBACK;

-- another transaction's update, committed: the snapshot of the statement
UPDATE entities SET kind = 'later' WHERE id = 21;
SELECT sip, parity_ok FROM sip_plan('SELECT e.id, e.kind FROM entities e WHERE e.id IN (SELECT entity_id FROM memberships WHERE group_id = 7)');

-- 3. Default GUCs (parallel enabled), wide payload, unsorted sift_col: small key set picks PK index probes; larger key set picks Sift Join Filter with covering projection
CREATE TABLE wide_attrs (id int PRIMARY KEY, label text NOT NULL, pad text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wide_attrs SELECT g, 'l' || (g % 97), repeat('x', 600)
-- 200k wide rows (25 granules, > 100 MB heap) needed to exercise Parallel Sift Join Filter vs PK index probes under default GUCs
FROM generate_series(1, 200000) g;
CREATE INDEX wide_attrs_col ON wide_attrs USING sift_col (label, id) WITH (key_order = 'label');
CREATE TABLE wide_members (grp_id int NOT NULL, attr_id int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO wide_members SELECT 1, (g * 653) % 200000 + 1 FROM generate_series(1, 300) g;
INSERT INTO wide_members SELECT 2, g * 10 FROM generate_series(1, 5000) g;
INSERT INTO wide_members SELECT 3, g FROM generate_series(1, 25000) g;
VACUUM (FREEZE, ANALYZE) wide_attrs, wide_members;

RESET max_parallel_workers_per_gather;
SELECT NOT sip AS pk_probes, parity_ok FROM sip_plan('SELECT a.id, a.label FROM wide_attrs a WHERE a.id IN (SELECT attr_id FROM wide_members WHERE grp_id = 1)');
SELECT NOT sip AS pk_probes, parity_ok FROM sip_plan('SELECT a.id, a.label FROM wide_attrs a WHERE a.id IN (SELECT attr_id FROM wide_members WHERE grp_id = 1) AND a.label <> ''zzz''');
SELECT NOT sip AS pk_probes, parity_ok FROM sip_plan('SELECT a.id, length(a.pad) FROM wide_attrs a WHERE a.id IN (SELECT attr_id FROM wide_members WHERE grp_id = 1) AND a.label <> ''zzz''');
BEGIN;
SET LOCAL seq_page_cost = 100;
SET LOCAL random_page_cost = 4;
SELECT NOT sip AS pk_probes, parity_ok FROM sip_plan('SELECT a.id, a.label FROM wide_attrs a WHERE a.id IN (SELECT attr_id FROM wide_members WHERE grp_id = 1) AND a.label <> ''zzz''');
COMMIT;
SELECT sip AS parallel_sip, parity_ok FROM sip_plan('SELECT a.id, a.label FROM wide_attrs a WHERE a.id IN (SELECT attr_id FROM wide_members WHERE grp_id = 2)');
SET max_parallel_workers_per_gather = 0;
SELECT sip, rereads = 0 AS zero_rereads, parity_ok FROM sip_plan('SELECT a.id, a.label FROM wide_attrs a WHERE a.id IN (SELECT attr_id FROM wide_members WHERE grp_id = 2)');

-- 4. Unindexed correlated column and non-leading text range under key_order = 'bucket': heap correlation does not collapse the floor (F2 and F1)
CREATE TABLE attrs_b (id int PRIMARY KEY, bucket int NOT NULL, created_seq int NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO attrs_b SELECT g, g % 97, g, 'l' || lpad((g % 97)::text, 2, '0') FROM generate_series(1, 50000) g;
CREATE INDEX attrs_b_col ON attrs_b USING sift_col (bucket, id, label) WITH (key_order = 'bucket');
CREATE TABLE attrs_b1 (LIKE attrs_b INCLUDING CONSTRAINTS);
ALTER TABLE attrs_b1 ADD PRIMARY KEY (id);
INSERT INTO attrs_b1 SELECT * FROM attrs_b;
SET sift.test_create_format1 = on;
CREATE INDEX attrs_b1_col ON attrs_b1 USING sift_col (bucket, id, label) WITH (key_order = 'bucket');
RESET sift.test_create_format1;
VACUUM (FREEZE, ANALYZE) attrs_b, attrs_b1;

BEGIN;
SET LOCAL seq_page_cost = 100;
SET LOCAL random_page_cost = 4;
SELECT t, p.name, NOT sip AS pk_probes, parity_ok
FROM unnest(ARRAY['attrs_b', 'attrs_b1']) t, (VALUES
	('unindexed correlated', 'SELECT a.id, a.label FROM %s a WHERE a.id IN (SELECT attr_id FROM members WHERE grp_id = 1) AND a.created_seq <= 500'),
	('non-leading text range', $q$SELECT a.id, a.label FROM %s a WHERE a.id IN (SELECT attr_id FROM members WHERE grp_id = 1) AND a.label <= 'l05'$q$)) p(name, q),
	sip_plan(format(p.q, t)) ORDER BY t, p.name;
COMMIT;

DROP TABLE attrs_b, attrs_b1, wide_attrs, wide_members, attrs, members, facts, entities, memberships;
DROP FUNCTION sip_plan(text);
