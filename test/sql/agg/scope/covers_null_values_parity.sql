-- Parity tests for the fixes of Wave B: covers() NULL filtering (#1), VALUES unreferenced columns (#2), check_dim_rel raising filters (#3),
-- Top-N NULL-dated rows with new keys (#4), extra equality join predicates (#5), and relationOids invalidation (#6).
\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE members (entity_id int NOT NULL, set_id int NOT NULL, deleted_at timestamp) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX members_live ON members (set_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX members_journal ON members USING sift_col (entity_id, set_id) WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO members SELECT e, 1 + (e - 1) / 30, NULL FROM generate_series(1, 120) e;
CREATE TABLE dim_a (id int PRIMARY KEY, enabled bool NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_a SELECT d, d <= 160 AND d % 7 <> 0, 'l' || d FROM generate_series(1, 3000) d;
CREATE TABLE dim_b (id int PRIMARY KEY, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_b SELECT d, 'b' || d FROM generate_series(1, 120) d;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL REFERENCES dim_b (id), dim_a_id int, event_date date, amount float8) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i % 120), CASE WHEN i % 25 = 0 THEN NULL ELSE 1 + (i % 30) END, DATE '2025-01-01' + (i % 700), (i % 41) * 0.5 FROM generate_series(1, 12000) i;
CREATE INDEX facts_scope ON facts USING sift_col (id, entity_id, dim_a_id, event_date, amount)
	WITH (key_order = 'entity_id, event_date', scope = 'set_id: entity_id -> members(entity_id, set_id)', track_changes = 'ctid');
CREATE TABLE r2_members (item_id int NOT NULL, grp_id int NOT NULL, tag int NOT NULL, removed_at timestamp) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX r2_members_live ON r2_members (grp_id, item_id) WHERE removed_at IS NULL;
CREATE INDEX r2_members_journal ON r2_members USING sift_col (item_id, grp_id) WITH (track_changes = 'ctid') WHERE removed_at IS NULL;
INSERT INTO r2_members SELECT e, 1, 1, NULL FROM generate_series(1, 120) e;
CREATE TABLE r2_facts (id int PRIMARY KEY, item_id int NOT NULL, tag int NOT NULL, dt date NOT NULL, val float8) WITH (autovacuum_enabled = false);
INSERT INTO r2_facts SELECT i, 1 + (i % 120), 2, DATE '2025-01-01' + (i % 700), (i % 41) * 0.5 FROM generate_series(1, 12000) i;
CREATE INDEX r2_facts_scope ON r2_facts USING sift_col (id, item_id, dt, val)
	WITH (key_order = 'item_id, dt', scope = 'grp_id: item_id -> r2_members(item_id, grp_id)', track_changes = 'ctid');
CREATE TABLE r1_members (item_id int NOT NULL, grp_id int NOT NULL, removed_at timestamp) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX r1_members_live ON r1_members (grp_id, item_id) WHERE removed_at IS NULL;
CREATE INDEX r1_members_journal ON r1_members USING sift_col (item_id, grp_id) WITH (track_changes = 'ctid') WHERE removed_at IS NULL;
INSERT INTO r1_members SELECT e, 1, NULL FROM generate_series(1, 120) e;
CREATE TABLE r1_facts (id int PRIMARY KEY, item_id int NOT NULL, dt date, val float8) WITH (autovacuum_enabled = false);
INSERT INTO r1_facts SELECT i, 1 + (i % 120), DATE '2025-01-01' + (i % 700), (i % 41) * 0.5 FROM generate_series(1, 12000) i;
CREATE INDEX r1_facts_scope ON r1_facts USING sift_col (id, item_id, dt, val)
	WITH (key_order = 'item_id, dt', scope = 'grp_id: item_id -> r1_members(item_id, grp_id)', track_changes = 'ctid');
ANALYZE members, dim_a, dim_b, facts, r2_members, r2_facts, r1_members, r1_facts;

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual jsonb; expected jsonb;
BEGIN
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO actual;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO expected;
	SET LOCAL sift.enable_agg = on;
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;

-- #1a: covers() must not fold a semi join when the equated column on b can be NULL (deleted_at NULL matching)
SELECT pg_temp.same($q$
	SELECT g.set_id, count(*) FROM facts f JOIN members g ON g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.set_id IN (1, 2)
	WHERE EXISTS (SELECT 1 FROM members m WHERE m.deleted_at = g.deleted_at AND m.deleted_at IS NULL AND m.set_id IN (1, 2))
	GROUP BY g.set_id ORDER BY 1
$q$) AS covers_null_exists;

-- #1b: covers() must not fold when the fact column in the semi has NULLs
SELECT pg_temp.same($q$
	SELECT count(*) FROM facts f JOIN members g ON g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.set_id = 2
	WHERE f.dim_a_id IN (SELECT f2.dim_a_id FROM facts f2)
$q$) AS covers_null_in;

-- #1 positive: a valid duplicate IN+JOIN still folds when the equated column is NOT NULL
SELECT pg_temp.same($q$
	SELECT g.set_id, count(*) FROM facts f JOIN members g ON g.entity_id = f.entity_id AND g.deleted_at IS NULL AND g.set_id IN (1, 2)
	WHERE f.entity_id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL AND set_id IN (1, 2))
	GROUP BY g.set_id ORDER BY 1
$q$) AS covers_valid_fold;

-- #2a: VALUES with unreferenced volatile column (nextval) must not be folded into the summary
CREATE SEQUENCE wb_seq;
SELECT pg_temp.same($q$
	SELECT p.n, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-03-31', nextval('wb_seq')), (2, DATE '2026-03-01', DATE '2026-03-31', nextval('wb_seq'))) p(n, s, e, u)
	ON f.event_date BETWEEN p.s AND p.e WHERE g.set_id = 2 AND g.deleted_at IS NULL GROUP BY p.n ORDER BY p.n
$q$) AS values_volatile;
SELECT nextval('wb_seq') = 5 AS values_volatile_advanced;

-- #2b: VALUES with unreferenced raising expression: the error must still be raised, not silently swallowed
DO $$ BEGIN
	PERFORM p.n, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-03-31', 1 / (CASE WHEN current_setting('TimeZone') <> '' THEN 0 ELSE 1 END)),
		(2, DATE '2026-03-01', DATE '2026-03-31', 1)) p(n, s, e, u)
	ON f.event_date BETWEEN p.s AND p.e WHERE g.set_id = 2 AND g.deleted_at IS NULL GROUP BY p.n;
	RAISE EXCEPTION 'expected division by zero';
EXCEPTION WHEN division_by_zero THEN NULL;
END $$;

-- #2c: VALUES with unreferenced InitPlan raising cardinality error
DO $$ BEGIN
	PERFORM p.n, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-03-31', (SELECT id FROM dim_a)),
		(2, DATE '2026-03-01', DATE '2026-03-31', 1)) p(n, s, e, u)
	ON f.event_date BETWEEN p.s AND p.e WHERE g.set_id = 2 AND g.deleted_at IS NULL GROUP BY p.n;
	RAISE EXCEPTION 'expected cardinality violation';
