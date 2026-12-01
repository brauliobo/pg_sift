-- KLL sketch build on a part >= SIFT_AUX_KLL_MIN_ROWS (32768) must skip DATE/TIMESTAMP/TIMESTAMPTZ +/-infinity sentinels.
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;

CREATE TABLE events (
	id int8 PRIMARY KEY,
	d date,
	ts timestamp,
	tstz timestamptz,
	val text
) WITH (autovacuum_enabled = off);

INSERT INTO events
SELECT i,
	   CASE
			WHEN i % 1000 = 0 THEN 'infinity'::date
			WHEN i % 1000 = 1 THEN '-infinity'::date
			ELSE DATE '2020-01-01' + (i % 3650)::int
	   END,
	   CASE
			WHEN i % 1000 = 0 THEN 'infinity'::timestamp
			WHEN i % 1000 = 1 THEN '-infinity'::timestamp
			ELSE TIMESTAMP '2020-01-01' + (i % 100000) * interval '1 minute'
	   END,
	   CASE
			WHEN i % 1000 = 0 THEN 'infinity'::timestamptz
			WHEN i % 1000 = 1 THEN '-infinity'::timestamptz
			ELSE TIMESTAMPTZ '2020-01-01 00:00:00+00' + (i % 100000) * interval '1 minute'
	   END,
	   repeat(md5(i::text), 4)
FROM generate_series(1, 40000) i;

CREATE INDEX events_col ON events USING sift_col (id, d, ts, tstz, val) WITH (sketches = 'kll(d, ts, tstz)');

SELECT c.col,
	   sift.approx_quantiles('events_col', c.col, ARRAY[0, 1]) IS NOT DISTINCT FROM
	   sift.approx_quantiles('events_col', c.col, ARRAY[0, 1], 'true') AS same_extremes
FROM (VALUES ('d'), ('ts'), ('tstz')) c(col)
ORDER BY c.col;

DROP TABLE events;
DROP EXTENSION pg_sift;
