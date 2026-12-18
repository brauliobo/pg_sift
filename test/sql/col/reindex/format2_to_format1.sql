-- REINDEX of an existing Format 2 sift_col index when the build routes to Format 1
-- (e.g. a scope pair journal rebuilt in Format 1, or a Format 1 build with sift.col_build_source = auto):
-- the Format 1 from-index chooser must not open a Format 2 replaced file with the Format 1 metapage reader.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = on;

CREATE TABLE f2f1_pairs (
	member_id int NOT NULL,
	scope_id int NOT NULL,
	PRIMARY KEY (member_id, scope_id)
) WITH (autovacuum_enabled = false);
INSERT INTO f2f1_pairs
SELECT m, 1 + (m * 5 + j * 3) % 8
FROM generate_series(1, 200) m, generate_series(0, m % 2) j
ON CONFLICT DO NOTHING;
VACUUM (FREEZE, ANALYZE) f2f1_pairs;

CREATE TABLE f2f1_facts (
	id int PRIMARY KEY,
	member_id int NOT NULL,
	event_date date NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO f2f1_facts
SELECT i, 1 + (i * 37) % 200, date '2026-01-01' + (i % 60), i % 10
FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) f2f1_facts;

-- Build a Format 2 sift_col index with track_changes = 'ctid'.
SET sift.test_create_format1 = off;
CREATE INDEX f2f1_pairs_journal ON f2f1_pairs USING sift_col (member_id, scope_id)
	WITH (track_changes = 'ctid');
SELECT format_major FROM sift.status('f2f1_pairs_journal');

-- REINDEX routing to Format 1 with the release-default build source (auto) must fall back to the heap
-- instead of failing with "uses on-disk format 2.x, newer than this pg_sift supports".
SET sift.col_build_source = auto;
SET sift.test_create_format1 = on;
REINDEX INDEX f2f1_pairs_journal;
SET sift.test_create_format1 = off;
SELECT format_major FROM sift.status('f2f1_pairs_journal');

-- Now attach a Format 2 sift_scope index that adopts the Format 1 journal, reindex the journal again
-- (now Format 1 -> Format 1 via scope-journal routing), and verify query parity against PostgreSQL.
CREATE INDEX f2f1_facts_col ON f2f1_facts USING sift_col (id, member_id, event_date, val)
	WITH (track_changes = 'ctid', preagg = 'off');
CREATE INDEX f2f1_facts_scope ON f2f1_facts USING sift_scope (member_id, event_date)
	WITH (pairs = 'f2f1_pairs(member_id, scope_id)', measures = 'val');

REINDEX INDEX f2f1_pairs_journal;
SELECT format_major FROM sift.status('f2f1_pairs_journal');

CREATE FUNCTION f2f1_same() RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SELECT md5(json_agg(t)::text) INTO a FROM (
		SELECT k, count(*), sum(val)
		FROM generate_series(1, 8) k,
		LATERAL (
			SELECT f.val FROM f2f1_facts f
			WHERE f.member_id IN (SELECT member_id FROM f2f1_pairs WHERE scope_id = k)
		) x
		GROUP BY k ORDER BY k
	) t;
	SET LOCAL sift.enable_agg = off;
	SELECT md5(json_agg(t)::text) INTO b FROM (
		SELECT k, count(*), sum(val)
		FROM generate_series(1, 8) k,
		LATERAL (
			SELECT f.val FROM f2f1_facts f
			WHERE f.member_id IN (SELECT member_id FROM f2f1_pairs WHERE scope_id = k)
		) x
		GROUP BY k ORDER BY k
	) t;
	RETURN a = b;
END $$;

SELECT f2f1_same() AS parity_after_reindex;

INSERT INTO f2f1_pairs VALUES (1, 8) ON CONFLICT DO NOTHING;
DELETE FROM f2f1_pairs WHERE member_id = 2 AND scope_id = 1;
SELECT f2f1_same() AS parity_after_dml;

DROP FUNCTION f2f1_same();
DROP TABLE f2f1_facts, f2f1_pairs CASCADE;
