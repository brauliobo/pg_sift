\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '1MB';
SET sift.vacuum_rewrite_limit = 0;

-- 1. Multi-quantum resumable scope build: distinguish checkpoint/more/building from publish/done/ready
CREATE TABLE ports (bank int NOT NULL, port int NOT NULL, tomb date);
CREATE UNIQUE INDEX ports_by_bank ON ports (bank, port) WHERE tomb IS NULL;
CREATE INDEX ports_by_port ON ports (port, bank) WHERE tomb IS NULL;
INSERT INTO ports SELECT i / 32, i, NULL FROM generate_series(0, 1023) i;

CREATE TABLE samples (id int, port int, stamp date, source int, amp int, payload text, tomb date);
CREATE INDEX samples_col ON samples USING sift_col (id, port, stamp, source, amp, payload, tomb)
	WITH (key_order = 'port, stamp', preagg = 'basic', track_changes = 'ctid');
SELECT 'split', sift._test_f2_split_many('samples_col', 1, NULL, 7, 128) = 7;
INSERT INTO samples
SELECT i, (i / 64) % 1024, DATE '2010-01-01' + i % 64, i % 5, i % 11,
	md5(i::text) || md5((-i)::text),
	CASE WHEN i % 17 = 0 THEN DATE '2010-02-02' END
-- 65,536 rows across 8 parts (~2.1 MiB) exceeds the 1 MiB quantum cap to force a 3-step resumable build.
FROM generate_series(0, 65535) i;
VACUUM (FREEZE, ANALYZE) samples, ports;

CREATE INDEX by_team_async ON samples USING sift_scope (port, stamp)
	WITH (base = 'samples_col', pairs = 'ports(port, bank) using ports_by_bank',
		dims = 'source', measures = 'amp', populate = 'async', refresh = 'manual')
	WHERE tomb IS NULL;

SELECT 'initial_parts', count(*) = 8 FROM sift.parts('samples_col');

SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;
SELECT $$SELECT source, count(*), sum(amp) FROM samples WHERE tomb IS NULL AND port IN
	(SELECT port FROM ports WHERE bank = 31 AND tomb IS NULL) GROUP BY source$$ AS q \gset
CREATE TEMP TABLE oracle AS :q;
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;

CREATE TEMP TABLE steps (
	id int,
	busy bool,
	outcome text,
	state text,
	bytes bigint,
	stats int,
	scope_used bool,
	diff int,
	saw_checkpoint bool,
	saw_publish bool,
	scan_rows bigint,
	published bigint,
	remaining bigint,
	quanta bigint
);

