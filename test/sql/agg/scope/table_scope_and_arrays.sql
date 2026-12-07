-- sift_table parity for Scope Scan, partitioned Scope Scan, Scope Top-N (with live overlay & DROP COLUMN), and native array column shredding (+col[] / col[] on text[], int4[], int8[]).
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE FUNCTION sc_check(q text, q_pg text, expect_pattern text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	d int;
	c int;
	matched bool := false;
	l text;
BEGIN
	PERFORM set_config('sift.agg_force', 'on', true);
	PERFORM set_config('seq_page_cost', '10000', true);
	PERFORM set_config('random_page_cost', '10000', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF l ~ expect_pattern THEN matched := true; END IF;
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE _sca AS ' || q;
	EXECUTE 'CREATE TEMP TABLE _scb AS ' || q_pg;
	SELECT count(*) INTO c FROM _sca;
	SELECT count(*) INTO d FROM ((TABLE _sca EXCEPT ALL TABLE _scb) UNION ALL (TABLE _scb EXCEPT ALL TABLE _sca)) t;
	DROP TABLE _sca, _scb;
	IF NOT matched THEN
		RETURN format('PLAN_MISSING(%s) rows=%s diff=%s', expect_pattern, c, d);
	END IF;
	RETURN format('ok rows=%s diff=%s', c, d);
END $$;

-- 1. Unpartitioned & partitioned sift_table Scope Scan + multi-key weights
CREATE TABLE sc_mem (scope_id int NOT NULL, entity_id int NOT NULL, PRIMARY KEY (scope_id, entity_id));
CREATE INDEX sc_mem_j ON sc_mem USING sift_col (entity_id, scope_id) WITH (track_changes = 'ctid');
INSERT INTO sc_mem VALUES (1, 10), (1, 20), (2, 20), (2, 30), (3, 40);

CREATE TABLE sc_facts (
	id bigint NOT NULL UNIQUE,
	entity_id int NOT NULL,
	ts timestamptz NOT NULL,
	grp text NOT NULL,
	val int NOT NULL,
	doc jsonb NOT NULL
) USING sift_table;
SELECT sift.table_set_paths('sc_facts', 'doc', 'doc.k text');
SELECT sift.table_set_option('sc_facts', 'scope', 'scope_id: entity_id -> sc_mem(entity_id, scope_id)');
SELECT sift.table_set_option('sc_facts', 'key_order', 'entity_id, ts');
INSERT INTO sc_facts
SELECT i, (i % 4 + 1) * 10, timestamptz '2026-01-01 00:00Z' + i * interval '1 minute',
	'g' || (i % 3), i % 10, jsonb_build_object('k', 'j' || (i % 2))
FROM generate_series(1, 2000) i;
ANALYZE sc_facts, sc_mem;
SELECT busy FROM sift.table_maintain('sc_facts') \gset

SELECT sc_check(
	'SELECT f.grp, count(*) AS cnt, count(DISTINCT f.entity_id) AS dc, sum(f.val) AS sv FROM sc_facts f JOIN sc_mem m ON m.entity_id = f.entity_id WHERE m.scope_id IN (1, 2) AND f.doc->>''k'' = ''j0'' GROUP BY f.grp',
	'SELECT f.grp, count(*) AS cnt, count(DISTINCT f.entity_id) AS dc, sum(f.val) AS sv FROM sc_facts f JOIN sc_mem m ON m.entity_id = f.entity_id WHERE m.scope_id IN (1, 2) AND f.doc->>''k'' = ''j0'' AND random() < 2 GROUP BY f.grp',
	'Sift Scope Scan'
) AS tbl_scope_scan;

-- Scope Top-N with Stored Top-N + Heap Fetches, after committed overlay DML and uncommitted edits
SELECT sc_check(
	'SELECT f.id, f.entity_id, f.ts, f.grp, f.val FROM sc_facts f JOIN sc_mem m ON m.entity_id = f.entity_id WHERE m.scope_id = 1 ORDER BY f.ts DESC, f.id DESC LIMIT 6',
	'SELECT f.id, f.entity_id, f.ts, f.grp, f.val FROM sc_facts f JOIN sc_mem m ON m.entity_id = f.entity_id WHERE m.scope_id = 1 AND random() < 2 ORDER BY f.ts DESC, f.id DESC LIMIT 6',
	'Sift Scope Summary'
) AS tbl_scope_topn;

INSERT INTO sc_mem VALUES (1, 30);
DELETE FROM sc_mem WHERE scope_id = 1 AND entity_id = 10;
DELETE FROM sc_facts WHERE id IN (1998, 1999);
INSERT INTO sc_facts VALUES (5001, 30, timestamptz '2026-02-01 00:00Z', 'g1', 42, '{"k":"j0"}');
SELECT sc_check(
	'SELECT f.id, f.entity_id, f.ts, f.grp, f.val FROM sc_facts f JOIN sc_mem m ON m.entity_id = f.entity_id WHERE m.scope_id = 1 ORDER BY f.ts DESC, f.id DESC LIMIT 6',
	'SELECT f.id, f.entity_id, f.ts, f.grp, f.val FROM sc_facts f JOIN sc_mem m ON m.entity_id = f.entity_id WHERE m.scope_id = 1 AND random() < 2 ORDER BY f.ts DESC, f.id DESC LIMIT 6',
	'Sift Scope '
) AS tbl_scope_topn_overlay;

-- Partitioned sift_table Scope Scan
CREATE TABLE sc_part (
	day date NOT NULL,
	id bigint NOT NULL,
	entity_id int NOT NULL,
	grp text NOT NULL,
	w int NOT NULL,
	PRIMARY KEY (day, id)
) PARTITION BY RANGE (day);
CREATE TABLE sc_part_1 PARTITION OF sc_part FOR VALUES FROM ('2026-01-01') TO ('2026-02-01') USING sift_table;
CREATE TABLE sc_part_2 PARTITION OF sc_part FOR VALUES FROM ('2026-02-01') TO ('2026-03-01') USING sift_table;
SELECT sift.table_set_option('sc_part_1', 'scope', 'scope_id: entity_id -> sc_mem(entity_id, scope_id)');
SELECT sift.table_set_option('sc_part_2', 'scope', 'scope_id: entity_id -> sc_mem(entity_id, scope_id)');
INSERT INTO sc_part SELECT date '2026-01-01' + ((i % 45)::int), i, (i % 4 + 1) * 10, 'p' || (i % 3), (i % 5) + 1 FROM generate_series(1, 300) i;
ANALYZE sc_part;
SELECT busy FROM sift.table_maintain('sc_part_1') \gset
SELECT busy FROM sift.table_maintain('sc_part_2') \gset

SELECT sc_check(
	'SELECT f.grp, count(*) AS cnt, count(DISTINCT f.entity_id) AS dc, sum(f.w) AS sw FROM sc_part f JOIN sc_mem m ON m.entity_id = f.entity_id WHERE m.scope_id = 1 GROUP BY f.grp',
	'SELECT f.grp, count(*) AS cnt, count(DISTINCT f.entity_id) AS dc, sum(f.w) AS sw FROM sc_part f JOIN sc_mem m ON m.entity_id = f.entity_id WHERE m.scope_id = 1 AND random() < 2 GROUP BY f.grp',
	'Sift Scope Scan'
) AS part_tbl_scope_scan;

-- 2. Native array shredding on sift_table (+col[] / col[] across text[], int4[], int8[] + DROP/RENAME + SAVEPOINT + VACUUM FULL + sift.check)
CREATE TABLE tbl_arr (
	id int PRIMARY KEY,
	grp int NOT NULL,
	drop_me int,
	tags text[],
	nums int4[],
	bigs int8[]
) USING sift_table;
SELECT sift.table_set_paths('tbl_arr', 'tags', '+tags[] text');
SELECT sift.table_set_paths('tbl_arr', 'nums', 'nums[] int4');
SELECT sift.table_set_paths('tbl_arr', 'bigs', '+bigs[] int8');
INSERT INTO tbl_arr VALUES
	(1, 1, 9, ARRAY['a', 'b', 'a'], ARRAY[10, 20], ARRAY[100, 200]),
	(2, 1, 9, ARRAY[]::text[], ARRAY[]::int4[], ARRAY[300]),
	(3, 2, 9, NULL, ARRAY[NULL, 30], NULL),
	(4, 2, 9, ARRAY['b', 'c'], NULL, ARRAY[]::int8[]);
SELECT busy FROM sift.table_maintain('tbl_arr') \gset
ALTER TABLE tbl_arr DROP COLUMN drop_me;
ALTER TABLE tbl_arr RENAME COLUMN tags TO labels;

BEGIN;
SAVEPOINT arr_sp;
SELECT sift.table_set_paths('tbl_arr', 'labels', NULL);
INSERT INTO tbl_arr VALUES (99, 1, ARRAY['z'], ARRAY[1], ARRAY[2]);
ROLLBACK TO arr_sp;
INSERT INTO tbl_arr VALUES (5, 1, ARRAY['c', 'd'], ARRAY[40], ARRAY[400]);
COMMIT;
ANALYZE tbl_arr;

SELECT sc_check(
	'SELECT u.el, count(*) AS cnt, count(DISTINCT a.id) AS dc FROM tbl_arr a, unnest(a.labels) u(el) WHERE cardinality(a.labels) >= 1 GROUP BY u.el',
	'SELECT u.el, count(*) AS cnt, count(DISTINCT a.id) AS dc FROM tbl_arr a, unnest(a.labels) u(el) WHERE random() < 2 AND cardinality(a.labels) >= 1 GROUP BY u.el',
	'Sift Aggregate'
) AS tbl_arr_text_card;

SELECT sc_check(
	'SELECT u.n, count(*) AS cnt, sum(a.grp) AS sg FROM tbl_arr a LEFT JOIN LATERAL unnest(a.nums) u(n) ON true GROUP BY u.n',
	'SELECT u.n, count(*) AS cnt, sum(a.grp) AS sg FROM tbl_arr a LEFT JOIN LATERAL unnest(a.nums) u(n) ON true WHERE random() < 2 GROUP BY u.n',
	'Sift Aggregate'
) AS tbl_arr_int4;

VACUUM FULL tbl_arr;
SELECT sc_check(
	'SELECT u.b, count(*) AS cnt FROM tbl_arr a, unnest(a.bigs) u(b) GROUP BY u.b',
	'SELECT u.b, count(*) AS cnt FROM tbl_arr a, unnest(a.bigs) u(b) WHERE random() < 2 GROUP BY u.b',
	'Sift Aggregate'
) AS tbl_arr_int8_vacfull;

SELECT count(*) AS sc_problems FROM sift.check('sc_facts'::regclass);
SELECT count(*) AS arr_problems FROM sift.check('tbl_arr'::regclass);

DROP FUNCTION sc_check(text, text, text);
DROP TABLE sc_facts, sc_part, sc_mem, tbl_arr;
