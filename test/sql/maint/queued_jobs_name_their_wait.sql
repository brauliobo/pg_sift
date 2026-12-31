-- A queued maintenance job says why it waits now and until when, apart from how its last step ended: a refresh that gathers changes waits for its debounce deadline
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif
SET sift.async_maintenance = off;
CREATE TABLE events(id int PRIMARY KEY, category int, score int);
INSERT INTO events SELECT i, i % 8, i % 17 FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_col ON events USING sift_col(id, category, score) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SET client_min_messages = warning;
CREATE INDEX events_roll ON events USING sift_preagg(category) INCLUDE (score) WITH (granularity = 'granule', refresh = 'async', refresh_delay = 600000);
RESET client_min_messages;
SET sift.async_maintenance = on;
INSERT INTO events SELECT i, i % 8, i % 17 FROM generate_series(4097, 4224) i;

SELECT job, queued, blocker, blocked_until = next_run_at AS deadline_is_next_run, blocked_until > now() AS deadline_ahead,
	   last_skip, last_outcome, claims, committed_steps + idle_steps AS ended, first_due <= now() AS first_due_known
FROM sift_internal.maint_queue() WHERE relation = 'events_roll'::regclass;
SELECT o.next_run_at = q.next_run_at AS same_next_run
FROM sift_internal.rel_observability('events_roll'::regclass) o, sift_internal.maint_queue() q WHERE q.relation = 'events_roll'::regclass;
SELECT kind, job, blocker, blocked_until IS NOT NULL AS has_deadline FROM sift.activity() WHERE relation = 'events_roll'::regclass;

INSERT INTO events SELECT i, i % 8, i % 17 FROM generate_series(4225, 6144) i;
SET statement_timeout = '15s';
DO $$
BEGIN
    WHILE EXISTS (SELECT FROM sift_internal.maint_queue() WHERE relation = 'events_roll'::regclass AND job = 'derived_refresh') LOOP
        NULL;
    END LOOP;
END $$;
RESET statement_timeout;
SET sift.async_maintenance = off;
CREATE TEMP TABLE stock AS SELECT category, sum(score) AS s, count(*) AS n FROM events GROUP BY category;
SET sift.agg_force = on;
SELECT count(*) AS differing FROM (
	(SELECT category, sum(score), count(*) FROM events GROUP BY category EXCEPT SELECT * FROM stock)
	UNION ALL
	(SELECT * FROM stock EXCEPT SELECT category, sum(score), count(*) FROM events GROUP BY category)) d;
RESET sift.agg_force;
DROP TABLE stock;
DROP TABLE events;
DROP EXTENSION pg_sift;
