\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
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

CREATE FUNCTION pg_temp.require_compat(regclass, bigint) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_require_compat' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.derived_diag_work()
RETURNS TABLE(dirty_plan_builds bigint, full_ledger_walks bigint, epoch_pages_read bigint)
AS '$libdir/pg_sift', 'sift_test_derived_diag_work' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.exact_parity(q text)
RETURNS boolean LANGUAGE plpgsql SET sift.enable_agg = on SET sift.enable_scan = on AS $$
DECLARE
	diff_count bigint;
BEGIN
	DROP TABLE IF EXISTS _sift_res, _pg_res;
	CREATE TEMP TABLE _sift_res (row_text text) ON COMMIT DROP;
	CREATE TEMP TABLE _pg_res (row_text text) ON COMMIT DROP;
	EXECUTE format('INSERT INTO _sift_res SELECT r::text FROM (%s) r', q);
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	EXECUTE format('INSERT INTO _pg_res SELECT r::text FROM (%s) r', q);
	SELECT count(*) INTO diff_count FROM (
		(SELECT row_text FROM _sift_res EXCEPT ALL SELECT row_text FROM _pg_res)
		UNION ALL
		(SELECT row_text FROM _pg_res EXCEPT ALL SELECT row_text FROM _sift_res)
	) d;
	RETURN diff_count = 0;
END;
$$;

