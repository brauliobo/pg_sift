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

CREATE TABLE f25mp_facts (
	id      bigint NOT NULL,
	ent_id  int    NOT NULL,
	dt      date   NOT NULL,
	val     int    NOT NULL
) WITH (autovacuum_enabled = off);

-- 1023 days in partition 1 (< 2024-01-01)
INSERT INTO f25mp_facts
SELECT d::bigint, 1 + (d % 4), DATE '2020-01-01' + (d - 1), d % 100
FROM generate_series(1, 1023) d;
VACUUM (FREEZE, ANALYZE) f25mp_facts;

CREATE INDEX f25mp_col ON f25mp_facts USING sift_col (id, ent_id, dt, val)
	WITH (key_order = 'dt, ent_id', time_slice = '1 day', preagg = 'off');

-- Split into 2 partitions: part 1 (< 2024-01-01) and part 2 (>= 2024-01-01)
SELECT sift._test_f2_split('f25mp_col', 1, NULL, (DATE '2024-01-01' - DATE '2000-01-01')::bigint) > 0 AS split_ok \g /dev/null

-- Insert into partition 2 FIRST (lower src_gen), then partition 1 SECOND (higher src_gen).
-- Leaf 0 ends at partition 1's higher src_gen; leaf 1 ends at partition 2's lower src_gen.
INSERT INTO f25mp_facts VALUES (200001, 1, DATE '2024-01-01', 10);
SELECT bool_or(sift._test_f2_slab_flush('f25mp_col', part_id, key_lo))
FROM sift._test_f2_partitions('f25mp_col') WHERE has_slab \g /dev/null
SELECT bool_and(c.done)
FROM sift._test_f2_partitions('f25mp_col') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('f25mp_col', part.part_id, part.key_lo) p
	WHERE p.level = 0
) g
CROSS JOIN LATERAL sift._test_f2_compact('f25mp_col', part.part_id, part.key_lo, g.ids) c
WHERE part.part_id = 2 AND g.ids IS NOT NULL \g /dev/null

INSERT INTO f25mp_facts VALUES (200002, 1, DATE '2023-12-31', 20);
SELECT bool_or(sift._test_f2_slab_flush('f25mp_col', part_id, key_lo))
FROM sift._test_f2_partitions('f25mp_col') WHERE has_slab \g /dev/null
SELECT bool_and(c.done)
FROM sift._test_f2_partitions('f25mp_col') part
CROSS JOIN LATERAL (
	SELECT array_agg(p.part_gen ORDER BY p.part_gen)::bigint[] AS ids
	FROM sift._test_f2_parts('f25mp_col', part.part_id, part.key_lo) p
	WHERE p.level = 0
) g
CROSS JOIN LATERAL sift._test_f2_compact('f25mp_col', part.part_id, part.key_lo, g.ids) c
WHERE part.part_id = 1 AND g.ids IS NOT NULL \g /dev/null

\set q_all 'SELECT ent_id, date_trunc(''month'', dt::timestamp) AS mo, sum(val), count(val) FROM f25mp_facts GROUP BY 1, 2 ORDER BY 1, 2'

-- 1. Format 2.4 gate: under format_version = '2.4', new derived index writes V3 (not V4)
SET sift.format_version = '2.4';
CREATE INDEX f25mp_pa_f24 ON f25mp_facts USING sift_preagg (ent_id, date_trunc('month', dt::timestamp))
	WITH (refresh = 'manual', measures = 'sum(val), count(val)');
SELECT 'f24_gate', NOT s.is_v4,
	(m.compat_flags & (1::bigint << 59)) = 0,
	(SELECT count(*) = 0 FROM sift.check('f25mp_pa_f24', true)),
	pg_temp.exact_parity(:'q_all')
FROM pg_temp.v4_state('f25mp_pa_f24') s,
	sift._test_f2_meta_caps('f25mp_pa_f24') m;
DROP INDEX f25mp_pa_f24;

-- 2. Format 2.5 multi-partition V4 EpochTree (part + granule granularity) with >= 2 leaf pages
--    and decreasing max_src_gen across partition boundaries: check=0, ready, 0/0 parity, 0 quarantine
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
CREATE INDEX f25mp_pa ON f25mp_facts USING sift_preagg (ent_id, date_trunc('month', dt::timestamp))
	WITH (refresh = 'manual', measures = 'sum(val), count(val)');
CREATE INDEX f25mp_pa_gran ON f25mp_facts USING sift_preagg (ent_id, date_trunc('month', dt::timestamp))
	WITH (granularity = 'granule', refresh = 'manual', measures = 'sum(val), count(val)');

SELECT 'v4_multipart_part', s.is_v4, s.ep_levels >= 2, s.ep_pages >= 3, s.has_digest, s.val_cnt = 1025,
	(m.compat_flags & (1::bigint << 59)) <> 0,
	st.state = 'ready',
	ix.state = 'ready',
	(SELECT count(*) = 0 FROM sift.check('f25mp_pa', true)),
	(SELECT count(*) = 0 FROM sift.quarantine),
	pg_temp.exact_parity(:'q_all')
FROM pg_temp.v4_state('f25mp_pa') s,
	sift._test_f2_meta_caps('f25mp_pa') m,
	sift.status('f25mp_pa') st,
	sift.indexes ix
WHERE ix.relation = 'f25mp_pa'::regclass;

SELECT 'v4_multipart_granule', s.is_v4, s.ep_levels >= 2, s.ep_pages >= 3, s.has_digest, s.val_cnt = 1025,
	(SELECT count(*) = 0 FROM sift.check('f25mp_pa_gran', true)),
	(SELECT count(*) = 0 FROM sift.quarantine),
	pg_temp.exact_parity(:'q_all')
FROM pg_temp.v4_state('f25mp_pa_gran') s;

-- 3. Multi-partition CoW EpochTree refresh under Format 2.5
UPDATE f25mp_facts SET val = val + 5 WHERE id = 200001;
VACUUM f25mp_facts;
SELECT 'v4_refresh_25', NOT busy,
	(SELECT count(*) = 0 FROM sift.check('f25mp_pa', true)),
	(SELECT count(*) = 0 FROM sift.quarantine),
	pg_temp.exact_parity(:'q_all')
FROM sift.maintain('f25mp_pa');

-- 4. Existing V4 EpochTree on disk stays readable/verifiable under format_version = '2.4'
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
SET sift.format_version = '2.4';
SELECT 'v4_read_under_24', s.is_v4, s.ep_levels >= 2,
	st.state = 'ready',
	(SELECT count(*) = 0 FROM sift.check('f25mp_pa', true)),
	pg_temp.exact_parity(:'q_all')
FROM pg_temp.v4_state('f25mp_pa') s,
	sift.status('f25mp_pa') st;

-- Refresh under format_version = '2.4' cleanly downgrades V4 -> V3 without reusing V4 blocks
UPDATE f25mp_facts SET val = val + 3 WHERE id = 200002;
VACUUM f25mp_facts;
SELECT NOT busy FROM sift.maintain('f25mp_col') \g /dev/null
SELECT NOT busy FROM sift.maintain('f25mp_pa') \g /dev/null
SELECT 'v4_to_v3_under_24', NOT s.is_v4,
	(m.compat_flags & (1::bigint << 59)) = 0,
	(SELECT count(*) = 0 FROM sift.check('f25mp_pa', true)),
	pg_temp.exact_parity(:'q_all')
FROM pg_temp.v4_state('f25mp_pa') s,
	sift._test_f2_meta_caps('f25mp_pa') m;

DROP TABLE f25mp_facts;
DROP EXTENSION pg_sift_test, pg_sift;
