\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE dsg_t(
    id        int PRIMARY KEY,
    entity_id int NOT NULL,
    ts        date NOT NULL,
    doc_m     jsonb NOT NULL,
    doc_items jsonb NOT NULL,
    touched   int NOT NULL DEFAULT 0
) WITH (autovacuum_enabled = false);

INSERT INTO dsg_t
SELECT g + 1,
       1 + g / 8192,
       date '2024-01-01' + (g % 10),
       jsonb_build_object('a', (g % 10)::float8, 'b', (g % 6)::float8),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 'p', 'val', (g % 9)::float8)
       )),
       0
FROM generate_series(0, 16383) g;

VACUUM (FREEZE, ANALYZE) dsg_t;

CREATE INDEX dsg_fc ON dsg_t USING sift_col(id, entity_id, ts, doc_m, doc_items, touched)
    WITH (key_order = 'entity_id, ts',
          paths = 'doc_m.* float8, doc_items.items[]{tag astext, val float8}',
          preagg = 'basic');
SELECT sift.merge('dsg_fc', true);

CREATE INDEX dsg_fm ON dsg_t USING sift_preagg(entity_id, ts)
    WITH (base = dsg_fc, unnest = 'doc_m.*',
          measures = 'avg(value), count(distinct id), per_fact',
          granularity = 'granule');

CREATE INDEX dsg_fl ON dsg_t USING sift_preagg(entity_id, ts)
    WITH (base = dsg_fc, unnest = 'doc_items.items',
          measures = 'avg(val), count(val), per_fact', element_enum = 'tag',
          granularity = 'granule');

-- 1. Map leaf update (doc_m.*): unrelated dsg_fl decodes 0 granules, dsg_fm has parity.
SELECT status FROM sift.maintain('dsg_fc');
SELECT status FROM sift.maintain('dsg_fm');
SELECT status FROM sift.maintain('dsg_fl');

UPDATE dsg_t SET doc_m = jsonb_set(doc_m, '{a}', '7.5') WHERE id IN (2, 8194);
SELECT status FROM sift.maintain('dsg_fc');
SELECT sift.stats_reset();
SELECT status FROM sift.maintain('dsg_fl');
DO $$
DECLARE
    gdec bigint;
    fast_v float8;
    exp_v float8;
BEGIN
    SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0)::bigint
      INTO gdec
      FROM sift.resource_usage() WHERE source = 'last' AND scope = 'aggregate';
    IF gdec <> 0 THEN
        RAISE EXCEPTION 'map update forced unrelated dsg_fl to decode % granules', gdec;
    END IF;
    PERFORM sift.maintain('dsg_fm');
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SELECT (doc_m->>'a')::float8 INTO fast_v FROM dsg_t WHERE id = 2;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    SELECT (doc_m->>'a')::float8 INTO exp_v FROM dsg_t WHERE id = 2;
    IF fast_v IS DISTINCT FROM exp_v OR exp_v <> 7.5 THEN
        RAISE EXCEPTION 'map update parity mismatch: fast=% exp=%', fast_v, exp_v;
    END IF;
    RAISE NOTICE 'map_update: unrelated_decoded=% parity ok', gdec;
END $$;

-- 2. List element update (doc_items.items[]): unrelated dsg_fm decodes 0 granules, parity ok.
UPDATE dsg_t SET doc_items = jsonb_set(doc_items, '{items,0,val}', '42.0') WHERE id IN (3, 8195);
SELECT status FROM sift.maintain('dsg_fc');
SELECT sift.stats_reset();
SELECT status FROM sift.maintain('dsg_fm');
DO $$
DECLARE
    gdec bigint;
    fast_v float8;
    exp_v float8;
BEGIN
    SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0)::bigint
      INTO gdec
      FROM sift.resource_usage() WHERE source = 'last' AND scope = 'aggregate';
    IF gdec <> 0 THEN
        RAISE EXCEPTION 'list element update forced unrelated dsg_fm to decode % granules', gdec;
    END IF;
    PERFORM sift.maintain('dsg_fl');
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SELECT (doc_items->'items'->0->>'val')::float8 INTO fast_v FROM dsg_t WHERE id = 3;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    SELECT (doc_items->'items'->0->>'val')::float8 INTO exp_v FROM dsg_t WHERE id = 3;
    IF fast_v IS DISTINCT FROM exp_v OR exp_v <> 42.0 THEN
        RAISE EXCEPTION 'list element update parity mismatch: fast=% exp=%', fast_v, exp_v;
    END IF;
    RAISE NOTICE 'list_elem_update: unrelated_decoded=% parity ok', gdec;
END $$;

-- 3. List length change (append element to doc_items.items): unrelated dsg_fm decodes 0 granules, parity ok.
UPDATE dsg_t
   SET doc_items = jsonb_set(
       doc_items,
       '{items}',
       (doc_items->'items') || jsonb_build_array(jsonb_build_object('tag', 'q', 'val', 9.0))
   )
 WHERE id IN (4, 8196);