CREATE FUNCTION pg_temp.probe(n int, q text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	m record;
	u record;
	plan jsonb;
	quanta bigint;
BEGIN
	PERFORM sift._test_mem_highwater(true);
	SELECT * INTO m FROM sift.maintain('by_team_async');
	SELECT coalesce((SELECT max(begins) FROM sift._test_mem_highwater(false)
		WHERE scope = 'scope_refresh' AND begins > 0), 0) INTO quanta;
	SELECT
		coalesce(bool_or(phase_id = 'checkpoint'), false) AS saw_checkpoint,
		coalesce(bool_or(phase_id = 'publish'), false) AS saw_publish,
		coalesce(max(total) FILTER (WHERE phase_id = 'scan' AND resource_id = 'rows.done'), 0) AS scan_rows,
		max(total) FILTER (WHERE resource_id = 'inputs.published') AS published,
		max(total) FILTER (WHERE resource_id = 'inputs.remaining') AS remaining
	INTO u
	FROM sift.resource_usage()
	WHERE source = 'last' AND scope = 'aggregate';
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE observed AS ' || q INTO plan;
	INSERT INTO steps
	SELECT n, m.busy, m.status, s.state, s.data_bytes,
		(SELECT count(*) FROM sift.scope_stats('by_team_async')),
		jsonb_path_exists(plan, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")'),
		(SELECT count(*) FROM ((TABLE observed EXCEPT ALL TABLE oracle) UNION ALL (TABLE oracle EXCEPT ALL TABLE observed)) d),
		u.saw_checkpoint, u.saw_publish, u.scan_rows, u.published, u.remaining,
		quanta
	FROM sift.status('by_team_async') s;
	DROP TABLE observed;
END $$;

SELECT format('SELECT pg_temp.probe(%s, %L)', i, :'q') FROM generate_series(1, 5) i ORDER BY i \gexec

-- be5d9a3b09: synchronous maintain loops derived_step until done; observe internal quanta via scope_refresh begins.
SELECT 'multi_quantum_progress',
	count(*) = 5 AS ran_all,
	bool_and(NOT busy AND diff = 0) AS parity_ok,
	max(quanta) >= 2 AS multi_step,
	bool_and(
		CASE WHEN outcome = 'more' THEN
			state = 'building' AND bytes > 0 AND stats = 0 AND NOT scope_used
			AND saw_checkpoint AND NOT saw_publish
			AND scan_rows > 0 AND published > 0 AND remaining > 0
			AND published + remaining = 8
		ELSE
			state = 'ready' AND bytes > 0 AND stats = 1 AND scope_used
			AND NOT saw_checkpoint
		END
	) AS state_distinction_ok,
	count(*) FILTER (WHERE outcome = 'done' AND saw_publish AND scan_rows > 0 AND published = 8 AND remaining = 0) = 1 AS final_publish_ok,
	count(*) FILTER (WHERE outcome = 'done' AND NOT saw_publish AND NOT saw_checkpoint) >= 1 AS noop_ok
FROM steps;

SELECT 'monotonic_inputs',
	coalesce(bool_and(published > prev_pub AND remaining < prev_rem), true)
FROM (
	SELECT published, remaining,
		lag(published) OVER (ORDER BY id) AS prev_pub,
		lag(remaining) OVER (ORDER BY id) AS prev_rem
	FROM steps
	WHERE published IS NOT NULL
) s
WHERE prev_pub IS NOT NULL;

DROP TABLE steps, oracle;
DROP INDEX by_team_async;

-- 2. One-hop + two-hop with direct overlap, revocation, and move parity
SET maintenance_work_mem = '32MB';
CREATE TABLE grants (grp int NOT NULL, port int, bank int, tomb date);
CREATE INDEX grants_d ON grants (port, grp) WHERE tomb IS NULL;
CREATE INDEX grants_g ON grants (bank, grp) WHERE tomb IS NULL;
INSERT INTO grants SELECT k + i * 4, NULL, i, NULL FROM generate_series(0, 31) i CROSS JOIN generate_series(1, 4) k;
INSERT INTO grants SELECT 1, 0, NULL, NULL;
CREATE INDEX ports_log ON ports USING sift_col (bank, port) WITH (track_changes = 'ctid');
CREATE INDEX grants_log ON grants USING sift_col (grp, port, bank) WITH (track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) ports, grants;

CREATE INDEX by_team ON samples USING sift_scope (port, stamp)
	WITH (base = 'samples_col', pairs = 'ports(port, bank) using ports_by_bank',
		dims = 'source', measures = 'amp', refresh = 'manual')
	WHERE tomb IS NULL;
CREATE INDEX by_grp ON samples USING sift_scope (port, stamp)
	WITH (base = 'samples_col',
		pairs = 'grants(port, grp) using grants_d | grants(bank, grp) using grants_g via ports(bank, port) using ports_by_bank',
		dims = 'source', measures = 'amp', refresh = 'manual')
	WHERE tomb IS NULL;

CREATE VIEW group_ports AS
	SELECT port, grp FROM grants WHERE tomb IS NULL AND port IS NOT NULL
	UNION
	SELECT p.port, a.grp FROM grants a JOIN ports p USING (bank) WHERE a.tomb IS NULL AND p.tomb IS NULL;

CREATE TEMP TABLE obs (stage text, target text, used_scope bool, diff int, matched bigint);
CREATE TEMP TABLE ref_trace (stage text, target text, mode text, full_builds bigint);

CREATE FUNCTION pg_temp.check_delta(stage text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	target text;
	q text;
	j jsonb;
	delta int;
	n bigint;
BEGIN
	FOREACH target IN ARRAY ARRAY['by_team', 'by_grp', 'overlap'] LOOP
		q := 'SELECT source, count(*) n, sum(amp) FROM samples WHERE tomb IS NULL AND port IN (' ||
			CASE target
				WHEN 'by_team' THEN 'SELECT port FROM ports WHERE bank = 0 AND tomb IS NULL'
				WHEN 'by_grp' THEN 'SELECT port FROM group_ports WHERE grp = 1'
				ELSE 'SELECT port FROM group_ports WHERE grp IN (1, 2)'
			END || ') GROUP BY source';
		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_scan = off;
		SET LOCAL sift.enable_col_scan = off;
		EXECUTE 'CREATE TEMP TABLE oracle AS ' || q;
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.enable_scan = on;
		SET LOCAL sift.enable_col_scan = on;
		EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE observed AS ' || q INTO j;
		SELECT count(*) INTO delta FROM ((TABLE observed EXCEPT ALL TABLE oracle) UNION ALL (TABLE oracle EXCEPT ALL TABLE observed)) d;
		SELECT sum(o.n) INTO n FROM observed o;
		INSERT INTO obs VALUES (stage, target,
			jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")'),
			delta, n);
		DROP TABLE observed, oracle;
	END LOOP;
END $$;

CREATE FUNCTION pg_temp.do_refresh(stage text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
	idx regclass;
BEGIN
	FOREACH idx IN ARRAY ARRAY['by_team'::regclass, 'by_grp'::regclass] LOOP
		PERFORM sift._test_f2_scope_build_stats(true);
		PERFORM sift.maintain(idx);
		INSERT INTO ref_trace
		SELECT stage, idx::text, b.last_mode, b.full
		FROM sift._test_f2_scope_build_stats(false) b;
	END LOOP;
END $$;

SELECT pg_temp.check_delta('initial') AS _ \gset
SELECT pg_temp.do_refresh('noop') AS _ \gset
INSERT INTO ports VALUES (0, 200, NULL);
SELECT pg_temp.check_delta('add_dirty') AS _ \gset
SELECT pg_temp.do_refresh('add') AS _ \gset
SELECT pg_temp.check_delta('add_clean') AS _ \gset
UPDATE ports SET tomb = DATE '2010-08-01' WHERE port = 0 AND bank = 0;
SELECT pg_temp.check_delta('revoke_dirty') AS _ \gset
SELECT pg_temp.do_refresh('revoke') AS _ \gset
SELECT pg_temp.check_delta('revoke_clean') AS _ \gset
UPDATE grants SET bank = 1 WHERE grp = 1 AND bank = 0;
SELECT pg_temp.check_delta('move_dirty') AS _ \gset
SELECT pg_temp.do_refresh('move') AS _ \gset
SELECT pg_temp.check_delta('move_clean') AS _ \gset

SELECT 'delta_parity',
	count(*) = 21 AS all_obs,
	bool_and(diff = 0 AND matched > 0) AS exact_parity,
	bool_and(used_scope OR target = 'overlap') AS single_key_uses_scope,
	(SELECT matched FROM obs WHERE stage = 'revoke_clean' AND target = 'by_grp') =
		(SELECT matched FROM obs WHERE stage = 'add_clean' AND target = 'by_grp') AS direct_grant_survives_revoke,
	(SELECT matched FROM obs WHERE stage = 'move_clean' AND target = 'overlap') >
		(SELECT matched FROM obs WHERE stage = 'revoke_clean' AND target = 'overlap') AS move_expands_overlap
FROM obs;

SELECT 'delta_refresh_reuse',
	count(*) = 8 AS all_refreshes,
	bool_and(full_builds = 0) AS no_full_rebuilds,
	bool_and(stage <> 'noop' OR mode = 'none') AS noop_is_none,
	bool_and(NOT (stage = 'move' AND target = 'by_team') OR mode = 'none') AS team_unaffected_by_grant_move
FROM ref_trace;

DROP TABLE obs, ref_trace;
DROP VIEW group_ports;
DROP TABLE samples, grants, ports;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