EXCEPTION WHEN cardinality_violation THEN NULL;
END $$;

-- #2d: VALUES with unreferenced InitPlan volatile side effect (nextval)
SELECT pg_temp.same($q$
	SELECT p.n, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-03-31', (SELECT nextval('wb_seq'))),
		(2, DATE '2026-03-01', DATE '2026-03-31', (SELECT nextval('wb_seq')))) p(n, s, e, u)
	ON f.event_date BETWEEN p.s AND p.e WHERE g.set_id = 2 AND g.deleted_at IS NULL GROUP BY p.n ORDER BY p.n
$q$) AS values_initplan_volatile;
SELECT nextval('wb_seq') = 10 AS values_initplan_volatile_advanced;

-- #2e: VALUES with unreferenced STABLE raising builtin (current_setting)
DO $$ BEGIN
	PERFORM p.n, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-03-31', current_setting('no.such.guc')),
		(2, DATE '2026-03-01', DATE '2026-03-31', 'ok')) p(n, s, e, u)
	ON f.event_date BETWEEN p.s AND p.e WHERE g.set_id = 2 AND g.deleted_at IS NULL GROUP BY p.n;
	RAISE EXCEPTION 'expected undefined object';
EXCEPTION WHEN undefined_object THEN NULL;
END $$;

