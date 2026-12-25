\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION pg_temp.v4_state(
	regclass,
	OUT is_v4 bool,
	OUT levels int,
	OUT nleaves int,
	OUT ep_levels int,
	OUT ep_pages int,
	OUT has_digest bool,
	OUT val_cnt int
) RETURNS record AS '$libdir/pg_sift', 'sift_test_derived_v4_state' LANGUAGE C;

CREATE FUNCTION pg_temp.ledger_format(regclass, int DEFAULT 0) RETURNS int
AS '$libdir/pg_sift', 'sift_test_derived_format' LANGUAGE C;

CREATE FUNCTION pg_temp.corrupt_syn(regclass) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_corrupt_cost_synopsis' LANGUAGE C STRICT;

CREATE TABLE f25v4_ents (id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = off);
INSERT INTO f25v4_ents SELECT i, 'k' || (1 + (i % 2)) FROM generate_series(1, 4) i;
CREATE INDEX f25v4_ents_col ON f25v4_ents USING sift_col (id, kind) WITH (track_changes = 'id');

CREATE TABLE f25v4_maps (
	id int PRIMARY KEY, scope_ids int[], kind text NOT NULL,
	k1 text NOT NULL, k2 text NOT NULL, out_k1 text NOT NULL, out_k2 text NOT NULL
) WITH (autovacuum_enabled = off);
INSERT INTO f25v4_maps
SELECT row_number() OVER (), NULL, k, 'a' || c, 'b' || s, k || '_A' || c, k || '_B' || s
FROM unnest(ARRAY['k1', 'k2']) k, generate_series(1, 2) c, generate_series(1, 2) s;
CREATE UNIQUE INDEX f25v4_maps_key ON f25v4_maps (coalesce(scope_ids, '{}'::int[]), kind, k1, k2);
CREATE INDEX f25v4_maps_col ON f25v4_maps USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE f25v4_facts (
	id bigint PRIMARY KEY, entity_id int NOT NULL, ts date NOT NULL,
	deleted_at timestamptz, doc jsonb NOT NULL
) WITH (autovacuum_enabled = off);
INSERT INTO f25v4_facts
SELECT ((d - 1) * 4 + r)::bigint, r, DATE '2024-01-01' + (d - 1), NULL,
	jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object('k1', 'a' || (1 + (r % 2)), 'k2', 'b' || (1 + ((d + r) % 2)), 'tag', 'p', 'val', 6.0 + (r % 4))
	))
FROM generate_series(1, 520) d, generate_series(1, 4) r;
VACUUM (FREEZE, ANALYZE) f25v4_facts, f25v4_maps, f25v4_ents;

CREATE INDEX f25v4_col ON f25v4_facts USING sift_col (id, entity_id, ts, deleted_at, doc)
	WITH (key_order = 'entity_id, ts', time_slice = '1 day',
		  paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
		  preagg = 'off');

CREATE INDEX f25v4_pa ON f25v4_facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
	WITH (base = f25v4_col, unnest = 'doc.items', dims = 'out_k1, out_k2', element_enum = tag,
		  measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
		  list_lookup = 'entity_id -> f25v4_ents(id, kind) | f25v4_maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.fixed',
		  granularity = granule, refresh = 'manual')
	WHERE deleted_at IS NULL;

-- Start from a Format 2.4 V3 derived directory (> 254 records), then upgrade via maintain under format_version 2.5
SELECT pg_temp.ledger_format('f25v4_pa', 23) \g /dev/null
SELECT 'v3_before', NOT s.is_v4, (m.compat_flags & (1::bigint << 59)) = 0
FROM pg_temp.v4_state('f25v4_pa') s,
	sift._test_f2_meta_caps('f25v4_pa') m;

ALTER SYSTEM SET sift.format_write_ceiling = '2.5';
SELECT pg_reload_conf() \g /dev/null
DO $$
BEGIN
	FOR i IN 1..50 LOOP
		EXIT WHEN current_setting('sift.format_write_ceiling') = '2.5';
		PERFORM pg_sleep(0.02);
	END LOOP;
END;
$$;
SET sift.format_version = '2.5';
UPDATE f25v4_facts SET deleted_at = timestamptz '2025-01-01 00:00:00+00' WHERE id = 100;
VACUUM f25v4_facts;
SELECT 'maintain_col', NOT busy FROM sift.maintain('f25v4_col');
SELECT 'maintain_pa', NOT busy FROM sift.maintain('f25v4_pa');

-- Multi-level V4 directory: status_health, sift.indexes, and sift.check must all succeed without crashing
SELECT 'v4_after_maintain', s.is_v4, s.levels >= 2, s.has_digest, s.val_cnt = 520,
	(m.compat_flags & (1::bigint << 59)) <> 0
FROM pg_temp.v4_state('f25v4_pa') s,
	sift._test_f2_meta_caps('f25v4_pa') m;

SELECT 'status_health_ok', state = 'ready', derived_lag IS NULL
FROM sift_internal.status_health('f25v4_pa');

SELECT 'indexes_ok', state = 'ready'
FROM sift.indexes
WHERE relation = 'f25v4_pa'::regclass;

SELECT 'check_ok', count(*) = 0
FROM sift.check('f25v4_pa', true);

-- Fallback header-only first-record read on multi-level V4 when cost synopsis is absent
SELECT pg_temp.corrupt_syn('f25v4_pa') \g /dev/null
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SELECT 'fallback_plan_ok', count(*) > 0
FROM (
	SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
		   CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
		   count(*) AS n
	FROM f25v4_facts f
	JOIN f25v4_ents e ON e.id = f.entity_id
	CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
	LEFT JOIN LATERAL (
		SELECT m.out_k1, m.out_k2 FROM f25v4_maps m
		WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
			AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2
			AND NOT jsonb_exists(f.doc,'fixed')
		LIMIT 1
	) r ON true
	WHERE f.deleted_at IS NULL AND x.val >= 6.0
	GROUP BY 1, 2
) q;

DROP TABLE f25v4_facts, f25v4_maps, f25v4_ents;
ALTER SYSTEM RESET sift.format_write_ceiling;
SELECT pg_reload_conf() \g /dev/null
DO $$
BEGIN
	FOR i IN 1..50 LOOP
		EXIT WHEN current_setting('sift.format_write_ceiling') = '2.4';
		PERFORM pg_sleep(0.02);
	END LOOP;
END;
$$;
DROP EXTENSION pg_sift_test, pg_sift;
