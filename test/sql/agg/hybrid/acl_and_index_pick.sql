-- Hybrid >4096 ACL/IN pushdown scaled from work_mem and best covering F2 sift_col index selection (T4-8).
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET enable_nestloop = off;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET effective_cache_size = '8kB';

-- 1. >4096 ACL (EXISTS) and IN/ANY key-set pushdown under normal 4MB work_mem
CREATE TABLE ha_docs (
    id int PRIMARY KEY,
    grp int NOT NULL,
    val int NOT NULL,
    tag int NOT NULL,
    body text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ha_docs
SELECT i, i % 7, i % 100, i % 20,
       concat_ws(' ', CASE WHEN i % 2 = 0 THEN 'common' END, 'tok' || (i % 13))
FROM generate_series(1, 20000) i;

CREATE INDEX ha_docs_text ON ha_docs USING sift (body);
CREATE INDEX ha_docs_col ON ha_docs USING sift_col (id, grp, val, tag);

CREATE TABLE ha_acl (scope_id int NOT NULL, item_id int NOT NULL) WITH (autovacuum_enabled = false);
-- 5,000 keys (> 4096 legacy hardcoded cap, within default 4MB work_mem budget)
INSERT INTO ha_acl SELECT 1, i FROM generate_series(1, 5000) i;
CREATE INDEX ha_acl_scope ON ha_acl (scope_id);

VACUUM (FREEZE, ANALYZE) ha_docs, ha_acl;

-- 2. Multi-sift_col-index table: create wide covering index first, narrow non-covering index second
CREATE TABLE ha_multi (
    id int NOT NULL,
    grp int NOT NULL,
    tag int NOT NULL,
    val int NOT NULL,
    body text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ha_multi
SELECT i, i % 5, i % 25, i % 100,
       concat_ws(' ', CASE WHEN i % 2 = 0 THEN 'common' END, 'tok' || (i % 11))
FROM generate_series(1, 12000) i;

CREATE INDEX ha_multi_text ON ha_multi USING sift (body);
CREATE INDEX ha_multi_wide ON ha_multi USING sift_col (id, grp, tag, val);
CREATE INDEX ha_multi_narrow ON ha_multi USING sift_col (id);
VACUUM (FREEZE, ANALYZE) ha_multi;

RESET client_min_messages;

CREATE FUNCTION ha_check(
    q text,
    OUT node text,
    OUT heap_recheck text,
    OUT rows bigint,
    OUT diff bigint
) LANGUAGE plpgsql AS $$
DECLARE
    l text;
BEGIN
    node := 'none';
    heap_recheck := NULL;
    FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
        IF l ~ 'Custom Scan \(Sift Hybrid ' THEN
            node := substring(l from 'Custom Scan \((Sift Hybrid (?:Scan|Aggregate))\)');
        END IF;
        IF l ~ '^\s*Heap Recheck All Candidates: ' THEN
            heap_recheck := substring(l from ': (\S+)$');
        END IF;
    END LOOP;
    EXECUTE 'CREATE TEMP TABLE ha_a AS ' || q;
    EXECUTE 'CREATE TEMP TABLE ha_b AS ' || regexp_replace(q, 'WHERE ', 'WHERE random() < 2 AND ');
    SELECT count(*) INTO rows FROM ha_a;
    SELECT count(*) INTO diff FROM ((TABLE ha_a EXCEPT ALL TABLE ha_b) UNION ALL (TABLE ha_b EXCEPT ALL TABLE ha_a)) d;
    DROP TABLE ha_a, ha_b;
END $$;

SET work_mem = '4MB';

-- 1a. 5,000-key EXISTS ACL pushed under normal 4MB work_mem without heap recheck
SELECT 'acl_5000_exists' AS c, c.node, c.heap_recheck, c.rows, c.diff
FROM ha_check('SELECT grp, count(*), sum(val) FROM ha_docs d WHERE d.body @@> ''common'' AND EXISTS (SELECT 1 FROM ha_acl a WHERE a.scope_id = 1 AND a.item_id = d.id) GROUP BY grp') c;

-- 1b. 5,000-key = ANY(array) pushed under normal 4MB work_mem without heap recheck
SELECT 'in_5000_any' AS c, c.node, c.heap_recheck, c.rows, c.diff
FROM ha_check('SELECT grp, count(*), sum(val) FROM ha_docs d WHERE d.body @@> ''common'' AND d.id = ANY((SELECT array_agg(i) FROM generate_series(1, 5000) i)::int[]) GROUP BY grp') c;

-- 2a. Multi-index Hybrid Scan: must pick ha_multi_wide to push tag = 3 and cover grp, val
SELECT 'multi_idx_scan' AS c, c.node, c.rows, c.diff
FROM ha_check('SELECT id, grp, val FROM ha_multi WHERE body @@> ''common'' AND tag = 3') c;

-- 2b. Multi-index Hybrid Aggregate: must pick ha_multi_wide to cover grp, val and push tag = 3
SELECT 'multi_idx_agg' AS c, c.node, c.rows, c.diff
FROM ha_check('SELECT grp, count(*), sum(val) FROM ha_multi WHERE body @@> ''common'' AND tag = 3 GROUP BY grp') c;

-- 2c. Multi-index covering tie-breaker: both push id < 500, only ha_multi_wide covers grp, val
CREATE FUNCTION ha_uses_index(q text, idx text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    l text;
BEGIN
    FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
        IF l ~ idx THEN RETURN true; END IF;
    END LOOP;
    RETURN false;
END $$;

SELECT 'multi_idx_cover_wide' AS c, c.node, c.rows, c.diff,
       ha_uses_index('SELECT grp, count(*), sum(val) FROM ha_multi WHERE body @@> ''common'' AND id < 500 GROUP BY grp', 'ha_multi_wide') AS picked_wide
FROM ha_check('SELECT grp, count(*), sum(val) FROM ha_multi WHERE body @@> ''common'' AND id < 500 GROUP BY grp') c;

RESET work_mem;
DROP FUNCTION ha_check(text), ha_uses_index(text, text);
DROP TABLE ha_docs, ha_acl, ha_multi;
DROP EXTENSION pg_sift;
