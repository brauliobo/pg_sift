-- Ordered scan and pin_win replay over multiple overlapping granule-0 parts with column deltas:
-- proves one overlay build per cursor, zero buffer rows, by-reference LIMIT across window 64,
-- reverse scans, mark/restore, rescan, exception-before-pruning, point-slot non-reuse, pin_win
-- replay, and both patch orders across unequal-length granule-0 parts.
\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE events (
    id int PRIMARY KEY,
    k int4 NOT NULL,
    v int NOT NULL,
    a int NOT NULL,
    b int NOT NULL,
    c int NOT NULL,
    doc jsonb NOT NULL,
    label text NOT NULL,
    body text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE TABLE events_h (LIKE events);

-- Part 0: 120 rows (even k), granule 0 only.
INSERT INTO events
SELECT i, i * 2, i, i, i, i,
       jsonb_build_object('tag', 'p0', 'n', i),
       'lbl_p0_' || i, repeat('x', 50)
FROM generate_series(1, 120) i;
CREATE INDEX events_col ON events USING sift_col (k sift.col_int4_ops)
    INCLUDE (v, a, b, c, doc, label)
    WITH (key_order = 'k', track_changes = 'ctid', paths = 'doc.tag text, doc.n int', return_columns = 'label');
VACUUM (FREEZE, ANALYZE) events;

-- Part 1: 400 rows (odd k), granule 0 only, overlapping Part 0 in the same partition.
INSERT INTO events
SELECT 1000 + i, i * 2 - 1, 1000 + i, i, i, i,
       jsonb_build_object('tag', 'p1', 'n', i),
       'lbl_p1_' || i, repeat('y', 50)
FROM generate_series(1, 400) i;
VACUUM (ANALYZE) events;

-- Patch only Part 1 (larger part), including ordinals < 120 and > 120, with non-HOT moves.
UPDATE events SET label = 'patched_' || id, body = repeat('w', 2000)
WHERE id IN (1001, 1002, 1010, 1050, 1150, 1250, 1350, 1399);
UPDATE events SET doc = jsonb_set(doc, '{tag}', '"patched"'), body = repeat('z', 2000)
WHERE id IN (1003, 1004, 1200, 1300);
VACUUM events;
INSERT INTO events_h SELECT * FROM events;

-- Confirm two granule-0 immutable parts and zero buffer rows (all updates live in col_delta).
SELECT 'parts_p1',
       count(*) FILTER (WHERE kind <> 'buffer') = 2,
       count(*) FILTER (WHERE kind = 'buffer') = 0,
       bool_and(granules = 1) FILTER (WHERE kind <> 'buffer')
FROM sift.parts('events_col');

CREATE FUNCTION check_ordered_parity(tag text, q_idx text, q_heap text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    extra_cnt int;
    miss_cnt int;
    ord_diff int;
BEGIN
    EXECUTE format('CREATE TEMP TABLE _res_i ON COMMIT DROP AS %s', q_idx);
    EXECUTE format('CREATE TEMP TABLE _res_h ON COMMIT DROP AS %s', q_heap);
    EXECUTE 'SELECT count(*) FROM (TABLE _res_i EXCEPT ALL TABLE _res_h) t' INTO extra_cnt;
    EXECUTE 'SELECT count(*) FROM (TABLE _res_h EXCEPT ALL TABLE _res_i) t' INTO miss_cnt;
    EXECUTE 'SELECT count(*) FROM (
        SELECT row_number() OVER () AS rn, t::text AS r FROM _res_i t
    ) a FULL JOIN (
        SELECT row_number() OVER () AS rn, t::text AS r FROM _res_h t
    ) b USING (rn) WHERE a.r IS DISTINCT FROM b.r' INTO ord_diff;
    DROP TABLE _res_i, _res_h;
    RETURN format('%s: extra=%s missing=%s order_diff=%s', tag, extra_cnt, miss_cnt, ord_diff);
END $$;

CREATE FUNCTION check_ios_plan(tag text, q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    has_sort boolean;
    node_type text;
    hf int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    p := j->0->'Plan';
    has_sort := (p::text LIKE '%"Node Type": "Sort"%');
    WHILE p->>'Node Type' = 'Limit' LOOP
        p := p->'Plans'->0;
    END LOOP;
    node_type := p->>'Node Type';
    hf := COALESCE((p->>'Heap Fetches')::int, -1);
    RETURN format('%s: node=%s sort=%s heap_fetches=%s', tag, node_type, has_sort, hf);
END $$;

SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_sort = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = on;
SET sift.enable_agg = off;

-- Verify plan shape: true Index Only Scan, no Sort, 0 Heap Fetches.
SELECT check_ios_plan('ios_full', 'SELECT k, label FROM events ORDER BY k');
SELECT check_ios_plan('ios_lim80', 'SELECT k, label FROM events ORDER BY k LIMIT 80');
SELECT check_ios_plan('ios_desc80', 'SELECT k, label FROM events ORDER BY k DESC LIMIT 80');

-- Count overlay builds (patch_open.visits) across one ordered scan of the 2 parts.
-- Must be 1 build per cursor (2 total for 2 parts), not 2 per cursor (4 total).
SELECT backend_visits AS opens_before FROM sift._test_phases()
WHERE phase_id = 'col.preagg.overlay' AND resource_id = 'patch_open.visits' AND unit = 'count' \gset
SELECT count(*) FROM (SELECT k, label FROM events ORDER BY k LIMIT 80) t;
SELECT 'one_build_per_cursor', backend_visits - :opens_before AS delta,
       (backend_visits - :opens_before) = 2 AS exact_one_per_cursor
FROM sift._test_phases()
WHERE phase_id = 'col.preagg.overlay' AND resource_id = 'patch_open.visits' AND unit = 'count';

-- Parity across full scan, LIMIT < 64, LIMIT > 64, LIMIT 200, and reverse scans.
BEGIN;
SELECT check_ordered_parity('full_asc',
    'SELECT k, label FROM events ORDER BY k',
    'SELECT k, label FROM events_h ORDER BY k');
SELECT check_ordered_parity('lim40',
    'SELECT k, label FROM events ORDER BY k LIMIT 40',
    'SELECT k, label FROM events_h ORDER BY k LIMIT 40');
SELECT check_ordered_parity('lim80',
    'SELECT k, label FROM events ORDER BY k LIMIT 80',
    'SELECT k, label FROM events_h ORDER BY k LIMIT 80');
SELECT check_ordered_parity('lim200',
    'SELECT k, label FROM events ORDER BY k LIMIT 200',
    'SELECT k, label FROM events_h ORDER BY k LIMIT 200');
SELECT check_ordered_parity('desc80',
    'SELECT k, label FROM events ORDER BY k DESC LIMIT 80',
    'SELECT k, label FROM events_h ORDER BY k DESC LIMIT 80');
SELECT check_ordered_parity('desc_full',
    'SELECT k, label FROM events ORDER BY k DESC',
    'SELECT k, label FROM events_h ORDER BY k DESC');
COMMIT;

-- Mark/restore via Merge Join with duplicate join keys.
CREATE TEMP TABLE mkeys (k int4 NOT NULL);
INSERT INTO mkeys VALUES (1), (1), (2), (3), (19), (19), (99), (100), (299), (499), (699), (797), (797);
SET enable_hashjoin = off;
SET enable_nestloop = off;
SET enable_mergejoin = on;
BEGIN;
SELECT check_ordered_parity('merge_mark_restore',
    'SELECT m.k, e.label FROM (SELECT k FROM mkeys ORDER BY k) m JOIN events e ON e.k = m.k ORDER BY m.k, e.label',
    'SELECT m.k, e.label FROM (SELECT k FROM mkeys ORDER BY k) m JOIN events_h e ON e.k = m.k ORDER BY m.k, e.label');
COMMIT;

-- Rescan via Nested Loop inner scan over patched and unpatched keys.
SET enable_mergejoin = off;
SET enable_nestloop = on;
BEGIN;
SELECT check_ordered_parity('nestloop_rescan',
    'SELECT m.k, e.label FROM mkeys m JOIN events e ON e.k = m.k ORDER BY m.k, e.label',
    'SELECT m.k, e.label FROM mkeys m JOIN events_h e ON e.k = m.k ORDER BY m.k, e.label');
COMMIT;
DROP TABLE mkeys;

-- Scroll cursor forward and backward across window boundaries.
BEGIN;
DECLARE sc SCROLL CURSOR FOR SELECT k, label FROM events ORDER BY k;
FETCH ABSOLUTE 70 FROM sc;
FETCH PRIOR FROM sc;
FETCH FORWARD 3 FROM sc;
FETCH BACKWARD 2 FROM sc;
CLOSE sc;
COMMIT;

-- Exception-before-pruning: patched JSONB path value must not be pruned by stored zone/dict.
SET enable_indexscan = on;
SET enable_indexonlyscan = off;
BEGIN;
SELECT check_ordered_parity('exc_patched_tag',
    'SELECT id, k, doc->>''tag'' AS tag, label FROM events WHERE doc->>''tag'' = ''patched'' ORDER BY k',
    'SELECT id, k, doc->>''tag'' AS tag, label FROM events_h WHERE doc->>''tag'' = ''patched'' ORDER BY k');
SELECT check_ordered_parity('exc_p1_tag',
    'SELECT id, k, doc->>''tag'' AS tag, label FROM events WHERE doc->>''tag'' = ''p1'' ORDER BY k',
    'SELECT id, k, doc->>''tag'' AS tag, label FROM events_h WHERE doc->>''tag'' = ''p1'' ORDER BY k');
COMMIT;

-- Point slot non-reuse: point lookup on a single patched row must not poison a subsequent full scan.
BEGIN;
SELECT check_ordered_parity('point_slot_single',
    'SELECT id, k, label FROM events WHERE k = 1',
    'SELECT id, k, label FROM events_h WHERE k = 1');
SELECT check_ordered_parity('point_slot_then_full',
    'SELECT id, k, label FROM events WHERE doc->>''tag'' = ''patched'' ORDER BY id',
    'SELECT id, k, label FROM events_h WHERE doc->>''tag'' = ''patched'' ORDER BY id');
COMMIT;

-- pin_win replay: Sift Aggregate over unpatched Part 0 + patched Part 1.
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_sort;
SET enable_seqscan = off;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SELECT 'pin_win_agg',
       (SELECT count(*) || '|' || sum(v) || '|' || count(*) FILTER (WHERE doc->>'tag' = 'patched') FROM events)
       =
       (SELECT count(*) || '|' || sum(v) || '|' || count(*) FILTER (WHERE doc->>'tag' = 'patched') FROM events_h);

-- Reverse patch order: Part 0 (400 rows, patched) + Part 1 (120 rows, unpatched).
RESET ALL;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE orders (
    id int PRIMARY KEY,
    k int4 NOT NULL,
    v int NOT NULL,
    doc jsonb NOT NULL,
    label text NOT NULL,
    body text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE TABLE orders_h (LIKE orders);

INSERT INTO orders
SELECT i, i * 2 - 1, i,
       jsonb_build_object('tag', 'p0', 'n', i),
       'lbl_p0_' || i, repeat('x', 50)
FROM generate_series(1, 400) i;
CREATE INDEX orders_col ON orders USING sift_col (k sift.col_int4_ops)
    INCLUDE (v, doc, label)
    WITH (key_order = 'k', track_changes = 'ctid', paths = 'doc.tag text, doc.n int', return_columns = 'label');
VACUUM (FREEZE, ANALYZE) orders;

INSERT INTO orders
SELECT 1000 + i, i * 2, 1000 + i,
       jsonb_build_object('tag', 'p1', 'n', i),
       'lbl_p1_' || i, repeat('y', 50)
FROM generate_series(1, 120) i;
VACUUM (ANALYZE) orders;

-- Patch only Part 0 (larger part), leaving Part 1 unpatched.
UPDATE orders SET label = 'patched_' || id, body = repeat('w', 2000)
WHERE id IN (1, 2, 10, 50, 150, 250, 350, 399);
UPDATE orders SET doc = jsonb_set(doc, '{tag}', '"patched"'), body = repeat('z', 2000)
WHERE id IN (3, 4, 200, 300);
VACUUM orders;
INSERT INTO orders_h SELECT * FROM orders;

SELECT 'parts_p0',
       count(*) FILTER (WHERE kind <> 'buffer') = 2,
       count(*) FILTER (WHERE kind = 'buffer') = 0,
       bool_and(granules = 1) FILTER (WHERE kind <> 'buffer')
FROM sift.parts('orders_col');

SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_sort = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = on;
SET sift.enable_agg = off;

BEGIN;
SELECT check_ordered_parity('rev_full_asc',
    'SELECT k, label FROM orders ORDER BY k',
    'SELECT k, label FROM orders_h ORDER BY k');
SELECT check_ordered_parity('rev_lim80',
    'SELECT k, label FROM orders ORDER BY k LIMIT 80',
    'SELECT k, label FROM orders_h ORDER BY k LIMIT 80');
SELECT check_ordered_parity('rev_desc80',
    'SELECT k, label FROM orders ORDER BY k DESC LIMIT 80',
    'SELECT k, label FROM orders_h ORDER BY k DESC LIMIT 80');
COMMIT;

SET enable_indexscan = on;
SET enable_indexonlyscan = off;
BEGIN;
SELECT check_ordered_parity('rev_exc_patched_tag',
    'SELECT id, k, doc->>''tag'' AS tag, label FROM orders WHERE doc->>''tag'' = ''patched'' ORDER BY k',
    'SELECT id, k, doc->>''tag'' AS tag, label FROM orders_h WHERE doc->>''tag'' = ''patched'' ORDER BY k');
COMMIT;

DROP FUNCTION check_ordered_parity(text, text, text);
DROP FUNCTION check_ios_plan(text, text);
DROP TABLE events, events_h, orders, orders_h;
DROP EXTENSION pg_sift_test, pg_sift;
