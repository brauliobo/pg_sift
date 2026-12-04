-- Day buckets of a scope summary over several months read each day block of a month once, its excluded rows (gone_at, a sparse exclusion column) too, and
-- walk the rows the snapshot adds or no longer sees once for the whole span, each into its day (col/f2/agg/scope/run_time.c, col/f2/scope/over_days.c):
-- settled, after deletes, updates and inserts (some of a NULL time) and inside the transaction that made them. Month buckets of a key whose pairs a
-- transaction edited read the parts for the members it gained a batch at a time, not one member a scan. Each answer is the heap's (sift.enable_agg off).
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';
\ir test/common/sql/agg/scope/same.sql

CREATE TABLE memberships (group_id int NOT NULL, entity_id int NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE facts (id bigint NOT NULL, entity_id int NOT NULL, val int NOT NULL, at timestamptz, gone_at timestamptz) WITH (autovacuum_enabled = false);
INSERT INTO memberships SELECT 1 + e % 2, e FROM generate_series(1, 1400) e;
INSERT INTO facts SELECT g, 1 + g % 1400, g % 97, CASE WHEN g % 211 <> 0 THEN timestamptz '2025-01-03' + (g % 113) * interval '1 day' + (g % 1440) * interval '1 minute' END,
	CASE WHEN g % 17 = 0 THEN timestamptz '2025-06-01' END
FROM generate_series(1, 48000) g;
CREATE UNIQUE INDEX memberships_uq ON memberships (entity_id, group_id);
CREATE INDEX memberships_col ON memberships USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, val, at, gone_at)
	WITH (key_order = 'entity_id, at', scope = 'group_id: entity_id -> memberships(entity_id, group_id)', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) memberships, facts;

CREATE FUNCTION days(lo date, hi date) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT date_trunc(''day'', f.at) AS day, count(*) AS n, sum(f.val) AS s, min(f.val) AS lo, max(f.val) AS hi, avg(f.val) AS a
		FROM facts f JOIN memberships m ON m.entity_id = f.entity_id WHERE m.group_id = 1%s GROUP BY 1',
		CASE WHEN lo IS NOT NULL THEN format(' AND f.at >= %L AND f.at < %L', lo, hi) END)
$$;
CREATE FUNCTION months(grp int) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT date_trunc(''month'', f.at) AS month, count(*) AS n, sum(f.val) AS s FROM facts f JOIN memberships m ON m.entity_id = f.entity_id
		WHERE m.group_id = %s AND f.at >= ''2025-01-01'' AND f.at < ''2025-06-01'' GROUP BY 1', grp)
$$;

-- settled: three months and a half, the first and last days cut by the window, then every day of the data (no NULL time in the window)
SELECT scope_same(days('2025-01-15', '2025-04-20'));
SELECT scope_same(days('2025-01-01', '2025-05-01'));
SELECT scope_same(months(1));

-- a few members lose rows, move rows to another day and gain rows, a few of them of a NULL time
DELETE FROM facts WHERE entity_id IN (2, 4, 6) AND id % 7 = 0;
UPDATE facts SET at = at + interval '3 days', val = val + 1 WHERE entity_id IN (8, 10) AND id % 5 = 0;
INSERT INTO facts SELECT 200000 + g, 2 * (1 + g % 6), g % 13, CASE WHEN g % 50 <> 0 THEN timestamptz '2025-01-10' + (g % 90) * interval '1 day' END, NULL
FROM generate_series(1, 300) g;
SELECT scope_same(days('2025-01-15', '2025-04-20'));
SELECT scope_same(days('2025-01-01', '2025-05-01'));

-- the same inside the transaction that changes them, which keeps an xid
BEGIN;
SELECT txid_current() > 0 AS holds_xid;
DELETE FROM facts WHERE entity_id IN (12, 14) AND id % 3 = 0;
UPDATE facts SET at = at - interval '2 days', val = val + 2 WHERE entity_id = 16;
INSERT INTO facts SELECT 300000 + g, 18, g % 11, CASE WHEN g % 40 <> 0 THEN timestamptz '2025-01-20' + (g % 60) * interval '1 day' END, NULL
FROM generate_series(1, 200) g;
SELECT scope_same(days('2025-01-15', '2025-04-20'));
SELECT scope_same(days('2025-01-01', '2025-05-01'));
ROLLBACK;

-- a group of 700 members gains 40 and the other loses 20: month buckets read the parts of the members gained a batch at a time, not one a scan
INSERT INTO memberships SELECT 1, e FROM generate_series(1, 79, 2) e;
DELETE FROM memberships WHERE group_id = 2 AND entity_id < 40;
SELECT scope_same(months(1));
SELECT scope_same(months(2));
SELECT scope_same(days('2025-01-15', '2025-04-20'));

DROP TABLE facts, memberships;
DROP FUNCTION days(date, date), months(int), scope_same(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
