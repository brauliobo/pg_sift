-- 100K-member scope summary and multi-key overlapping member O(M) memory scaling (Format 2.0).
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.test_create_format1 = off;

-- Helper: verify exact differential parity vs PG SeqScan and extract JSON EXPLAIN fields.
CREATE FUNCTION scope_check(q text, work_mem_val text DEFAULT NULL,
	OUT same boolean, OUT provider text, OUT source text, OUT fallback text)
LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	a text;
	b text;
BEGIN
	IF work_mem_val IS NOT NULL THEN
		PERFORM set_config('work_mem', work_mem_val, true);
	END IF;
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO b;
	same := a IS NOT DISTINCT FROM b;
	provider := coalesce(jsonb_path_query_first(p, '$.**."Custom Plan Provider"') #>> '{}', 'none');
	source := coalesce(jsonb_path_query_first(p, '$.**."Scope Source"') #>> '{}', 'none');
	fallback := jsonb_path_query_first(p, '$.**."Scope Fallback"') #>> '{}';
END $$;

-- (a) 100K-member group: Sift Scope Summary with zero Scope Fallback, exact parity, bounded refresh/query memory.
CREATE TABLE entity_groups_big (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
-- 100K members required to test 100K-member scope summary scale and bounded memory
INSERT INTO entity_groups_big SELECT m, 1 FROM generate_series(1, 100000) m;
INSERT INTO entity_groups_big SELECT m, 2 FROM generate_series(1, 50) m;
CREATE INDEX entity_groups_big_journal ON entity_groups_big USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid');

CREATE TABLE facts_big (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	category int NOT NULL,
	metric int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_big
SELECT
	i,
	1 + ((i * 7919) % 100500),
	DATE '2025-01-01' + (i % 365),
	1 + (i % 10),
	(i * 17) % 1000
FROM generate_series(1, 20000) i;

CREATE INDEX facts_big_col ON facts_big USING sift_col (id, entity_id, event_date, category, metric)
	WITH (key_order = 'entity_id, event_date',
		  scope = 'group_id: entity_id -> entity_groups_big(entity_id, group_id)');
VACUUM (FREEZE, ANALYZE) facts_big;
VACUUM (ANALYZE) entity_groups_big;

SELECT count(*) AS reset FROM sift._test_mem_highwater(true) \gset
SELECT 'big_100k_range' AS tag, r.same, r.provider, r.fallback IS NULL AS no_fallback
FROM scope_check(
	'SELECT count(*), sum(metric) FROM facts_big f JOIN entity_groups_big g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date >= DATE ''2025-02-01'' AND f.event_date < DATE ''2025-05-01'''
) r;
SELECT 'big_100k_in' AS tag, r.same, r.provider, r.fallback IS NULL AS no_fallback
FROM scope_check(
	'SELECT count(*), sum(metric) FROM facts_big f WHERE f.entity_id IN (SELECT entity_id FROM entity_groups_big WHERE group_id = 1)'
) r;
SELECT coalesce(max(peak), 0) < 64 * 1024 * 1024 AS big_query_mem_bounded
FROM sift._test_mem_highwater(true);

-- Live delta + refresh check on 100K-member group
INSERT INTO entity_groups_big VALUES (100001, 1);
INSERT INTO facts_big VALUES (20001, 100001, DATE '2025-03-15', 1, 777), (20002, 42, DATE '2025-03-15', 2, 123);
SELECT 'big_100k_live' AS tag, r.same, r.provider, r.fallback IS NULL AS no_fallback
FROM scope_check(
	'SELECT count(*), sum(metric) FROM facts_big f JOIN entity_groups_big g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND f.event_date >= DATE ''2025-02-01'' AND f.event_date < DATE ''2025-05-01'''
) r;
SELECT coalesce(max(peak), 0) < 64 * 1024 * 1024 AS big_refresh_mem_bounded
FROM sift._test_mem_highwater(true);

DROP TABLE facts_big, entity_groups_big;

-- (b) Overlapping multi-key deduplication 2-point scaling (K = 6 vs K = 24, M = 2,000 distinct members).
CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups
SELECT m, g FROM generate_series(1, 2000) m, generate_series(1, 24) g;
CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid');

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	category int NOT NULL,
	metric int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT
	i,
	1 + ((i * 31) % 2100),
	DATE '2025-01-01' + (i % 180),
	1 + (i % 10),
	(i * 13) % 500
FROM generate_series(1, 24000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, category, metric)
	WITH (key_order = 'entity_id, event_date',
		  scope = 'group_id: entity_id -> entity_groups(entity_id, group_id) max_multiplicity(32)');
VACUUM (FREEZE, ANALYZE) facts;
VACUUM (ANALYZE) entity_groups;

-- Verify K = 24 at tight work_mem = 256kB (48K raw pairs > 256kB budget) for both semi-join (deduped) and inner join (weighted multiplicity)
SELECT 'k24_semi_256k' AS tag, r.same, r.source, r.fallback IS NULL AS no_fallback
FROM scope_check(
	'SELECT count(*), sum(metric) FROM facts f WHERE f.entity_id IN (SELECT g.entity_id FROM entity_groups g WHERE g.group_id IN (1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24)) AND f.metric >= 100 AND f.metric < 300',
	'256kB'
) r;

SELECT 'k24_join_256k' AS tag, r.same, r.source, r.fallback IS NULL AS no_fallback
FROM scope_check(
	'SELECT count(*), sum(metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24) AND f.metric >= 100 AND f.metric < 300',
	'256kB'
) r;

-- Confirm inner-join multiplicity is exact 24x the semi-join count/sum (all 24 groups share the same 2,000 entities)
SET work_mem = '256kB';
SELECT
	(SELECT count(*) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	 WHERE g.group_id IN (1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24) AND f.metric >= 100 AND f.metric < 300)
	= 24 * (SELECT count(*) FROM facts f WHERE f.entity_id IN (SELECT g.entity_id FROM entity_groups g
	 WHERE g.group_id IN (1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24)) AND f.metric >= 100 AND f.metric < 300)
	AS join_is_24x_semi;
RESET work_mem;

-- 2-point O(M) memory scaling check: K = 6 (12K raw pairs) vs K = 24 (48K raw pairs) under work_mem = 128kB
-- Both exceed raw pair budget (10,922) and need deduplication; peak memory must stay O(M) (ratio <= 2.0x).
CREATE TEMP TABLE dedup_peaks (k int, mode text, peak int8, same bool, source text, no_fallback bool);

SELECT count(*) AS reset FROM sift._test_mem_highwater(true) \gset
INSERT INTO dedup_peaks
SELECT 6, 'semi', 0, r.same, r.source, r.fallback IS NULL
FROM scope_check(
	'SELECT count(*), sum(metric) FROM facts f WHERE f.entity_id IN (SELECT g.entity_id FROM entity_groups g WHERE g.group_id IN (1,2,3,4,5,6)) AND f.metric >= 100 AND f.metric < 300',
	'128kB'
) r;
UPDATE dedup_peaks SET peak = coalesce((SELECT peak FROM sift._test_mem_highwater(true) WHERE scope = 'agg_scope_dedup'), 0)
WHERE k = 6 AND mode = 'semi';

INSERT INTO dedup_peaks
SELECT 24, 'semi', 0, r.same, r.source, r.fallback IS NULL
FROM scope_check(
	'SELECT count(*), sum(metric) FROM facts f WHERE f.entity_id IN (SELECT g.entity_id FROM entity_groups g WHERE g.group_id IN (1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24)) AND f.metric >= 100 AND f.metric < 300',
	'128kB'
) r;
UPDATE dedup_peaks SET peak = coalesce((SELECT peak FROM sift._test_mem_highwater(true) WHERE scope = 'agg_scope_dedup'), 0)
WHERE k = 24 AND mode = 'semi';

INSERT INTO dedup_peaks
SELECT 6, 'join', 0, r.same, r.source, r.fallback IS NULL
FROM scope_check(
	'SELECT count(*), sum(metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (1,2,3,4,5,6) AND f.metric >= 100 AND f.metric < 300',
	'128kB'
) r;
UPDATE dedup_peaks SET peak = coalesce((SELECT peak FROM sift._test_mem_highwater(true) WHERE scope = 'agg_scope_dedup'), 0)
WHERE k = 6 AND mode = 'join';

INSERT INTO dedup_peaks
SELECT 24, 'join', 0, r.same, r.source, r.fallback IS NULL
FROM scope_check(
	'SELECT count(*), sum(metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24) AND f.metric >= 100 AND f.metric < 300',
	'128kB'
) r;
UPDATE dedup_peaks SET peak = coalesce((SELECT peak FROM sift._test_mem_highwater(true) WHERE scope = 'agg_scope_dedup'), 0)
WHERE k = 24 AND mode = 'join';

SELECT
	a.mode,
	a.same AND b.same AS parity_ok,
	a.source = 'Member scan' AND b.source = 'Member scan' AS member_scan_ok,
	a.no_fallback AND b.no_fallback AS no_fallback_ok,
	a.peak > 0 AND b.peak > 0 AS dedup_invoked,
	b.peak <= a.peak * 2 AS o_m_memory_bounded
FROM dedup_peaks a
JOIN dedup_peaks b ON a.mode = b.mode AND a.k = 6 AND b.k = 24
ORDER BY a.mode;

DROP TABLE dedup_peaks, facts, entity_groups;
DROP FUNCTION scope_check(text, text);

\pset format unaligned
CREATE TABLE links (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO links SELECT i, CASE WHEN i <= 32 THEN 1 ELSE 99 END FROM generate_series(1,1024) i;
CREATE INDEX links_journal ON links USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i-1)%256, date '2025-01-01' + i%7, 17*i%1000 FROM generate_series(1,8192) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, metric)
	WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> links(entity_id, group_id) max_multiplicity(32)');
VACUUM (FREEZE, ANALYZE) facts, links;
SET plan_cache_mode = force_generic_plan;
SET sift.agg_force = on;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_memoize = off;
SET enable_material = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SET work_mem = '256kB';

CREATE FUNCTION pg_temp.pair_reads(k int, keyed bool DEFAULT false)
RETURNS TABLE(mode text, path_ok bool, selected int, scans bigint, visits bigint, bounded bool, same bool)
LANGUAGE plpgsql AS $$
DECLARE
	q text;
	p jsonb;
	args text := format('(%L::int[])', ARRAY(SELECT generate_series(1,k)));
	ix oid := CASE WHEN keyed THEN to_regclass('links_key') ELSE 'links_pkey'::regclass END;
	full_scans bigint;
BEGIN
	FOREACH mode IN ARRAY ARRAY['grouped','semi'] LOOP
		q := CASE mode WHEN 'grouped' THEN
			'SELECT group_id, count(*), sum(metric) FROM facts JOIN links ON links.entity_id = facts.entity_id
			 WHERE group_id = ANY($1) AND metric >= 100 AND metric < 300 GROUP BY group_id'
		ELSE
			'SELECT count(*), sum(metric) FROM facts WHERE entity_id IN (SELECT entity_id FROM links WHERE group_id = ANY($1))
			 AND metric >= 100 AND metric < 300'
		END;
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.enable_scan = on;
		EXECUTE 'PREPARE members(int[]) AS ' || q;
		EXECUTE 'EXPLAIN EXECUTE members' || args;
		PERFORM sift._test_mem_highwater(true);
		PERFORM sift._test_scope_member_probes(true);
		full_scans := pg_stat_get_xact_numscans('links_pkey'::regclass);
		scans := pg_stat_get_xact_numscans(ix);
		visits := pg_stat_get_xact_tuples_returned(ix);
		EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, BUFFERS ON, WAL ON, FORMAT JSON) EXECUTE members' || args INTO p;
		scans := pg_stat_get_xact_numscans(ix) - scans;
		visits := pg_stat_get_xact_tuples_returned(ix) - visits;
		SELECT h.budget = 65536 AND h.peak BETWEEN 1 AND h.budget AND h.begins = 1
			AND sift._test_scope_member_probes(true) BETWEEN 1 AND 4 * visits
			AND pg_stat_get_xact_numscans('links_pkey'::regclass) - full_scans = (NOT keyed)::int
		INTO bounded FROM sift._test_mem_highwater(true) h WHERE scope = 'agg_scope_dedup';
		p := p->0->'Plan';
		path_ok := p->>'Custom Plan Provider' = 'Sift Scope Scan' AND p->>'Scope Source' = 'Member scan'
			AND NOT (p ? 'Scope Fallback') AND NOT (p ? 'Partitions Considered') AND (p->>'Actual Loops')::int = 1
			AND (p->>'Scope Key Count')::int = k AND (p ? 'Scope Group Key') = (mode = 'grouped')
			AND (p->>'Temp Read Blocks')::int = 0 AND (p->>'Temp Written Blocks')::int = 0;
		selected := (p->>'Scope Members')::int;
		EXECUTE 'CREATE TEMP TABLE actual AS EXECUTE members' || args;
		DEALLOCATE members;
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_scan = off;
		EXECUTE 'WITH expected AS (' || q || ') SELECT NOT EXISTS ((TABLE expected EXCEPT ALL TABLE actual)
			UNION ALL (TABLE actual EXCEPT ALL TABLE expected))' INTO same USING ARRAY(SELECT generate_series(1,k));
		DROP TABLE actual;
		RETURN NEXT;
	END LOOP;
END $$;

SELECT * FROM pg_temp.pair_reads(1);
INSERT INTO links SELECT i, 99 FROM generate_series(1025,4096) i;
VACUUM (FREEZE, ANALYZE) links;
SELECT * FROM pg_temp.pair_reads(1);
INSERT INTO links SELECT i, 99 FROM generate_series(4097,16384) i;
VACUUM (FREEZE, ANALYZE) links;
SELECT * FROM pg_temp.pair_reads(1);
UPDATE links SET group_id = (entity_id-1)%4+1 WHERE entity_id <= 32;
VACUUM (FREEZE, ANALYZE) links;
SELECT * FROM pg_temp.pair_reads(4);
UPDATE links SET group_id = (entity_id-1)%16+1 WHERE entity_id <= 32;
VACUUM (FREEZE, ANALYZE) links;
SELECT * FROM pg_temp.pair_reads(16);
INSERT INTO links VALUES (1,2), (2,1);
SELECT * FROM pg_temp.pair_reads(16);
CREATE INDEX links_key ON links (group_id, entity_id);
BEGIN ISOLATION LEVEL SERIALIZABLE;
SELECT * FROM pg_temp.pair_reads(16, true);
COMMIT;
DROP TABLE facts, links;
DROP EXTENSION pg_sift_test;