-- #2f: VALUES with unreferenced STABLE side-effecting builtin (pg_current_xact_id)
BEGIN;
SELECT pg_current_xact_id_if_assigned() IS NULL AS values_xid_before;
DO $$ BEGIN
	PERFORM p.n, count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN (VALUES (1, DATE '2025-03-01', DATE '2025-03-31', pg_current_xact_id()),
		(2, DATE '2026-03-01', DATE '2026-03-31', pg_current_xact_id())) p(n, s, e, u)
	ON f.event_date BETWEEN p.s AND p.e WHERE g.set_id = 2 AND g.deleted_at IS NULL GROUP BY p.n;
END $$;
SELECT pg_current_xact_id_if_assigned() IS NOT NULL AS values_xid_after;
ROLLBACK;

-- #3: check_dim_rel refuses a raising filter or InitPlan on an empty scope key (returns 0 rows in PG without raising) and matches on non-empty keys
BEGIN;
SET LOCAL enable_mergejoin = off;
SELECT pg_temp.same($q$
	SELECT count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN dim_a l ON l.id = f.dim_a_id AND l.enabled IS TRUE AND l.label::int > 0
	WHERE g.set_id = 999 AND g.deleted_at IS NULL
$q$) AS dim_rel_empty_key;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_seqscan = off;
SELECT pg_temp.same($q$
	SELECT count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN dim_a l ON l.id = f.dim_a_id AND l.enabled IS TRUE AND l.label <> (SELECT label FROM dim_a)
	WHERE g.set_id = 999 AND g.deleted_at IS NULL
$q$) AS dim_rel_empty_initplan_card;
SELECT pg_temp.same($q$
	SELECT count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN dim_a l ON l.id = f.dim_a_id AND l.enabled IS TRUE AND l.label <> 'l' || (SELECT nextval('wb_seq'))
	WHERE g.set_id = 999 AND g.deleted_at IS NULL
$q$) AS dim_rel_empty_initplan_seq;
SELECT nextval('wb_seq') = 11 AS dim_rel_empty_initplan_seq_untouched;
COMMIT;
SELECT pg_temp.same($q$
	SELECT count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN dim_a l ON l.id = f.dim_a_id AND l.enabled IS TRUE
	WHERE g.set_id = 2 AND g.deleted_at IS NULL
$q$) AS dim_rel_safe;
DO $$ BEGIN
	PERFORM count(*), sum(f.amount) FROM facts f JOIN members g ON g.entity_id = f.entity_id
	JOIN dim_a l ON l.id = f.dim_a_id AND l.enabled IS TRUE AND l.label::int > 0
	WHERE g.set_id = 2 AND g.deleted_at IS NULL;
	RAISE EXCEPTION 'expected invalid input syntax';
EXCEPTION WHEN invalid_text_representation THEN NULL;
END $$;

-- #4: Top-N with NULL dt on a newly inserted scope key (root == NULL)
INSERT INTO r1_members VALUES (999, 99, NULL);
INSERT INTO r1_facts VALUES (90001, 999, DATE '2026-05-01', 1.0), (90002, 999, DATE '2026-06-01', 2.0), (90003, 999, NULL, 3.0);
ANALYZE r1_members, r1_facts;
SELECT pg_temp.same($q$
	SELECT f.id, f.dt FROM r1_facts f JOIN r1_members m ON m.item_id = f.item_id
	WHERE m.grp_id = 99 AND m.removed_at IS NULL
	ORDER BY f.dt DESC NULLS LAST, f.id DESC LIMIT 10
$q$) AS topn_null_dt_new_key;

