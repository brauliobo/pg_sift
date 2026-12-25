\set ON_ERROR_STOP on
\pset pager off

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET sift.progress_notices = off;

-- Table-wide rebuilds (REINDEX TABLE [CONCURRENTLY], VACUUM FULL, CLUSTER,
-- TRUNCATE) must leave derived indexes (sift_preagg, sift_scope, sift_proj)
-- ready, bound to the current base relfilenode, clean under sift.check(),
-- and matching heap aggregates (empty with live_rows = 0 after TRUNCATE).

CREATE TABLE mem1 (
    entity_id int NOT NULL,
    scope_id int NOT NULL,
    PRIMARY KEY (entity_id, scope_id)
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
    id bigserial PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO mem1 SELECT g, 100 + (g % 2) FROM generate_series(1, 10) g;
INSERT INTO facts (entity_id, ts, doc)
SELECT ((g - 1) % 10) + 1,
       DATE '2025-01-01' + ((g - 1) % 30),
       jsonb_build_object('m', jsonb_build_object('k1', ((g % 10) + 1)::float8))
FROM generate_series(1, 300) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.m.* float8');
CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
    WITH (base = facts_col, unnest = 'doc.m.*', measures = 'avg(value), count(distinct id)', granularity = granule)
    WHERE deleted_at IS NULL;
CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
    WITH (base = facts_col, pairs = 'mem1(entity_id, scope_id)', measures = 'doc.m.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;
CREATE INDEX proj_a ON facts USING sift_proj (ts, entity_id)
    INCLUDE (id) WITH (base = facts_col)
    WHERE deleted_at IS NULL;

CREATE FUNCTION assert_derived_ready(p_label text, p_expect_empty boolean DEFAULT false)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    v_bad int;
    v_warn int;
    v_err int;
    v_heap_cnt bigint;
    v_idx_cnt bigint;
BEGIN
    SELECT count(*) INTO v_bad
    FROM sift.status()
    WHERE table_name = 'facts'::regclass
      AND (state <> 'ready' OR dirty_rows <> 0 OR (p_expect_empty AND live_rows <> 0));
    IF v_bad <> 0 THEN
        RAISE EXCEPTION '%: % indexes not ready/clean', p_label, v_bad;
    END IF;

    SELECT count(*) INTO v_warn
    FROM sift.health()
    WHERE relation IN ('facts_col'::regclass, 'preagg_day'::regclass, 'scope_a'::regclass, 'proj_a'::regclass)
      AND check_name = 'derived_stale';
    IF v_warn <> 0 THEN
        RAISE EXCEPTION '%: % derived_stale health warnings', p_label, v_warn;
    END IF;

    SELECT count(*) INTO v_err
    FROM (VALUES ('facts_col'::regclass), ('preagg_day'::regclass), ('scope_a'::regclass), ('proj_a'::regclass)) r(rel),
         LATERAL sift.check(r.rel) c;
    IF v_err <> 0 THEN
        RAISE EXCEPTION '%: % sift.check errors', p_label, v_err;
    END IF;

    SELECT count(*) INTO v_heap_cnt FROM facts WHERE deleted_at IS NULL;
    SET LOCAL enable_seqscan = off;
    SELECT count(*) INTO v_idx_cnt FROM facts WHERE deleted_at IS NULL AND ts >= DATE '2025-01-01';
    RESET enable_seqscan;
    IF v_heap_cnt <> v_idx_cnt THEN
        RAISE EXCEPTION '%: heap parity mismatch (% vs %)', p_label, v_heap_cnt, v_idx_cnt;
    END IF;
END $$;

-- 1. REINDEX TABLE CONCURRENTLY (natural OID order).
REINDEX TABLE CONCURRENTLY facts;
SELECT assert_derived_ready('REINDEX TABLE CONCURRENTLY');

-- Assign facts_col a higher OID than existing derived indexes.
REINDEX INDEX CONCURRENTLY facts_col;
SELECT * FROM sift.maintain('preagg_day');
SELECT * FROM sift.maintain('scope_a');
SELECT * FROM sift.maintain('proj_a');

-- 2. REINDEX TABLE
REINDEX TABLE facts;
SELECT assert_derived_ready('REINDEX TABLE');

-- 3. VACUUM FULL
VACUUM FULL facts;
SELECT assert_derived_ready('VACUUM FULL');

-- 4. CLUSTER
CLUSTER facts USING facts_pkey;
SELECT assert_derived_ready('CLUSTER');

-- 5. TRUNCATE
TRUNCATE facts;
SELECT assert_derived_ready('TRUNCATE', true);

DROP TABLE facts, mem1;
DROP FUNCTION assert_derived_ready(text, boolean);
DROP EXTENSION pg_sift;
