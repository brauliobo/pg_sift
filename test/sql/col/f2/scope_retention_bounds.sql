\set ECHO none
-- Regression test for scope incremental storage amplification:
--   1. Entity-month encoding preserves part_slot across COW pack/decode (no entry duplication / ~2x bloat)
--   2. COW span planning repacks <25%-live prior parts so tiny reused spans cannot pin large old parts
--   3. Exact query parity (including entity-month queries), MVCC snapshot isolation on revocation, and sift.check()
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS dblink;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE sr_members (
	port    int NOT NULL,
	bank    int NOT NULL,
	retired date
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX sr_active_pair ON sr_members (bank, port) WHERE retired IS NULL;
INSERT INTO sr_members SELECT i, i / 16, NULL FROM generate_series(0, 31) i;

CREATE TABLE sr_events (
	seq      int PRIMARY KEY,
	port     int,
	stamp    date,
	src      int,
	category int,
	zone     int,
	mode     int,
	payload  jsonb,
	retired  date
) WITH (autovacuum_enabled = false);
INSERT INTO sr_events
SELECT i, (i - 1) % 32, DATE '2010-01-01' + (i / 32) % 120,
       i % 7, i % 3, i % 11, i % 5,
       jsonb_build_object('x', i % 11, 'y', i % 9), NULL
FROM generate_series(1, 12288) i;
VACUUM (FREEZE, ANALYZE) sr_events, sr_members;

CREATE INDEX sr_stream ON sr_events USING sift_col (seq, port, stamp, src, category, zone, mode, payload, retired)
	WITH (key_order = 'port, stamp', paths = 'payload.* float8', preagg = 'basic');
CREATE INDEX sr_scope ON sr_events USING sift_scope (port, stamp)
	WITH (base = 'sr_stream', pairs = 'sr_members(port, bank) using sr_active_pair',
		dims = 'src, category, zone, mode', measures = 'src, payload.*: [6.0, 8.0]')
	WHERE retired IS NULL;

CREATE FUNCTION pg_temp.sr_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	diff bigint;
BEGIN
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE 'CREATE TEMP TABLE sr_exp ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_scan = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'CREATE TEMP TABLE sr_act ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO diff FROM (
		(TABLE sr_exp EXCEPT ALL TABLE sr_act)
		UNION ALL
		(TABLE sr_act EXCEPT ALL TABLE sr_exp)
	) d;
	DROP TABLE sr_exp, sr_act;
	RETURN diff = 0;
END $$;

CREATE FUNCTION pg_temp.sr_all_parity() RETURNS boolean LANGUAGE sql AS $$
	SELECT pg_temp.sr_parity(
		'SELECT src, count(*) AS n, sum(src) AS s FROM sr_events WHERE retired IS NULL AND port IN (SELECT port FROM sr_members WHERE bank = 0 AND retired IS NULL) GROUP BY src'
	) AND pg_temp.sr_parity(
		'SELECT src, count(*) AS n FROM sr_events WHERE retired IS NULL AND port = 0 AND stamp >= DATE ''2010-02-01'' AND stamp < DATE ''2010-05-01'' GROUP BY src'
	) AND pg_temp.sr_parity(
		'SELECT src, count(*) AS n FROM sr_events WHERE retired IS NULL AND port = 1 AND stamp >= DATE ''2010-02-01'' AND stamp < DATE ''2010-05-01'' GROUP BY src'
	)
$$;

CREATE TEMP TABLE sr_stats (
	phase     text,
	linked    bigint,
	em_linked bigint,
	em_packed bigint,
	em_raw    bigint,
	em_parts  int
);

CREATE FUNCTION pg_temp.sr_record(stage text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	INSERT INTO sr_stats
	SELECT stage,
	       s.bytes,
	       coalesce(sum(p.bytes) FILTER (WHERE p.kind = 'scope_entity_month'), 0),
	       e.entity_month_packed_bytes,
	       e.entity_month_raw_bytes,
	       count(*) FILTER (WHERE p.kind = 'scope_entity_month')
	FROM sift.space('sr_scope') s,
	     sift.scope_section_sizes('sr_scope') e,
	     sift.parts('sr_scope') p
	GROUP BY s.bytes, e.entity_month_packed_bytes, e.entity_month_raw_bytes;
END $$;

SELECT 'initial_parity', pg_temp.sr_all_parity();
SELECT pg_temp.sr_record('initial') IS NOT NULL AS rec_init \g /dev/null

-- Reversible single-row churn: insert -> update (date + new payload key) -> delete -> idle -> vacuum
INSERT INTO sr_events VALUES (-1, 1, DATE '2011-01-01', 1, 1, 1, 1, '{"x":7,"y":3}', NULL);
SELECT busy FROM sift.maintain('sr_stream') \g /dev/null
SELECT busy FROM sift.maintain('sr_scope') \g /dev/null
SELECT 'insert_parity', pg_temp.sr_all_parity();
SELECT pg_temp.sr_record('insert') IS NOT NULL AS rec_ins \g /dev/null

UPDATE sr_events SET stamp = DATE '2011-01-02', payload = '{"z":7}' WHERE seq = -1;
SELECT busy FROM sift.maintain('sr_stream') \g /dev/null
SELECT busy FROM sift.maintain('sr_scope') \g /dev/null
SELECT 'update_parity', pg_temp.sr_all_parity();
SELECT pg_temp.sr_record('update') IS NOT NULL AS rec_upd \g /dev/null

DELETE FROM sr_events WHERE seq = -1;
SELECT busy FROM sift.maintain('sr_stream') \g /dev/null
SELECT busy FROM sift.maintain('sr_scope') \g /dev/null
SELECT 'deleted_parity', pg_temp.sr_all_parity();
SELECT pg_temp.sr_record('deleted') IS NOT NULL AS rec_del \g /dev/null

SELECT txid_current() AS xid \g /dev/null
SELECT busy FROM sift.maintain('sr_scope') \g /dev/null
VACUUM (ANALYZE) sr_events;
SELECT txid_current() AS xid \g /dev/null
SELECT busy FROM sift.maintain('sr_scope') \g /dev/null
SELECT 'vacuum_parity', pg_temp.sr_all_parity();
SELECT pg_temp.sr_record('vacuum') IS NOT NULL AS rec_vac \g /dev/null

-- MVCC snapshot isolation across member revocation + scope refresh
SELECT dblink_connect('sr_reader', format('host=%s port=%s dbname=%s user=%s',
	current_setting('unix_socket_directories'), current_setting('port'), current_database(), current_user)) AS connected \g /dev/null
SELECT dblink_exec('sr_reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ') \g /dev/null
SELECT n AS snap_before FROM dblink('sr_reader',
	'SELECT count(*) FROM sr_events WHERE retired IS NULL AND port IN (SELECT port FROM sr_members WHERE bank = 0 AND retired IS NULL)'
) AS r(n bigint) \gset

UPDATE sr_members SET retired = DATE '2011-05-12' WHERE port = 1;
SELECT busy FROM sift.maintain('sr_scope') \g /dev/null
SELECT 'revoked_parity', pg_temp.sr_all_parity();
SELECT 'mvcc_old_snapshot',
       n = :snap_before
FROM dblink('sr_reader',
	'SELECT count(*) FROM sr_events WHERE retired IS NULL AND port IN (SELECT port FROM sr_members WHERE bank = 0 AND retired IS NULL)'
) AS r(n bigint);
SELECT dblink_exec('sr_reader', 'COMMIT') \g /dev/null
SELECT dblink_disconnect('sr_reader') \g /dev/null

UPDATE sr_members SET retired = NULL WHERE port = 1;
SELECT busy FROM sift.maintain('sr_scope') \g /dev/null
SELECT 'restored_parity', pg_temp.sr_all_parity();
SELECT pg_temp.sr_record('restored') IS NOT NULL AS rec_rest \g /dev/null

-- Integrity check before rebuild
SELECT 'check_stream', NOT EXISTS (SELECT FROM sift.check('sr_stream', true));
SELECT 'check_scope', NOT EXISTS (SELECT FROM sift.check('sr_scope', true));

REINDEX INDEX sr_scope;
SELECT pg_temp.sr_record('rebuilt') IS NOT NULL AS rec_reb \g /dev/null

-- Bounded live entity-month encoding and bounded retained-to-live linked bytes
SELECT 'em_encoding_bounded',
       v.em_raw > 0 AND v.em_raw = r.em_raw,
       v.em_packed > 0 AND v.em_packed * 100 <= r.em_packed * 115,
       u.em_raw * 100 <= r.em_raw * 110,
       u.em_packed * 100 <= r.em_packed * 115
FROM sr_stats v, sr_stats u, sr_stats r
WHERE v.phase = 'vacuum' AND u.phase = 'update' AND r.phase = 'rebuilt';

SELECT 'cow_retention_bounded',
       v.em_parts = 1,
       v.em_linked * 100 <= r.em_linked * 115,
       v.linked * 100 <= r.linked * 150,
       s.linked * 100 <= r.linked * 150
FROM sr_stats v, sr_stats s, sr_stats r
WHERE v.phase = 'vacuum' AND s.phase = 'restored' AND r.phase = 'rebuilt';

DROP TABLE sr_events, sr_members;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;
