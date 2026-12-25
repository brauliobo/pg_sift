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

CREATE FUNCTION pg_temp.clear_meta_flags(regclass, int8, int8) RETURNS void
AS '$libdir/pg_sift', 'sift_test_f2_clear_meta_flags' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.policy(regclass, int4, bool) RETURNS int4
AS '$libdir/pg_sift', 'sift_test_f2_policy' LANGUAGE C STRICT;

CREATE FUNCTION pg_temp.claim_route(regclass, int4, int8, int8) RETURNS int8[]
AS '$libdir/pg_sift', 'sift_test_f2_claim_route' LANGUAGE C;

CREATE TABLE f20_ts_facts (
	id  bigint NOT NULL,
	dt  date   NOT NULL,
	val int    NOT NULL
) WITH (autovacuum_enabled = off);

SET sift.format_version = '2.0';
CREATE INDEX f20_ts_col ON f20_ts_facts USING sift_col (id, dt, val)
	WITH (key_order = 'id, dt', time_slice = '1 day', preagg = 'off');
RESET sift.format_version;

-- Split past inline summary capacity so inline_len = 0, then clear SIFT_COMPAT_PACK_OWNERS (bit 23)
-- to reproduce a legacy Format 2.0 sift_col index lacking a packed ownership directory.
SELECT sift._test_f2_split_many('f20_ts_col', 1, NULL, 40, 2) > 0 AS split_ok \g /dev/null
SELECT pg_temp.clear_meta_flags('f20_ts_col', (1::int8 << 23), 0) \g /dev/null

INSERT INTO f20_ts_facts
SELECT i, DATE '2024-01-01' + (i - 1), i * 3
FROM generate_series(1, 128) i;
SELECT sift.promote('f20_ts_col') >= 0 AS promoted \g /dev/null

DELETE FROM f20_ts_facts WHERE id <= 64;
VACUUM f20_ts_facts;

SELECT 'legacy_f20_no_owners',
	f.major = 2 AND f.minor = 0,
	(m.compat_flags & (1::bigint << 23)) = 0
FROM sift.index_format('f20_ts_col') f,
	sift._test_f2_meta_caps('f20_ts_col') m;

-- tail_shrink scheduling (policy kind 8 = SIFT_MK_TAIL_SHRINK) and direct step execution
-- must skip cleanly without ERRCODE_FEATURE_NOT_SUPPORTED, and maint_due must not stick on tail_shrink.
SELECT 'tail_shrink_skipped',
	pg_temp.policy('f20_ts_col', 8, false) = 0,
	(pg_temp.claim_route('f20_ts_col', 8, 0, NULL))[1] = 0,
	NOT m.busy,
	st.maint_due IS DISTINCT FROM 'tail_shrink',
	(SELECT count(*) = 0 FROM sift.check('f20_ts_col', true)),
	(SELECT count(*) = 64 AND sum(val) = 18528 FROM f20_ts_facts)
FROM sift.maintain('f20_ts_col') m,
	sift.status('f20_ts_col') st;

DROP TABLE f20_ts_facts;
DROP EXTENSION pg_sift_test, pg_sift;