-- #5: extra equality join predicates between fact and scope relation must not be dropped (plain, with const, and expression EC)
SELECT pg_temp.same($q$
	SELECT f.* FROM r2_facts f JOIN r2_members m ON m.item_id = f.item_id AND m.tag = f.tag
	WHERE m.grp_id = 1 AND m.removed_at IS NULL ORDER BY f.dt DESC, f.id DESC LIMIT 5
$q$) AS extra_join_eq;
SELECT pg_temp.same($q$
	SELECT f.* FROM r2_facts f JOIN r2_members m ON m.item_id = f.item_id AND m.tag = f.tag AND m.tag = 1
	WHERE m.grp_id = 1 AND m.removed_at IS NULL ORDER BY f.dt DESC, f.id DESC LIMIT 5
$q$) AS extra_join_eq_const;
SELECT pg_temp.same($q$
	SELECT f.* FROM r2_facts f JOIN r2_members m ON m.item_id = f.item_id AND (m.tag + 0) = f.tag
	WHERE m.grp_id = 1 AND m.removed_at IS NULL ORDER BY f.dt DESC, f.id DESC LIMIT 5
$q$) AS extra_join_eq_expr;
SELECT pg_temp.same($q$
	SELECT count(*) FROM r2_facts f JOIN r2_members m ON m.item_id = f.item_id AND m.tag = f.tag
	WHERE m.grp_id = 1 AND m.removed_at IS NULL
$q$) AS extra_join_eq_agg;

-- #6: prepared plan + DROP INDEX on fetch_index and scope index triggers invalidation via relationOids
CREATE TABLE wb_inv_m (eid int NOT NULL, sid int NOT NULL, del timestamp) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX wb_inv_m_live ON wb_inv_m (sid, eid) WHERE del IS NULL;
CREATE INDEX wb_inv_m_j ON wb_inv_m USING sift_col (eid, sid) WITH (track_changes = 'ctid') WHERE del IS NULL;
INSERT INTO wb_inv_m SELECT e, 1, NULL FROM generate_series(1, 60) e;
CREATE TABLE wb_inv_f (id int NOT NULL, eid int NOT NULL, dt date NOT NULL, v float8, note text) WITH (autovacuum_enabled = false);
INSERT INTO wb_inv_f SELECT i, 1 + (i % 60), DATE '2025-01-01' + (i % 365), i * 0.1, 'n' || i FROM generate_series(1, 6000) i;
CREATE INDEX wb_inv_scope ON wb_inv_f USING sift_col (id, eid, dt, v) WITH (key_order = 'eid, dt', scope = 'sid: eid -> wb_inv_m(eid, sid)', track_changes = 'ctid');
CREATE UNIQUE INDEX wb_inv_fetch ON wb_inv_f (id);
ANALYZE wb_inv_m, wb_inv_f;
PREPARE wb_inv_q AS SELECT f.id, f.dt, f.note FROM wb_inv_f f JOIN wb_inv_m m ON m.eid = f.eid WHERE m.sid = 1 AND m.del IS NULL ORDER BY f.dt DESC, f.id DESC LIMIT 5;
EXECUTE wb_inv_q;
EXECUTE wb_inv_q;
EXECUTE wb_inv_q;
EXECUTE wb_inv_q;
EXECUTE wb_inv_q;
EXECUTE wb_inv_q;
-- after 6 executions, PG may use a generic plan; dropping fetch_index must invalidate it
DROP INDEX wb_inv_fetch;
EXECUTE wb_inv_q;
DEALLOCATE wb_inv_q;
PREPARE wb_inv_q2 AS SELECT f.id, f.dt FROM wb_inv_f f JOIN wb_inv_m m ON m.eid = f.eid WHERE m.sid = 1 AND m.del IS NULL ORDER BY f.dt DESC, f.id DESC LIMIT 5;
EXECUTE wb_inv_q2;
EXECUTE wb_inv_q2;
EXECUTE wb_inv_q2;
EXECUTE wb_inv_q2;
EXECUTE wb_inv_q2;
EXECUTE wb_inv_q2;
DROP INDEX wb_inv_scope;
EXECUTE wb_inv_q2;
DEALLOCATE wb_inv_q2;
DROP TABLE wb_inv_f, wb_inv_m;
DROP SEQUENCE wb_seq;

DROP TABLE r1_facts, r1_members, r2_facts, r2_members, facts, dim_a, dim_b, members;