SELECT status FROM sift.maintain('dsg_fc');
SELECT sift.stats_reset();
SELECT status FROM sift.maintain('dsg_fm');
DO $$
DECLARE
    gdec bigint;
    fast_len int;
    exp_len int;
BEGIN
    SELECT coalesce(sum(total) FILTER (WHERE resource_id = 'granules.decoded'), 0)::bigint
      INTO gdec
      FROM sift.resource_usage() WHERE source = 'last' AND scope = 'aggregate';
    IF gdec <> 0 THEN
        RAISE EXCEPTION 'list length change forced unrelated dsg_fm to decode % granules', gdec;
    END IF;
    PERFORM sift.maintain('dsg_fl');
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SELECT jsonb_array_length(doc_items->'items') INTO fast_len FROM dsg_t WHERE id = 4;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    SELECT jsonb_array_length(doc_items->'items') INTO exp_len FROM dsg_t WHERE id = 4;
    IF fast_len IS DISTINCT FROM exp_len OR exp_len <> 2 THEN
        RAISE EXCEPTION 'list length change parity mismatch: fast=% exp=%', fast_len, exp_len;
    END IF;
    RAISE NOTICE 'list_len_change: unrelated_decoded=% parity ok', gdec;
END $$;

-- 4. Oversized map replacement falls back cleanly to DV+L0 with exact parity.
UPDATE dsg_t
   SET doc_m = doc_m || jsonb_build_object('big', repeat('x', 5000))
 WHERE id = 5;
SELECT status FROM sift.maintain('dsg_fc');
DO $$
DECLARE
    fast_len int;
    exp_len int;
BEGIN
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SELECT length(doc_m->>'big') INTO fast_len FROM dsg_t WHERE id = 5;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    SELECT length(doc_m->>'big') INTO exp_len FROM dsg_t WHERE id = 5;
    IF fast_len IS DISTINCT FROM exp_len OR exp_len <> 5000 THEN
        RAISE EXCEPTION 'oversized map update parity mismatch: fast=% exp=%', fast_len, exp_len;
    END IF;
    RAISE NOTICE 'oversized_fallback: parity ok';
END $$;

-- 5. Exception payloads (22003 / 22P02) and NULL<->non-null map transitions, before and after VACUUM.
CREATE TABLE dsg_null(
    id     int PRIMARY KEY,
    set_id int NOT NULL,
    doc    jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO dsg_null
SELECT i, i % 2,
       CASE WHEN i = 3 THEN NULL ELSE jsonb_build_object('value_num', i % 5) END
FROM generate_series(1, 80) i;
VACUUM (FREEZE, ANALYZE) dsg_null;
CREATE INDEX dsg_null_fc ON dsg_null USING sift_col(id, set_id, doc)
    WITH (key_order = 'set_id', paths = 'doc.* float8');
SELECT sift.merge('dsg_null_fc', true);

SET enable_seqscan = off;

-- 22003 before and after VACUUM
UPDATE dsg_null SET doc = '{"value_num":1e300}' WHERE id = 1;
\set ON_ERROR_STOP off
\set VERBOSITY sqlstate
SELECT avg((doc->>'value_num')::float8) FROM dsg_null WHERE set_id = 1;
VACUUM (ANALYZE) dsg_null;
SELECT avg((doc->>'value_num')::float8) FROM dsg_null WHERE set_id = 1;
\set VERBOSITY default
\set ON_ERROR_STOP on
SELECT avg((doc->>'value_num')::float8) FROM dsg_null WHERE id = 1;

-- 22P02 before and after VACUUM
UPDATE dsg_null SET doc = '{"value_num":"invalid"}' WHERE id = 1;
\set ON_ERROR_STOP off
\set VERBOSITY sqlstate
SELECT avg((doc->>'value_num')::float8) FROM dsg_null WHERE set_id = 1;
VACUUM (ANALYZE) dsg_null;
SELECT avg((doc->>'value_num')::float8) FROM dsg_null WHERE set_id = 1;
\set VERBOSITY default
\set ON_ERROR_STOP on

-- NULL -> non-null map before and after VACUUM
UPDATE dsg_null SET doc = '{"value_num":9}' WHERE id = 3;
SELECT avg((doc->>'value_num')::float8) FROM dsg_null WHERE id = 3;
VACUUM (ANALYZE) dsg_null;
SELECT avg((doc->>'value_num')::float8) FROM dsg_null WHERE id = 3;

-- non-null -> NULL map before and after VACUUM
UPDATE dsg_null SET doc = NULL WHERE id = 3;
SELECT count((doc->>'value_num')::float8) FROM dsg_null WHERE id = 3;
VACUUM (ANALYZE) dsg_null;
SELECT count((doc->>'value_num')::float8) FROM dsg_null WHERE id = 3;

RESET enable_seqscan;
DROP TABLE dsg_null CASCADE;
DROP TABLE dsg_t CASCADE;
DROP EXTENSION pg_sift;
