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
DELETE FROM f25_facts WHERE dt = DATE '2024-01-01' + 519;
UPDATE f25_facts SET val = val + 7 WHERE id = (518 * 16 + 1);
VACUUM f25_facts;
SELECT NOT busy FROM sift.maintain('f25_preagg');
SELECT 'after_refresh', s.is_v4, s.has_digest, s.val_cnt = 519,
	(SELECT count(*) = 0 FROM sift.check('f25_preagg', true)),
	pg_temp.exact_parity(:'q_all')
FROM pg_temp.v4_state('f25_preagg') s;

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

DROP TABLE f25_facts;
DROP EXTENSION pg_sift_test, pg_sift;
