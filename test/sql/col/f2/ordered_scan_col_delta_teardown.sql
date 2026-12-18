-- Ordered F2 index-only scan with pass-by-reference return_columns and col_delta patches:
-- exercises ord_stream teardown (mat_cx vs pcx reset/delete order) across full scan,
-- early LIMIT teardown, reverse scan, nested-loop rescan, and scroll cursor close.
\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE items (
    id int PRIMARY KEY,
    k int4 NOT NULL,
    v int NOT NULL,
    label text NOT NULL,
    body text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE TABLE items_h (LIKE items);

-- Part 0: 80 rows (even k), granule 0 only; wide high-entropy label ensures mat_cx allocates
-- beyond its 8 KB keeper block so ord_release resetting a deleted mat_cx hits double-free.
INSERT INTO items
SELECT i, i * 2, i, md5('p0_' || i) || '_' || md5('q0_' || i) || '_' || i, repeat('x', 50)
FROM generate_series(1, 80) i;
CREATE INDEX items_col ON items USING sift_col (k sift.col_int4_ops)
    INCLUDE (v, label)
    WITH (key_order = 'k', track_changes = 'ctid', return_columns = 'label');
VACUUM (FREEZE, ANALYZE) items;

-- Part 1: 200 rows (odd k), granule 0 only, overlapping Part 0.
INSERT INTO items
SELECT 1000 + i, i * 2 - 1, 1000 + i, md5('p1_' || i) || '_' || md5('q1_' || i) || '_' || i, repeat('y', 50)
FROM generate_series(1, 200) i;
VACUUM (ANALYZE) items;

-- Non-HOT updates on both parts so col_delta patches cover returned by-ref column.
UPDATE items SET label = 'patched_' || md5(id::text) || '_' || id, body = repeat('w', 2000)
WHERE id IN (1, 10, 40, 79, 1001, 1010, 1050, 1120, 1199);
VACUUM items;
INSERT INTO items_h SELECT * FROM items;

SELECT 'parts',
       count(*) FILTER (WHERE kind <> 'buffer') = 2,
       count(*) FILTER (WHERE kind = 'buffer') = 0
FROM sift.parts('items_col');

CREATE FUNCTION check_parity(tag text, q_idx text, q_heap text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    extra_cnt int;
    miss_cnt int;
    ord_diff int;
BEGIN
    EXECUTE format('CREATE TEMP TABLE _ri ON COMMIT DROP AS %s', q_idx);
    EXECUTE format('CREATE TEMP TABLE _rh ON COMMIT DROP AS %s', q_heap);
    EXECUTE 'SELECT count(*) FROM (TABLE _ri EXCEPT ALL TABLE _rh) t' INTO extra_cnt;
    EXECUTE 'SELECT count(*) FROM (TABLE _rh EXCEPT ALL TABLE _ri) t' INTO miss_cnt;
    EXECUTE 'SELECT count(*) FROM (
        SELECT row_number() OVER () AS rn, t::text AS r FROM _ri t
    ) a FULL JOIN (
        SELECT row_number() OVER () AS rn, t::text AS r FROM _rh t
    ) b USING (rn) WHERE a.r IS DISTINCT FROM b.r' INTO ord_diff;
    DROP TABLE _ri, _rh;
    RETURN format('%s: extra=%s missing=%s order_diff=%s', tag, extra_cnt, miss_cnt, ord_diff);
END $$;

CREATE FUNCTION check_ios(tag text, q text) RETURNS text LANGUAGE plpgsql AS $$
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

-- Confirm true Index Only Scan (no Sort, 0 Heap Fetches) so ord_stream runs.
SELECT check_ios('ios_full', 'SELECT k, label FROM items ORDER BY k');
SELECT check_ios('ios_lim50', 'SELECT k, label FROM items ORDER BY k LIMIT 50');

-- Full ascending, early LIMIT, and descending scans.
BEGIN;
SELECT check_parity('full_asc',
    'SELECT k, label FROM items ORDER BY k',
    'SELECT k, label FROM items_h ORDER BY k');
SELECT check_parity('lim50_asc',
    'SELECT k, label FROM items ORDER BY k LIMIT 50',
    'SELECT k, label FROM items_h ORDER BY k LIMIT 50');
SELECT check_parity('lim50_desc',
    'SELECT k, label FROM items ORDER BY k DESC LIMIT 50',
    'SELECT k, label FROM items_h ORDER BY k DESC LIMIT 50');
COMMIT;

-- Nested-loop rescan across patched and unpatched keys.
CREATE TEMP TABLE probe_keys (k int4 NOT NULL);
INSERT INTO probe_keys VALUES (1), (2), (19), (20), (99), (158), (237);
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_nestloop = on;
BEGIN;
SELECT check_parity('nestloop_rescan',
    'SELECT p.k, i.label FROM probe_keys p JOIN items i ON i.k = p.k ORDER BY p.k, i.label',
    'SELECT p.k, i.label FROM probe_keys p JOIN items_h i ON i.k = p.k ORDER BY p.k, i.label');
COMMIT;
DROP TABLE probe_keys;

-- Scroll cursor forward, backward, and close.
BEGIN;
DECLARE sc SCROLL CURSOR FOR SELECT k, label FROM items ORDER BY k;
FETCH ABSOLUTE 40 FROM sc;
FETCH PRIOR FROM sc;
FETCH FORWARD 2 FROM sc;
CLOSE sc;
COMMIT;

DROP FUNCTION check_parity(text, text, text);
DROP FUNCTION check_ios(text, text);
DROP TABLE items, items_h;
DROP EXTENSION pg_sift;