CREATE TABLE f25_facts (
	id      bigint NOT NULL,
	ent_id  int    NOT NULL,
	dt      date   NOT NULL,
	c1      int    NOT NULL,
	val     int    NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO f25_facts
SELECT ((d - 1) * 16 + r)::bigint, r, DATE '2024-01-01' + (d - 1), (r % 4), ((d + r) % 100)
FROM generate_series(1, 520) d, generate_series(1, 16) r;
VACUUM (FREEZE, ANALYZE) f25_facts;

CREATE INDEX f25_col ON f25_facts USING sift_col (id, ent_id, dt, c1, val)
	WITH (key_order = 'dt, ent_id', time_slice = '1 day', preagg = 'off');

CREATE INDEX f25_preagg ON f25_facts USING sift_preagg (ent_id, date_trunc('month', dt::timestamp), c1)
	WITH (granularity = 'granule', refresh = 'manual', measures = 'sum(val), count(val)');

\set q_all 'SELECT date_trunc(''month'', dt::timestamp) AS mo, c1, sum(val), count(val) FROM f25_facts WHERE ent_id BETWEEN 1 AND 16 GROUP BY 1, 2 ORDER BY 1, 2'

-- 1. Bit 59 (SIFT_F25_DERIVED_EPOCH_TREE) set, compact meta_bytes <= 50% of data_bytes, EpochTree + digest active
SELECT 'v4_init', s.is_v4, s.nleaves <= 4, s.ep_levels >= 1, s.ep_pages <= 2, s.has_digest, s.val_cnt = 520,
	(m.compat_flags & (1::bigint << 59)) <> 0,
	st.meta_bytes * 2 <= st.data_bytes,
	(SELECT count(*) = 0 FROM sift.check('f25_preagg', true)),
	pg_temp.exact_parity(:'q_all')
FROM pg_temp.v4_state('f25_preagg') s,
	sift._test_f2_meta_caps('f25_preagg') m,
	sift.status('f25_preagg') st;

-- 2. Required-to-read compat refusal when bit 59 is masked out
DO $$
DECLARE
	flags bigint;
BEGIN
	SELECT compat_flags INTO flags FROM sift._test_f2_meta_caps('f25_preagg');
	BEGIN
		PERFORM pg_temp.require_compat('f25_preagg', flags & ~(1::bigint << 59));
		RAISE EXCEPTION 'expected compat refusal for missing bit 59';
	EXCEPTION WHEN feature_not_supported THEN
		NULL;
	END;
END;
$$;
SELECT 'compat_refusal_b59', true;

-- 3. O(1) epoch_digest check on no-op maintain reads 0 epoch pages
SELECT * FROM pg_temp.derived_diag_work() \g /dev/null
SELECT NOT busy FROM sift.maintain('f25_preagg');
SELECT 'noop_epoch_io', epoch_pages_read = 0 FROM pg_temp.derived_diag_work();

-- 4. +/-1 part-count + 1-row update refresh: CoW EpochTree + V4 slice dir stays clean and exact
--    without oversized FSM slab pre-claim or unnecessary block churn
DELETE FROM f25_facts WHERE dt = DATE '2024-01-01' + 519;
UPDATE f25_facts SET val = val + 7 WHERE id = (518 * 16 + 1);
VACUUM f25_facts;
SELECT pg_stat_force_next_flush() \g /dev/null
CREATE TEMP TABLE _f25_m AS
SELECT idx_blks_hit + idx_blks_read AS idx_blks_before
FROM pg_statio_user_indexes WHERE indexrelname = 'f25_preagg';
ALTER TABLE _f25_m ADD COLUMN blks_grow bigint;
DO $$
DECLARE
	r record;
BEGIN
	SELECT blocks_before, blocks_after, busy INTO r FROM sift.maintain('f25_preagg');
	IF r.busy THEN
		RAISE EXCEPTION 'maintain busy';
	END IF;
	UPDATE _f25_m SET blks_grow = r.blocks_after - r.blocks_before;
END;
$$;
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT 'after_refresh', s.is_v4, s.has_digest, s.val_cnt = 519,
	st.meta_bytes * 2 <= st.data_bytes,
	m.blks_grow <= 8,
	(io.idx_blks_hit + io.idx_blks_read - m.idx_blks_before) <= 40,
	(SELECT count(*) = 0 FROM sift.check('f25_preagg', true)),
	pg_temp.exact_parity(:'q_all')
FROM pg_temp.v4_state('f25_preagg') s,
	sift.status('f25_preagg') st,
	_f25_m m,
	pg_statio_user_indexes io
WHERE io.indexrelname = 'f25_preagg';
DROP TABLE _f25_m;

-- 5. V3 backward compatibility (downgrade to V3) + lazy auto-upgrade back to V4 on next publish
SELECT pg_temp.ledger_format('f25_preagg', 23) \g /dev/null
SELECT 'v3_downgrade', NOT s.is_v4,
	(m.compat_flags & (1::bigint << 30)) <> 0,
	(m.compat_flags & (1::bigint << 59)) = 0,
	(SELECT count(*) = 0 FROM sift.check('f25_preagg', true)),
	pg_temp.exact_parity(:'q_all')
FROM pg_temp.v4_state('f25_preagg') s, sift._test_f2_meta_caps('f25_preagg') m;

UPDATE f25_facts SET val = val + 3 WHERE id = (517 * 16 + 1);
VACUUM f25_facts;
SELECT NOT busy FROM sift.maintain('f25_preagg');
SELECT 'v3_to_v4_lazy_upgrade', s.is_v4, s.has_digest, s.val_cnt = 519,
	(m.compat_flags & (1::bigint << 59)) <> 0,
	(SELECT count(*) = 0 FROM sift.check('f25_preagg', true)),
	pg_temp.exact_parity(:'q_all')
FROM pg_temp.v4_state('f25_preagg') s, sift._test_f2_meta_caps('f25_preagg') m;

-- 6. Scattered single-granule deletes on packed granularity=granule list_lookup preagg coalesce
--    fragmented SIFT_DERIVED_PAYLOAD_SLICE runs instead of exploding segment count
CREATE UNLOGGED TABLE f25_ents (id int PRIMARY KEY, kind text NOT NULL) WITH (autovacuum_enabled = off);
INSERT INTO f25_ents SELECT i, 'k' || (1 + (i % 2)) FROM generate_series(1, 64) i;
CREATE INDEX f25_ents_col ON f25_ents USING sift_col (id, kind) WITH (track_changes = 'id');

CREATE UNLOGGED TABLE f25_maps (
	id int PRIMARY KEY, scope_ids int[], kind text NOT NULL,
	k1 text NOT NULL, k2 text NOT NULL, out_k1 text NOT NULL, out_k2 text NOT NULL
) WITH (autovacuum_enabled = off);
INSERT INTO f25_maps
SELECT row_number() OVER (), NULL, k, 'a' || c, 'b' || s, k || '_A' || c, k || '_B' || s
FROM unnest(ARRAY['k1', 'k2']) k, generate_series(1, 8) c, generate_series(1, 4) s;
CREATE UNIQUE INDEX f25_maps_key ON f25_maps (coalesce(scope_ids, '{}'::int[]), kind, k1, k2);
CREATE INDEX f25_maps_col ON f25_maps USING sift_col (id) WITH (track_changes = 'id');

CREATE UNLOGGED TABLE f25_sfacts (
	id bigint PRIMARY KEY, entity_id int NOT NULL, ts date NOT NULL,
	deleted_at timestamptz, doc jsonb NOT NULL
) WITH (autovacuum_enabled = off);
INSERT INTO f25_sfacts
SELECT i, 1 + ((i - 1) / 1024), date '2025-01-01' + ((i - 1) % 28), NULL,
	jsonb_build_object('items', jsonb_build_array(
		jsonb_build_object('k1', 'a' || (1 + (i % 8)), 'k2', 'b' || (1 + (i % 4)), 'tag', 'p', 'val', 6.0 + (i % 4))
	))
FROM generate_series(1, 65536) i; -- 8 granules (65,536 rows) so derived refresh populates multi-page epoch tree slices

CREATE INDEX f25_sfacts_col ON f25_sfacts USING sift_col (id, entity_id, ts, deleted_at, doc)
	WITH (key_order = 'entity_id, ts',
		  paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
		  preagg = 'off');
CREATE INDEX f25_sfacts_pa ON f25_sfacts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
	WITH (base = f25_sfacts_col, unnest = 'doc.items', dims = 'out_k1, out_k2', element_enum = tag,
		  measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
		  list_lookup = 'entity_id -> f25_ents(id, kind) | f25_maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.fixed',
		  granularity = granule)
	WHERE deleted_at IS NULL;

CREATE TEMP TABLE _f25_seg AS
SELECT segments AS init_segs FROM sift.worker_state('f25_sfacts_pa');

DELETE FROM f25_sfacts WHERE entity_id = 10 AND id = (SELECT min(id) FROM f25_sfacts WHERE entity_id = 10);
VACUUM f25_sfacts;
DELETE FROM f25_sfacts WHERE entity_id = 26 AND id = (SELECT min(id) FROM f25_sfacts WHERE entity_id = 26);
VACUUM f25_sfacts;
DELETE FROM f25_sfacts WHERE entity_id = 42 AND id = (SELECT min(id) FROM f25_sfacts WHERE entity_id = 42);
VACUUM f25_sfacts;
DELETE FROM f25_sfacts WHERE entity_id = 58 AND id = (SELECT min(id) FROM f25_sfacts WHERE entity_id = 58);
VACUUM f25_sfacts;
SELECT NOT busy FROM sift.maintain('f25_sfacts_pa');

\set q_slice 'SELECT CASE WHEN jsonb_exists(f.doc,''fixed'') THEN x.k1 ELSE r.out_k1 END AS a, CASE WHEN jsonb_exists(f.doc,''fixed'') THEN x.k2 ELSE r.out_k2 END AS b, count(*) AS n FROM f25_sfacts f JOIN f25_ents e ON e.id = f.entity_id CROSS JOIN LATERAL jsonb_to_recordset(f.doc[''items'']) AS x(k1 text, k2 text, tag text, val float8) LEFT JOIN LATERAL (SELECT m.out_k1, m.out_k2 FROM f25_maps m WHERE coalesce(m.scope_ids,''{}''::int[]) = ''{}''::int[] AND m.out_k1 IS NOT NULL AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,''fixed'') LIMIT 1) r ON true WHERE f.deleted_at IS NULL AND x.val >= 6.0 GROUP BY 1, 2 ORDER BY 1, 2'

SELECT 'slice_coalesce',
	ws.segments <= s.init_segs * 2,
	(SELECT count(*) = 0 FROM sift.check('f25_sfacts_pa', true)),
	pg_temp.exact_parity(:'q_slice')
FROM _f25_seg s, sift.worker_state('f25_sfacts_pa') ws;

DROP TABLE _f25_seg, f25_sfacts, f25_maps, f25_ents, f25_facts;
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
