-- Warm buffer drop & MVCC parity for dirty scope summaries and Top-K rings
-- with 15% dirty UPDATE/DELETE + 4 unmerged L0 slabs (DV & L0 slab mini-delta caches).
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id  int NOT NULL,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_groups_active ON entity_groups (entity_id, group_id) WHERE deleted_at IS NULL;

INSERT INTO entity_groups VALUES (1, 1, NULL);
INSERT INTO entity_groups SELECT e, 2, NULL FROM generate_series(2, 13) e;
INSERT INTO entity_groups SELECT e, 3, NULL FROM generate_series(14, 93) e;
INSERT INTO entity_groups SELECT e, 4, NULL FROM generate_series(94, 240) e;
INSERT INTO entity_groups SELECT e, 5 + (e % 4), NULL FROM generate_series(241, 300) e;

CREATE TABLE facts (
	id         bigint PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	updated_at timestamptz NOT NULL,
	amount     numeric(12,2) NOT NULL,
	score      float8 NOT NULL,
	qty        int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE unrelated_tick (id int PRIMARY KEY) WITH (autovacuum_enabled = false);

-- 24,000 base rows across 2024..2025
INSERT INTO facts
SELECT i,
       1 + ((i * 7919) % 300),
       DATE '2024-01-01' + ((i % 700) || ' days')::interval,
       CASE WHEN (i % 50) = 7 THEN TIMESTAMPTZ '2025-11-01 00:00:00+00' ELSE NULL END,
       TIMESTAMPTZ '2024-01-01 00:00:00+00' + (i * INTERVAL '60 seconds'),
       (((i * 104729) % 100000) / 100.0)::numeric(12,2),
       (((i * 31) % 1000) / 10.0)::float8,
       1 + (i % 20)
FROM generate_series(1::bigint, 24000::bigint) i;

VACUUM (FREEZE, ANALYZE) facts, entity_groups;

CREATE INDEX facts_col ON facts USING sift_col (
	id, entity_id, event_date, deleted_at, updated_at, amount, score, qty
) WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);

-- 15% dirty DML (10% UPDATE + 5% DELETE) + 4 unmerged L0 slabs
UPDATE facts SET amount = amount + 1.25, score = score + 0.5 WHERE id <= 24000 AND id % 10 = 0;
DELETE FROM facts WHERE id <= 24000 AND id % 20 = 3;

INSERT INTO facts
SELECT 24000 + i, 1, DATE '2026-01-01' + (i % 25), NULL,
       TIMESTAMPTZ '2026-01-01 00:00:00+00' + (i * INTERVAL '60 seconds'),
       12.50, 5.0, 2
FROM generate_series(1, 400) i;
INSERT INTO facts
SELECT 24400 + i, 50, DATE '2026-01-01' + (i % 25), NULL,
       TIMESTAMPTZ '2026-01-01 00:00:00+00' + (i * INTERVAL '60 seconds'),
       15.00, 6.0, 3
FROM generate_series(1, 400) i;
INSERT INTO facts
SELECT 24800 + i, 150, DATE '2026-01-01' + (i % 25), NULL,
       TIMESTAMPTZ '2026-01-01 00:00:00+00' + (i * INTERVAL '60 seconds'),
       17.50, 7.0, 4
FROM generate_series(1, 400) i;
INSERT INTO facts
SELECT 25200 + i, 260, DATE '2026-01-01' + (i % 25), NULL,
       TIMESTAMPTZ '2026-01-01 00:00:00+00' + (i * INTERVAL '60 seconds'),
       20.00, 8.0, 5
FROM generate_series(1, 400) i;

ANALYZE facts;

