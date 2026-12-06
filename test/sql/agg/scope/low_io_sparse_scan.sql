-- Low-I/O Sift Scope Scan: sparse-part point reads, lazy VM probing, L0 slab pruning, IOS + session probe cache,
-- persistent ScopeReader cache, unit-weight unlocks (count_only/minmax_only/preagg/pin_win), dictshm F2 dicts, and ReadStream prefetch.
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.test_limits = 'f2_granule_rows=512';
SET sift.agg_force = on;
SET work_mem = '64MB';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_groups (
	id serial PRIMARY KEY,
	entity_id int NOT NULL,
	group_id int NOT NULL,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_groups_cov ON entity_groups (group_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX entity_groups_col ON entity_groups USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');

CREATE TABLE group_links (
	id serial PRIMARY KEY,
	group_id int NOT NULL,
	sub_group_id int NOT NULL
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX group_links_cov ON group_links (sub_group_id, group_id);

CREATE TABLE group_members (
	id serial PRIMARY KEY,
	sub_group_id int NOT NULL,
	entity_id int NOT NULL
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX group_members_cov ON group_members (sub_group_id, entity_id);

-- 600 entities across ~94 granules (48,000 rows); group 1 owns 3 sparse entities (<= 8 granules in a large part).
INSERT INTO entity_groups (entity_id, group_id)
SELECT e, CASE WHEN e IN (10, 250, 500) THEN 1 ELSE 2 + (e % 40) END
FROM generate_series(1, 600) e;
-- Add a redundant two-hop membership for group 2 only (weight = 2 for entity 20 in group 2), keeping group 1 unit-weight.
INSERT INTO group_members (sub_group_id, entity_id) VALUES (999, 20);
INSERT INTO group_links (group_id, sub_group_id) VALUES (2, 999);

CREATE TABLE facts (
	id bigserial PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	category text NOT NULL,
	amount int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (entity_id, event_date, category, amount)
SELECT
	1 + ((i - 1) % 600),
	DATE '2025-01-01' + ((i - 1) % 365),
	'cat_' || ((i - 1) % 8),
	(i * 17) % 1000
FROM generate_series(1, 48000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, category, amount)
	WITH (key_order = 'entity_id, event_date',
		  scope = 'group_id: entity_id -> entity_groups(entity_id, group_id) using entity_groups_cov; hier_id: entity_id -> entity_groups(entity_id, group_id) using entity_groups_cov | group_links(sub_group_id, group_id) via group_members(sub_group_id, entity_id)');

VACUUM (FREEZE, ANALYZE) facts;
VACUUM (FREEZE, ANALYZE) entity_groups, group_links, group_members;

CREATE FUNCTION pg_temp.measure_scope(q text, OUT same bool, OUT provider text, OUT kept bigint, OUT buffers bigint, OUT aio_blocks bigint)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	node jsonb;
	counters bigint[];
	fast jsonb;
	plain jsonb;
BEGIN
	PERFORM sift._test_f2_scan_counters(true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS ON, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	counters := sift._test_f2_scan_counters(true);
	SELECT n INTO node
	FROM jsonb_path_query(plan, 'lax $.** ? (@."Custom Plan Provider" == "Sift Scope Scan")') n
	LIMIT 1;
	IF node IS NOT NULL THEN
		provider := node ->> 'Custom Plan Provider';
		kept := (node ->> 'Scope Granules Kept')::bigint;
		buffers := coalesce((node -> 'Shared Hit Blocks')::bigint, 0) + coalesce((node -> 'Shared Read Blocks')::bigint, 0);
	ELSE
		provider := plan -> 0 -> 'Plan' ->> 'Node Type';
		kept := 0;
		buffers := coalesce((plan -> 0 -> 'Plan' ->> 'Shared Hit Blocks')::bigint, 0) +
				   coalesce((plan -> 0 -> 'Plan' ->> 'Shared Read Blocks')::bigint, 0);
	END IF;
	aio_blocks := counters[15];
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO fast;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO plain;
	SET LOCAL sift.enable_agg = on;
	same := fast IS NOT DISTINCT FROM plain;
END $$;

\pset format unaligned

-- 1. Cold uncached sparse scan (backend_cache_kb = 0): sparse_part point-read + lazy VM + deferred SEC_DICTS.
SET sift.backend_cache_kb = 0;
SELECT
	same AS cold_parity,
	provider = 'Sift Scope Scan' AS used_scope_scan,
	kept > 0 AND kept <= 8 AS sparse_kept,
	buffers <= 85 AS cold_low_buffers
FROM pg_temp.measure_scope(
	'SELECT count(*), min(f.amount), max(f.amount), sum(f.amount)
	 FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
	 WHERE eg.group_id = 1 AND eg.deleted_at IS NULL
	   AND f.amount >= 0 AND f.event_date >= DATE ''2025-03-01'' AND f.event_date < DATE ''2025-04-01''
	   AND f.category = ''cat_1''');

-- Verify count_only & minmax_only unit-weight optimizations with group_id = 1 (runtime max_weight = 1) using f.id > 0 + sub-month window so Sift Scope Scan runs.
SELECT same AS unit_count_parity, provider = 'Sift Scope Scan' AS unit_count_scope, buffers <= 60 AS unit_count_low_buffers
FROM pg_temp.measure_scope(
	'SELECT count(*)
	 FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
	 WHERE eg.group_id = 1 AND eg.deleted_at IS NULL
	   AND f.id > 0 AND f.event_date >= DATE ''2025-03-05'' AND f.event_date < DATE ''2025-03-20''');

SELECT same AS unit_minmax_parity, provider = 'Sift Scope Scan' AS unit_minmax_scope, buffers <= 60 AS unit_minmax_low_buffers
FROM pg_temp.measure_scope(
	'SELECT min(f.amount), max(f.amount)
	 FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
	 WHERE eg.group_id = 1 AND eg.deleted_at IS NULL
	   AND f.id > 0 AND f.event_date >= DATE ''2025-03-05'' AND f.event_date < DATE ''2025-03-20''');

-- Verify time-pruned sparse granules skip reading payload/dicts/exc/tidx (0 rows matching far-future window).
SELECT same AS empty_window_parity, buffers <= 30 AS empty_window_low_buffers
FROM pg_temp.measure_scope(
	'SELECT count(*), sum(f.amount)
	 FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
	 WHERE eg.group_id = 1 AND eg.deleted_at IS NULL
	   AND f.event_date >= DATE ''2026-06-01'' AND f.category = ''cat_2''');

-- 2. Warm session caches (ScopeReader cache + probe_keys cache + pin cache + dictshm):
RESET sift.backend_cache_kb;
SELECT same AS warm1_parity FROM pg_temp.measure_scope(
	'SELECT count(*), min(f.amount), max(f.amount), sum(f.amount)
	 FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
	 WHERE eg.group_id = 1 AND eg.deleted_at IS NULL
	   AND f.amount >= 0 AND f.event_date >= DATE ''2025-03-01'' AND f.event_date < DATE ''2025-04-01''
	   AND f.category = ''cat_1''');

SELECT
	same AS warm2_parity,
	buffers <= kept * 6 AS warm2_ultra_low_buffers
FROM pg_temp.measure_scope(
	'SELECT count(*), min(f.amount), max(f.amount), sum(f.amount)
	 FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
	 WHERE eg.group_id = 1 AND eg.deleted_at IS NULL
	   AND f.amount >= 0 AND f.event_date >= DATE ''2025-03-01'' AND f.event_date < DATE ''2025-04-01''
	   AND f.category = ''cat_1''');

-- 3. L0 slab pruning + live MVCC pair edit invalidation:
INSERT INTO facts (entity_id, event_date, category, amount) VALUES (555, DATE '2025-05-01', 'cat_0', 42);
INSERT INTO entity_groups (entity_id, group_id) VALUES (15, 1);

SELECT same AS live_pair_add_parity
FROM pg_temp.measure_scope(
	'SELECT count(*), sum(f.amount)
	 FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
	 WHERE eg.group_id = 1 AND eg.deleted_at IS NULL AND f.category = ''cat_1''');

DELETE FROM entity_groups WHERE entity_id = 15 AND group_id = 1;
SELECT same AS live_pair_del_parity
FROM pg_temp.measure_scope(
	'SELECT count(*), sum(f.amount)
	 FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
	 WHERE eg.group_id = 1 AND eg.deleted_at IS NULL AND f.category = ''cat_1''');

-- 4. Runtime max_weight == 1 vs > 1 on the two-path scope:
--    Group 1 has max_weight == 1 (unlocks unit-weight optimizations), while group 2 has entity 20 with weight 2.
SELECT same AS unit_twohop_parity, provider = 'Sift Scope Scan' AS unit_twohop_scope
FROM pg_temp.measure_scope(
	'SELECT count(*), min(f.amount), max(f.amount), sum(f.amount)
	 FROM facts f JOIN (
		SELECT entity_id, group_id FROM entity_groups WHERE deleted_at IS NULL
		UNION
		SELECT gm.entity_id, gl.group_id FROM group_members gm JOIN group_links gl ON gl.sub_group_id = gm.sub_group_id
	 ) u ON u.entity_id = f.entity_id
	 WHERE u.group_id = 1 AND f.id > 0 AND f.event_date >= DATE ''2025-03-05'' AND f.event_date < DATE ''2025-03-20''');

INSERT INTO entity_groups (entity_id, group_id) VALUES (20, 2);
SELECT same AS weighted_dup_parity
FROM pg_temp.measure_scope(
	'SELECT count(*), sum(f.amount)
	 FROM facts f JOIN (
		SELECT entity_id, group_id FROM entity_groups WHERE deleted_at IS NULL
		UNION ALL
		SELECT gm.entity_id, gl.group_id FROM group_members gm JOIN group_links gl ON gl.sub_group_id = gm.sub_group_id
	 ) u ON u.entity_id = f.entity_id
	 WHERE u.group_id = 2 AND f.event_date >= DATE ''2025-03-05'' AND f.event_date < DATE ''2025-03-20''');

-- 5. Native sift_table scan + unit-weight + prefetch parity.
CREATE TABLE facts_tbl (
	id int NOT NULL,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	amount int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts_tbl', 'key_order', 'entity_id, event_date') IS NOT NULL AS key_set;
SELECT sift.table_set_option('facts_tbl', 'scope',
	'group_id: entity_id -> entity_groups(entity_id, group_id) using entity_groups_cov') IS NOT NULL AS scope_set;
INSERT INTO facts_tbl SELECT id, entity_id, event_date, amount FROM facts;
VACUUM (FREEZE, ANALYZE) facts_tbl;

SELECT same AS table_unit_weight_parity
FROM pg_temp.measure_scope(
	'SELECT count(*), min(f.amount), max(f.amount), sum(f.amount)
	 FROM facts_tbl f JOIN entity_groups eg ON eg.entity_id = f.entity_id
	 WHERE eg.group_id = 1 AND eg.deleted_at IS NULL
	   AND f.event_date >= DATE ''2025-03-01'' AND f.event_date < DATE ''2025-05-01''');

\pset format aligned

DROP TABLE facts_tbl, facts, entity_groups, group_links, group_members CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
RESET sift.test_limits;
RESET sift.agg_force;
RESET work_mem;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
RESET TimeZone;
