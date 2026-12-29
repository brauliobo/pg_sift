-- Regression: Sift Scope Union Semi-Probe O(1) via-key short-circuit and compact load_blocks.
SET sift.test_create_format1 = off;
\pset format unaligned
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;

CREATE SCHEMA union_via_key_blks;
SET search_path TO union_via_key_blks, public;

CREATE TABLE entities (id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE bucket_members (
    bucket_id  int NOT NULL,
    member_id  int NOT NULL,
    removed_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX bucket_members_active_idx
    ON bucket_members (bucket_id, member_id) WHERE removed_at IS NULL;
CREATE INDEX bucket_members_rev_idx
    ON bucket_members (member_id, bucket_id) WHERE removed_at IS NULL;

CREATE TABLE owner_links (
    owner_id   int NOT NULL,
    member_id  int,
    bucket_id  int,
    removed_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX owner_links_member_idx
    ON owner_links (member_id, owner_id) WHERE removed_at IS NULL AND member_id IS NOT NULL;
CREATE UNIQUE INDEX owner_links_bucket_idx
    ON owner_links (bucket_id, owner_id) WHERE removed_at IS NULL AND bucket_id IS NOT NULL;

CREATE TABLE events (
    id         int PRIMARY KEY,
    member_id  int NOT NULL,
    event_date date NOT NULL,
    removed_at timestamp
) WITH (autovacuum_enabled = false);

INSERT INTO entities (id, kind) SELECT g, 'K' || (g % 3) FROM generate_series(1, 2000) g;

-- Bucket 50 (150 members) is directly linked to owner 7; bucket 99 (60 members) is NOT linked to owner 7,
-- though some of bucket 99's members are directly linked to owner 7 via leg0.
INSERT INTO bucket_members (bucket_id, member_id, removed_at)
SELECT 50, g, NULL::timestamp FROM generate_series(1, 150) g
UNION ALL
SELECT 99, 1000 + g, NULL::timestamp FROM generate_series(1, 60) g
UNION ALL
SELECT DISTINCT 51 + (g % 40), 1 + (g % 2000), NULL::timestamp FROM generate_series(1, 10000) g;

INSERT INTO owner_links (owner_id, member_id, bucket_id, removed_at)
SELECT 7, NULL::int, g, NULL::timestamp FROM generate_series(50, 80) g
UNION ALL
SELECT 7, 1000 + g, NULL::int, NULL::timestamp FROM generate_series(1, 20) g
UNION ALL
SELECT DISTINCT 8 + (g % 20), 1 + (g % 2000), NULL::int, NULL::timestamp FROM generate_series(1, 500) g;

INSERT INTO events (id, member_id, event_date, removed_at)
SELECT g, 1 + (g % 2000), DATE '2025-11-01' + (g % 30), NULL
FROM generate_series(1, 4000) g;

CREATE INDEX events_col ON events USING sift_col (id, member_id, event_date, removed_at)
    WITH (key_order = 'member_id, event_date', preagg = off);
CREATE INDEX events_scope_owner ON events USING sift_scope (member_id, event_date) WITH (
    base = events_col,
    refresh = 'manual',
    pairs = 'owner_links(member_id, owner_id) using owner_links_member_idx | owner_links(bucket_id, owner_id) using owner_links_bucket_idx via bucket_members(bucket_id, member_id) using bucket_members_active_idx'
) WHERE removed_at IS NULL;

VACUUM ANALYZE entities, bucket_members, owner_links, events;

CREATE FUNCTION probe_own_blocks(sql_text text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
    plan json;
    node jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || sql_text INTO plan;
    node := jsonb_path_query_first(plan::jsonb, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Union Semi-Probe")');
    IF node IS NULL THEN
        RAISE EXCEPTION 'expected Sift Scope Union Semi-Probe in %', plan;
    END IF;
    RETURN (node ->> 'Shared Hit Blocks')::int + (node ->> 'Shared Read Blocks')::int
         - (node #>> '{Plans,0,Shared Hit Blocks}')::int - (node #>> '{Plans,0,Shared Read Blocks}')::int;
END $$;

CREATE FUNCTION check_parity(sql_text text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    c_on  bigint;
    c_off bigint;
BEGIN
    EXECUTE sql_text INTO c_on;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE sql_text INTO c_off;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    IF c_on IS DISTINCT FROM c_off THEN
        RAISE EXCEPTION 'parity mismatch: on=% off=%', c_on, c_off;
    END IF;
    RETURN c_on;
END $$;

-- 1. Directly covered via-key (bucket 50 -> owner 7): O(1) via-key short-circuit (< 20 probe blocks)
SELECT check_parity($q$
    SELECT count(*) FROM union_via_key_blks.entities e
    WHERE e.id IN (
        SELECT member_id FROM union_via_key_blks.owner_links WHERE removed_at IS NULL AND owner_id = 7 AND member_id IS NOT NULL
        UNION
        SELECT bm.member_id FROM union_via_key_blks.owner_links ol
        JOIN union_via_key_blks.bucket_members bm ON bm.bucket_id = ol.bucket_id AND bm.removed_at IS NULL
        WHERE ol.removed_at IS NULL AND ol.owner_id = 7
    )
    AND e.id IN (
        SELECT member_id FROM union_via_key_blks.bucket_members WHERE removed_at IS NULL AND bucket_id = 50
    )
$q$) AS covered_via_count;

SELECT probe_own_blocks($q$
    SELECT count(*) FROM union_via_key_blks.entities e
    WHERE e.id IN (
        SELECT member_id FROM union_via_key_blks.owner_links WHERE removed_at IS NULL AND owner_id = 7 AND member_id IS NOT NULL
        UNION
        SELECT bm.member_id FROM union_via_key_blks.owner_links ol
        JOIN union_via_key_blks.bucket_members bm ON bm.bucket_id = ol.bucket_id AND bm.removed_at IS NULL
        WHERE ol.removed_at IS NULL AND ol.owner_id = 7
    )
    AND e.id IN (
        SELECT member_id FROM union_via_key_blks.bucket_members WHERE removed_at IS NULL AND bucket_id = 50
    )
$q$) < 20 AS via_key_short_circuit_blks_ok;

-- 2. Uncovered via-key (bucket 99 not linked to owner 7, partial leg0 overlap): exact parity
SELECT check_parity($q$
    SELECT count(*) FROM union_via_key_blks.entities e
    WHERE e.id IN (
        SELECT member_id FROM union_via_key_blks.owner_links WHERE removed_at IS NULL AND owner_id = 7 AND member_id IS NOT NULL
        UNION
        SELECT bm.member_id FROM union_via_key_blks.owner_links ol
        JOIN union_via_key_blks.bucket_members bm ON bm.bucket_id = ol.bucket_id AND bm.removed_at IS NULL
        WHERE ol.removed_at IS NULL AND ol.owner_id = 7
    )
    AND e.id IN (
        SELECT member_id FROM union_via_key_blks.bucket_members WHERE removed_at IS NULL AND bucket_id = 99
    )
$q$) AS uncovered_via_count;

-- 3. No via-key filter (plain outer scan): compact load_blocks engages member set memo
SELECT check_parity($q$
    SELECT count(*) FROM union_via_key_blks.entities e
    WHERE e.id <= 150 AND e.id IN (
        SELECT member_id FROM union_via_key_blks.owner_links WHERE removed_at IS NULL AND owner_id = 7 AND member_id IS NOT NULL
        UNION
        SELECT bm.member_id FROM union_via_key_blks.owner_links ol
        JOIN union_via_key_blks.bucket_members bm ON bm.bucket_id = ol.bucket_id AND bm.removed_at IS NULL
        WHERE ol.removed_at IS NULL AND ol.owner_id = 7
    )
$q$) AS plain_outer_count;

SELECT probe_own_blocks($q$
    SELECT count(*) FROM union_via_key_blks.entities e
    WHERE e.id <= 150 AND e.id IN (
        SELECT member_id FROM union_via_key_blks.owner_links WHERE removed_at IS NULL AND owner_id = 7 AND member_id IS NOT NULL
        UNION
        SELECT bm.member_id FROM union_via_key_blks.owner_links ol
        JOIN union_via_key_blks.bucket_members bm ON bm.bucket_id = ol.bucket_id AND bm.removed_at IS NULL
        WHERE ol.removed_at IS NULL AND ol.owner_id = 7
    )
$q$) < 30 AS memo_recall_blks_ok;

DROP SCHEMA union_via_key_blks CASCADE;
