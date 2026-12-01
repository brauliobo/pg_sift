-- Regression test for periodic calendar DST clock cuts UAF and silent row-drop on fall-back DST.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET TimeZone = 'America/New_York';

CREATE TABLE events (id int NOT NULL, ts timestamptz NOT NULL, v int NOT NULL);
INSERT INTO events
SELECT g, timestamptz '2024-11-01 00:00:00 America/New_York' + (g - 1) * interval '10 seconds', g % 100
FROM generate_series(1, 43200) g;
CREATE INDEX events_col ON events USING sift_col (id, ts, v);
VACUUM (FREEZE, ANALYZE) events;

CREATE FUNCTION uses_sift_agg(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift Aggregate\)' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

CREATE FUNCTION same_agg(q text) RETURNS TABLE(sift_cnt bigint, sift_sum bigint, pg_cnt bigint, pg_sum bigint, same bool) LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.agg_force', 'on', true);
	EXECUTE q INTO sift_cnt, sift_sum;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.agg_force', 'off', true);
	EXECUTE q INTO pg_cnt, pg_sum;
	same := (sift_cnt IS NOT DISTINCT FROM pg_cnt) AND (sift_sum IS NOT DISTINCT FROM pg_sum);
	RETURN NEXT;
END $$;

SELECT uses_sift_agg('SELECT count(*), sum(v) FROM events WHERE extract(hour FROM ts) = 1') AS hour_uses_sift,
       uses_sift_agg('SELECT count(*), sum(v) FROM events WHERE to_char(ts, ''HH24'') = ''01''') AS to_char_uses_sift;

SELECT * FROM same_agg('SELECT count(*), sum(v) FROM events WHERE extract(hour FROM ts) = 1');
SELECT * FROM same_agg('SELECT count(*), sum(v) FROM events WHERE to_char(ts, ''HH24'') = ''01''');
SELECT * FROM same_agg('SELECT count(*), sum(v) FROM events WHERE extract(hour FROM ts) = 1 AND ts >= ''2024-11-03 00:00:00 America/New_York'' AND ts < ''2024-11-04 00:00:00 America/New_York''');
SELECT * FROM same_agg('SELECT count(*), sum(v) FROM events WHERE to_char(ts, ''HH24'') = ''01'' AND ts >= ''2024-11-03 00:00:00 America/New_York'' AND ts < ''2024-11-04 00:00:00 America/New_York''');

DROP FUNCTION uses_sift_agg(text), same_agg(text);
DROP TABLE events;
DROP EXTENSION pg_sift;
