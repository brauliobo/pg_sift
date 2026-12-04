-- Day buckets of a scope summary whose parts lost rows since it was built: in a transaction that holds an xid the per-part delete deltas are not
-- cached, so the rows the snapshot does not see are read once for the span of the query and taken out of every day, not only the first one read
-- (col/f2/scope/over_dv.c). One entity, a row every 16 seconds: a granule holds a day and a half, so a read for one day would skip the others.
-- A query for the rows not gone (gone_at IS NULL, a sparse exclusion column) takes the gone rows out of the summary too: the read widens from the
-- first month asked to the next one, each part decoding its rows through a page of its own, never one the widening freed.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';
\ir test/common/sql/agg/scope/same.sql

CREATE TABLE memberships (group_id int NOT NULL, entity_id int NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE facts (id bigint NOT NULL, entity_id int NOT NULL, val int NOT NULL, at timestamptz NOT NULL, gone_at timestamptz) WITH (autovacuum_enabled = false);
INSERT INTO memberships VALUES (1, 1);
INSERT INTO facts SELECT g, 1, g % 10, timestamptz '2025-05-29' + g * interval '16 seconds', CASE WHEN g % 20 = 0 THEN timestamptz '2025-07-01' END FROM generate_series(1, 50000) g;
CREATE UNIQUE INDEX memberships_uq ON memberships (entity_id, group_id);
CREATE INDEX memberships_col ON memberships USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, val, at, gone_at)
	WITH (key_order = 'entity_id, at', scope = 'group_id: entity_id -> memberships(entity_id, group_id)', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) memberships, facts;
-- every third row from June 3 on goes
DELETE FROM facts WHERE at >= '2025-06-03' AND id % 3 = 0;

CREATE FUNCTION days(lo date, hi date, live bool DEFAULT false) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT date_trunc(''day'', f.at) AS day, count(*) AS n, sum(f.val) AS s FROM facts f JOIN memberships m ON m.entity_id = f.entity_id
		WHERE m.group_id = 1 AND f.at >= %L AND f.at < %L%s GROUP BY 1', lo, hi, CASE WHEN live THEN ' AND f.gone_at IS NULL' END)
$$;

BEGIN;
SELECT txid_current() > 0 AS holds_xid;
-- within one month, and across the end of May
SELECT scope_same(days('2025-06-01', '2025-06-06'));
SELECT scope_same(days('2025-05-30', '2025-06-06'));
-- the rows not gone, a month then across the end of May
SELECT scope_same(days('2025-06-01', '2025-06-06', true));
SELECT scope_same(days('2025-05-30', '2025-06-06', true));
COMMIT;

DROP TABLE facts, memberships;
DROP FUNCTION days(date, date, bool), scope_same(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
