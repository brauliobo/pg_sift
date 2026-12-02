-- plan_statement() plans once when only rewrites that plan no worse fire (scope-key CTEs inline, 1:1 FK-verified key tables stripped) and the rewritten statement runs the aggregate scan;
-- it plans the original too when the rewritten one runs no aggregate scan, or a priced rewrite fired. plan_tick() is folded once per planning, so its notices count the plannings.
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE entities (id int PRIMARY KEY, kind int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO entities SELECT g, g % 5 FROM generate_series(1, 200) g;
CREATE TABLE entity_groups (entity_id int NOT NULL REFERENCES entities(id), group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups SELECT g, 1 + g % 8 FROM generate_series(1, 180) g;
CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');
CREATE TABLE dims (id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT g, 'd' || g % 3 FROM generate_series(0, 9) g;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL REFERENCES entities(id), dim1_id int, event_date date NOT NULL, amount int NOT NULL)
	WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, 1 + (g * 7919) % 200, CASE WHEN g % 19 = 0 THEN NULL ELSE g % 10 END, date '2025-01-01' + g % 180, 1 + g % 50 FROM generate_series(1, 6000) g;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim1_id, event_date, amount) WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
REINDEX INDEX facts_col;
VACUUM (FREEZE, ANALYZE) entities, entity_groups, dims, facts;

CREATE FUNCTION plan_tick(i int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE NOTICE 'planned'; RETURN i; END $$;

CREATE TABLE cases (n int, label text, q text);
INSERT INTO cases VALUES
	(1, 'stripped key table, aggregate scan: once',
	 $q$SELECT eg.group_id, count(*) AS c, sum(f.amount) AS s FROM facts f JOIN entities e ON f.entity_id = e.id JOIN entity_groups eg ON eg.entity_id = e.id
		WHERE eg.group_id = 3 AND f.amount > plan_tick(0) GROUP BY eg.group_id$q$),
	(2, 'stripped key table, grouped by a fact column: once',
	 $q$SELECT f.dim1_id, count(*) AS c FROM facts f JOIN entities e ON f.entity_id = e.id WHERE f.amount > plan_tick(0) GROUP BY f.dim1_id$q$),
	(3, 'scope-key CTE inline, aggregate scan: once',
	 $q$WITH d AS (SELECT id FROM dims WHERE id < 5)
		SELECT 'a' AS arm, count(*) AS c FROM facts f JOIN d ON d.id = f.dim1_id WHERE f.amount > plan_tick(0)
		UNION ALL SELECT 'b', count(*) FROM facts f JOIN d ON d.id = f.dim1_id$q$),
	(4, 'shared CTE, priced: both planned',
	 $q$WITH scoped AS (SELECT entity_id FROM entity_groups WHERE group_id = 3)
		SELECT a.c, b.s FROM (SELECT count(*) AS c FROM facts f JOIN scoped s ON s.entity_id = f.entity_id WHERE f.amount > plan_tick(0)) a,
		(SELECT sum(f.amount) AS s FROM facts f JOIN scoped s ON s.entity_id = f.entity_id) b$q$),
	(5, 'stripped key table, no aggregate scan: the original planned too',
	 $q$SELECT f.id, f.amount FROM facts f JOIN entities e ON f.entity_id = e.id WHERE f.id < 5 AND f.amount > plan_tick(0)$q$),
	(6, 'no rewrite: once',
	 $q$SELECT f.dim1_id, count(*) AS c FROM facts f WHERE f.amount > plan_tick(0) GROUP BY f.dim1_id$q$);

-- parity with sift.enable_agg = off (bag equality), then the plannings of each case
CREATE FUNCTION parity_ok(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE d bigint;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO d FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) x;
	DROP TABLE r_on, r_off;
	RETURN d = 0;
END $$;
SELECT n, label, parity_ok(q) FROM cases ORDER BY n;

SET client_min_messages = notice;
DO $$
DECLARE c record;
BEGIN
	FOR c IN SELECT * FROM cases ORDER BY n LOOP
		RAISE NOTICE 'case %: %', c.n, c.label;
		EXECUTE 'EXPLAIN (COSTS OFF) ' || c.q;
	END LOOP;
END $$;
RESET client_min_messages;
DROP FUNCTION parity_ok(text), plan_tick(int);
DROP TABLE cases, facts, dims, entity_groups, entities;
DROP EXTENSION pg_sift;