CREATE FUNCTION exec_buffers(q text, OUT bufs bigint, OUT src text) LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
	bufs := coalesce((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
	      + coalesce((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
	src := coalesce(
		j->0->'Plan'->>'Scope Source',
		j->0->'Plan'->'Plans'->0->>'Scope Source',
		'none'
	);
END $$;

CREATE FUNCTION parity_ok(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(r)), ''[]'') FROM (%s) r', q) INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(r)), ''[]'') FROM (%s) r', q) INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	IF a IS DISTINCT FROM b THEN
		RAISE NOTICE 'PARITY MISMATCH: on=% off=%', a, b;
		RETURN false;
	END IF;
	RETURN true;
END $$;

-- 1. Cold vs warm buffers + parity for whole summary, monthly window, group-by, min/max, and Top-K on updated_at
DO $$
DECLARE
	q_whole  text := 'SELECT count(*) AS n, sum(f.amount) AS s_amt, round(avg(f.score)::numeric, 4) AS a_sc, min(f.qty) AS mn_q, max(f.qty) AS mx_q FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 1 AND eg.deleted_at IS NULL';
	q_month  text := 'SELECT count(*) AS n, sum(f.amount) AS s_amt, min(f.score) AS mn_sc, max(f.score) AS mx_sc FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 2 AND eg.deleted_at IS NULL AND f.event_date >= DATE ''2024-06-01'' AND f.event_date < DATE ''2024-07-01''';
	q_gb     text := 'SELECT eg.group_id, count(*) AS n, sum(f.amount) AS s_amt, round(avg(f.score)::numeric, 4) AS a_sc FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.deleted_at IS NULL GROUP BY eg.group_id ORDER BY eg.group_id';
	q_topk   text := 'SELECT f.id, f.entity_id, f.updated_at, f.amount FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 3 AND eg.deleted_at IS NULL ORDER BY f.updated_at DESC LIMIT 20';
	c_gb bigint; w_gb bigint; s_gb text;
	w_whole bigint; s_whole text;
	w_month bigint; s_month text;
	w_topk bigint; s_topk text;
BEGIN
	-- Group-by touches all partitions cold, then warm must drop sharply (no L0 heap refetch or dirty DV re-decode)
	SELECT bufs, src INTO c_gb, s_gb FROM exec_buffers(q_gb);
	SELECT bufs, src INTO w_gb, s_gb FROM exec_buffers(q_gb);
	SELECT bufs, src INTO w_whole, s_whole FROM exec_buffers(q_whole);
	SELECT bufs, src INTO w_month, s_month FROM exec_buffers(q_month);
	SELECT bufs, src INTO w_topk, s_topk FROM exec_buffers(q_topk);

	IF s_gb <> 'Stored summary' OR s_whole <> 'Stored summary' OR s_month <> 'Stored summary' THEN
		RAISE EXCEPTION 'expected Stored summary: gb=% whole=% month=%', s_gb, s_whole, s_month;
	END IF;
	IF s_topk <> 'Stored Top-N' THEN
		RAISE EXCEPTION 'expected Stored Top-N for updated_at ring, got % (bufs=%)', s_topk, w_topk;
	END IF;
	IF w_gb > greatest(c_gb / 4, 40) THEN
		RAISE EXCEPTION 'warm group_by buffers did not drop sharply: cold=% warm=%', c_gb, w_gb;
	END IF;
	IF w_whole > 50 OR w_month > 50 THEN
		RAISE EXCEPTION 'warm point/month buffers too high: whole=% month=%', w_whole, w_month;
	END IF;
	IF w_topk > 60 THEN
		RAISE EXCEPTION 'warm topk buffers too high: topk=%', w_topk;
	END IF;
	IF NOT (parity_ok(q_whole) AND parity_ok(q_month) AND parity_ok(q_gb) AND parity_ok(q_topk)) THEN
		RAISE EXCEPTION 'initial parity mismatch';
	END IF;
END $$;
SELECT 'phase1_ok' AS phase1;

-- 2. Advancing snapshot via unrelated table DML: settled DV & slab caches stay warm!
INSERT INTO unrelated_tick VALUES (1);
DO $$
DECLARE
	q_gb   text := 'SELECT eg.group_id, count(*) AS n, sum(f.amount) AS s_amt, round(avg(f.score)::numeric, 4) AS a_sc FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.deleted_at IS NULL GROUP BY eg.group_id ORDER BY eg.group_id';
	q_topk text := 'SELECT f.id, f.entity_id, f.updated_at, f.amount FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 3 AND eg.deleted_at IS NULL ORDER BY f.updated_at DESC LIMIT 20';
	w_gb bigint; s_gb text;
	w_topk bigint; s_topk text;
BEGIN
	SELECT bufs, src INTO w_gb, s_gb FROM exec_buffers(q_gb);
	SELECT bufs, src INTO w_topk, s_topk FROM exec_buffers(q_topk);
	IF s_gb <> 'Stored summary' OR w_gb > 50 THEN
		RAISE EXCEPTION 'settled cache missed after unrelated xid advance: src=% bufs=%', s_gb, w_gb;
	END IF;
	IF s_topk <> 'Stored Top-N' OR w_topk > 60 THEN
		RAISE EXCEPTION 'topk missed after unrelated xid advance: src=% bufs=%', s_topk, w_topk;
	END IF;
	IF NOT (parity_ok(q_gb) AND parity_ok(q_topk)) THEN
		RAISE EXCEPTION 'post-tick parity mismatch';
	END IF;
END $$;
SELECT 'phase2_ok' AS phase2;

-- 3. Rolled-back DML must not poison cached mini-deltas
BEGIN;
INSERT INTO facts VALUES (990001, 50, DATE '2026-02-01', NULL, TIMESTAMPTZ '2027-01-01 00:00:00+00', 9999.00, 999.0, 99);
DELETE FROM facts WHERE id = 24401;
UPDATE facts SET amount = 8888.00 WHERE id = 24001;
ROLLBACK;

SELECT
	parity_ok('SELECT count(*) AS n, sum(f.amount) AS s_amt, round(avg(f.score)::numeric, 4) AS a_sc FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 1 AND eg.deleted_at IS NULL') AS p_rb_g1,
	parity_ok('SELECT eg.group_id, count(*) AS n, sum(f.amount) AS s_amt, round(avg(f.score)::numeric, 4) AS a_sc FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.deleted_at IS NULL GROUP BY eg.group_id ORDER BY eg.group_id') AS p_rb_gb,
	parity_ok('SELECT f.id, f.entity_id, f.updated_at, f.amount FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 3 AND eg.deleted_at IS NULL ORDER BY f.updated_at DESC LIMIT 20') AS p_rb_topk;

-- 4. Subsequent committed DML (base-part DELETE/UPDATE + L0-slab DELETE/UPDATE + newest Top-K INSERT)
INSERT INTO facts VALUES (990002, 50, DATE '2026-02-02', NULL, TIMESTAMPTZ '2027-06-01 00:00:00+00', 777.75, 88.5, 19);
DELETE FROM facts WHERE id IN (24402, 24002);
UPDATE facts SET amount = amount + 50.00, score = score + 10.0 WHERE id IN (24403, 50);

SELECT
	parity_ok('SELECT count(*) AS n, sum(f.amount) AS s_amt, round(avg(f.score)::numeric, 4) AS a_sc, min(f.qty) AS mn_q, max(f.qty) AS mx_q FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 1 AND eg.deleted_at IS NULL') AS p_dml_g1,
	parity_ok('SELECT count(*) AS n, sum(f.amount) AS s_amt, min(f.score) AS mn_sc, max(f.score) AS mx_sc FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 2 AND eg.deleted_at IS NULL AND f.event_date >= DATE ''2024-06-01'' AND f.event_date < DATE ''2024-07-01''') AS p_dml_g2,
	parity_ok('SELECT eg.group_id, count(*) AS n, sum(f.amount) AS s_amt, round(avg(f.score)::numeric, 4) AS a_sc FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.deleted_at IS NULL GROUP BY eg.group_id ORDER BY eg.group_id') AS p_dml_gb,
	parity_ok('SELECT f.id, f.entity_id, f.updated_at, f.amount FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 3 AND eg.deleted_at IS NULL ORDER BY f.updated_at DESC LIMIT 20') AS p_dml_topk;

-- 5. Float edge cases: NaN, Infinity, and near-cancellation after dirty delete
CREATE TABLE flt_facts (
	id bigint PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	score float8 NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO flt_facts VALUES
	(1, 1, DATE '2025-01-01', 1e12),
	(2, 1, DATE '2025-01-02', 1.5),
	(3, 2, DATE '2025-01-01', 'NaN'::float8),
	(4, 2, DATE '2025-01-02', 10.0),
	(5, 3, DATE '2025-01-01', 'Infinity'::float8),
	(6, 3, DATE '2025-01-02', 5.0);
CREATE INDEX flt_col ON flt_facts USING sift_col (id, entity_id, event_date, score)
	WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
DELETE FROM flt_facts WHERE id IN (1, 3, 5);
SELECT
	parity_ok('SELECT count(*) AS n, sum(f.score) AS s_sc FROM flt_facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 1 AND eg.deleted_at IS NULL') AS p_flt_cancel,
	parity_ok('SELECT count(*) AS n, sum(f.score) AS s_sc FROM flt_facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 2 AND eg.deleted_at IS NULL') AS p_flt_nan_inf;

DROP FUNCTION parity_ok(text), exec_buffers(text);
DROP TABLE flt_facts, facts, entity_groups, unrelated_tick;
DROP EXTENSION pg_sift;
