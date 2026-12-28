-- Background derived_refresh must not be starved by a slow throttled compaction on its base index,
-- catching up cleanly in a bounded number of claims with exact GROUP BY answer parity against stock PostgreSQL.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;

CREATE FUNCTION wait_caught_up(idx regclass, seconds int) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	stop timestamptz := clock_timestamp() + make_interval(secs => seconds);
BEGIN
	WHILE clock_timestamp() < stop LOOP
		IF NOT EXISTS (SELECT FROM sift_internal.maint_queue() WHERE relation = idx AND job = 'derived_refresh') THEN RETURN true; END IF;
		PERFORM pg_sleep(0.02);
	END LOOP;
	RETURN false;
END $$;

-- Retry non-blocking sift.status() across brief AccessExclusiveLock tail-shrink truncation windows on the base or derived index.
CREATE FUNCTION status_unlocked(idx regclass) RETURNS TABLE (state text, maint_failures int) LANGUAGE plpgsql AS $$
DECLARE
	stop timestamptz := clock_timestamp() + interval '5 seconds';
	st text;
	mf int;
BEGIN
	LOOP
		SELECT s.state, s.maint_failures INTO st, mf FROM sift.status(idx) s;
		IF st IS DISTINCT FROM 'locked' OR clock_timestamp() >= stop THEN
			RETURN QUERY SELECT st, mf;
			RETURN;
		END IF;
		PERFORM pg_sleep(0.01);
	END LOOP;
END $$;

SET sift.async_maintenance = off;
CREATE TABLE dyc_items (id bigint, grp int, val int);
CREATE INDEX dyc_base ON dyc_items USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off');
CREATE INDEX dyc_preagg ON dyc_items USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'async');

DO $$ BEGIN
	FOR b IN 0 .. 11 LOOP
		INSERT INTO dyc_items SELECT b * 1000 + i, i % 500, i % 97 FROM generate_series(1, 1000) i;
		COMMIT;
	END LOOP;
END $$;

-- Slow base-index compaction pacing (per-index WAL bucket) so compact_l2 would nap if it did not yield.
ALTER INDEX dyc_base SET (maintenance_cost_delay = 100, maintenance_wal_rate = 64);

SET sift.async_maintenance = on;
-- Start compact_l2 (SIFT_MK_COMPACT_L2 = 11) on dyc_base and add a part the refresh, below its trigger, leaves queued:
-- the throttled compaction runs on under the statements up to the refresh below, which read the table and build an index on it.
SELECT sift._test_maint_enqueue('dyc_base'::regclass, 11) IN ('queued', 'coalesced', 'upgraded') AS compact_enqueued;
INSERT INTO dyc_items SELECT 12 * 1000 + i, i % 500, i % 97 FROM generate_series(1, 1000) i;

-- SQL answer parity against stock PostgreSQL while the compaction runs.
SET sift.enable_agg = off;
CREATE TEMP TABLE dyc_exp AS SELECT grp, sum(val) AS s, count(*) AS c FROM dyc_items GROUP BY grp;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SELECT count(*) AS diff_rows FROM (
	(SELECT grp, sum(val) AS s, count(*) AS c FROM dyc_items GROUP BY grp)
	EXCEPT ALL TABLE dyc_exp
) d;
SELECT count(*) AS check_issues FROM sift.check('dyc_preagg');

-- Status while derived index is behind its base exercises derived_dirty_exact.
SET sift.async_maintenance = off;
INSERT INTO dyc_items SELECT 13 * 1000 + i, i % 500, i % 97 FROM generate_series(1, 10) i;
SELECT state, maint_failures FROM status_unlocked('dyc_preagg');

-- explain_why against an unpopulated derived preagg exercises sift_derived_note_unusable.
CREATE INDEX dyc_preagg_async ON dyc_items USING sift_preagg (grp) INCLUDE (val)
	WITH (granularity = 'part', refresh = 'manual', populate = 'async');
SELECT bool_or(NOT used) AS saw_unusable
FROM sift.explain_why('SELECT grp, sum(val), count(*) FROM dyc_items GROUP BY grp')
WHERE arm = 'sift_preagg';
SELECT state FROM status_unlocked('dyc_preagg_async');
DROP INDEX dyc_preagg_async;

-- Make the refresh due and start the compaction again: one more part refreshes in a few claims even though compaction
-- of the base runs and preempts it, and the end-to-end answer matches stock PostgreSQL.
SET sift.async_maintenance = on;
ALTER INDEX dyc_preagg SET (refresh_threshold = 1, refresh_delay = 0);
SELECT sift._test_maint_enqueue('dyc_base'::regclass, 11) IN ('queued', 'coalesced', 'upgraded') AS compact_requeued;
SELECT sift._test_maint_rel_stats('dyc_preagg', true, 'derived_refresh') IS NOT NULL AS watching;
INSERT INTO dyc_items SELECT 14 * 1000 + i, i % 500, i % 97 FROM generate_series(1, 1000) i;

SELECT wait_caught_up('dyc_preagg'::regclass, 15) AS derived_caught_up;
SELECT state, maint_failures FROM status_unlocked('dyc_preagg');
SELECT attempts BETWEEN 1 AND 4 AS bounded_claims FROM sift._test_maint_rel_stats('dyc_preagg', false, 'derived_refresh');

SET sift.enable_agg = off;
CREATE TEMP TABLE dyc_exp_caught_up AS SELECT grp, sum(val) AS s, count(*) AS c FROM dyc_items GROUP BY grp;
SET sift.enable_agg = on;
SELECT count(*) AS diff_rows FROM (
	(SELECT grp, sum(val) AS s, count(*) AS c FROM dyc_items GROUP BY grp)
	EXCEPT ALL TABLE dyc_exp_caught_up
) d;
SELECT count(*) AS check_issues FROM sift.check('dyc_preagg');

ALTER INDEX dyc_base RESET (maintenance_cost_delay, maintenance_wal_rate);
DROP TABLE dyc_exp, dyc_exp_caught_up, dyc_items;
DROP FUNCTION wait_caught_up(regclass, int), status_unlocked(regclass);
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
