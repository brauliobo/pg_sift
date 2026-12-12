-- merge_fanin: segments of a tier that trigger a merge (default 4, 2 to 32), read at merge time: ALTER INDEX, no REINDEX.
SET enable_seqscan = off;
CREATE TABLE mf (id serial, body text) WITH (autovacuum_enabled = off);
INSERT INTO mf (body) SELECT 'k' || (i % 7) || ' g' || (i % 1000) || ' common' FROM generate_series(1, 6000) i;

-- range
CREATE INDEX mf_idx ON mf USING sift (body) WITH (build_segments = 24);
SELECT reloptions FROM pg_class WHERE relname = 'mf_idx';
ALTER INDEX mf_idx SET (merge_fanin = 1);
ALTER INDEX mf_idx SET (merge_fanin = 33);
ALTER INDEX mf_idx SET (merge_fanin = 2);
ALTER INDEX mf_idx SET (merge_fanin = 32);
ALTER INDEX mf_idx RESET (merge_fanin);

-- the default (4) merges 24 segments of a tier in three steps of 8 and leaves 3; 32 waits for 32 of a tier; 2 merges down to one
SELECT count(*) AS built FROM sift.segments('mf_idx');
SELECT sift.merge('mf_idx') AS merges_default;
SELECT count(*) AS segments FROM sift.segments('mf_idx');
DROP INDEX mf_idx;
CREATE INDEX mf_idx ON mf USING sift (body) WITH (build_segments = 24, merge_fanin = 32);
SELECT sift.merge('mf_idx') AS merges_32;
SELECT count(*) AS segments FROM sift.segments('mf_idx');
ALTER INDEX mf_idx SET (merge_fanin = 2);
SELECT sift.merge('mf_idx') AS merges_2;
SELECT count(*) AS segments FROM sift.segments('mf_idx');
SELECT count(*) AS hits FROM mf WHERE body @@> 'common';
SELECT sift.verify('mf_idx', true);
DROP INDEX mf_idx;

-- every fanin in range leaves the index within the policy's bounds: fewer than fanin segments (all of one tier here), and never
-- more directory entries than the policy tolerates, greatest(32, 2 * fanin), which is below the 112 where inserters make room
CREATE TEMP TABLE sweep (fanin int, built int, merges int, segments int, hits bigint);
DO $$
DECLARE f int; m int; s int; b int; h bigint;
BEGIN
	FOR f IN 2..32 LOOP
		EXECUTE format('CREATE INDEX mf_sweep ON mf USING sift (body) WITH (build_segments = 64, merge_fanin = %s)', f);
		SELECT count(*) INTO b FROM sift.segments('mf_sweep');
		m := sift.merge('mf_sweep');
		SELECT count(*) INTO s FROM sift.segments('mf_sweep');
		SELECT count(*) INTO h FROM mf WHERE body @@> 'common';
		PERFORM sift.verify('mf_sweep', true);
		INSERT INTO sweep VALUES (f, b, m, s, h);
		DROP INDEX mf_sweep;
	END LOOP;
END $$;
SELECT count(*) AS fanins, bool_and(segments < fanin) AS settled, bool_and(segments <= greatest(32, 2 * fanin)) AS bounded,
	bool_and(segments < 112) AS room, bool_and(hits = 6000) AS complete, min(built) AS built_min FROM sweep;
SELECT fanin, built, merges, segments FROM sweep WHERE fanin IN (2, 3, 8, 16, 17, 31, 32) ORDER BY fanin;
DROP TABLE mf;

\pset format unaligned
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET maintenance_work_mem = '8MB';
SET enable_bitmapscan = off;
CREATE EXTENSION pg_sift_test;
CREATE TABLE policy_docs (id int, body text, pad text STORAGE PLAIN) WITH (autovacuum_enabled = off);
CREATE FUNCTION pg_temp.ranked() RETURNS TABLE (pos bigint, id int, score real) LANGUAGE sql AS $$
	SELECT row_number() OVER (ORDER BY score DESC, id), id, score
	FROM (SELECT id, sift.score(ctid) AS score FROM policy_docs WHERE body @@> 'common' ORDER BY sift.score(ctid) DESC, id) d
$$;
CREATE FUNCTION pg_temp.policy_test(m int, cap int DEFAULT 4, forced bool DEFAULT false, base_kb int DEFAULT 4096)
RETURNS int LANGUAGE plpgsql AS $$
DECLARE
	a int;
	w record;
	built int;
	remaining int;
BEGIN
	CREATE INDEX policy_serial ON policy_docs USING sift (body) WITH (build_segments = 1);
	CREATE TEMP TABLE serial_scores AS SELECT * FROM pg_temp.ranked();
	DROP INDEX policy_serial;
	EXECUTE format('CREATE INDEX policy_idx ON policy_docs USING sift (body)
		WITH (build_segments = %s, merge_fanin = 2, write_buffer_limit = %s)', m, base_kb);
	SELECT count(*) INTO built FROM sift.segments('policy_idx') WHERE kind = 'immutable' AND bytes < 2048 * base_kb;
	IF built <> m OR pg_relation_size('policy_docs') < m * 8192 THEN RAISE EXCEPTION 'built % of %', built, m; END IF;
	PERFORM sift._test_merge_work(true);
	a := sift.merge('policy_idx', forced);
	SELECT * INTO w FROM sift._test_merge_work(false);
	SELECT count(*) INTO remaining FROM sift.segments('policy_idx') WHERE kind = 'immutable';
	IF w.loads <> 1 OR w.visits <> m OR w.orderings <> 1 OR w.workspace NOT BETWEEN 1 AND 131072
		OR w.hits + w.reads = 0 OR w.temp_reads + w.temp_writes + w.wal <> 0
		OR w.comparisons NOT BETWEEN 1 AND (m + 5 * w.publications) * (2 * ceil(log(2, m + 1)) + 4)
		OR w.additions <> m + w.publications OR w.removals <> w.additions - remaining
		OR w.removals > cap * w.publications OR w.max_inputs <> cap OR w.rechecks <> w.publications
		OR w.recycles <> w.publications OR a < 1 OR (forced AND (a <> 1 OR remaining <> 1))
		OR (NOT forced AND (a <> w.publications OR (m > 4 AND a < 2))) THEN
		RAISE EXCEPTION 'unexpected work for % segments in % steps: %', m, a, w;
	END IF;
	IF remaining NOT BETWEEN 1 AND 32 OR (base_kb = 64 AND NOT EXISTS (
		SELECT FROM sift.segments('policy_idx') WHERE kind = 'immutable' AND bytes >= 2048 * base_kb
	)) OR EXISTS (
		SELECT FROM sift.segments('policy_idx') WHERE kind = 'immutable'
		GROUP BY floor(log(2, greatest(1, bytes / (1024 * base_kb)))) HAVING count(*) >= 2
	) THEN RAISE EXCEPTION 'unsettled tiers'; END IF;
	CREATE TEMP TABLE merged_scores AS SELECT * FROM pg_temp.ranked();
	IF EXISTS ((TABLE serial_scores EXCEPT ALL TABLE merged_scores) UNION ALL (TABLE merged_scores EXCEPT ALL TABLE serial_scores))
		OR EXISTS ((SELECT id FROM policy_docs WHERE body LIKE 'common %' EXCEPT ALL SELECT id FROM merged_scores)
			UNION ALL (SELECT id FROM merged_scores EXCEPT ALL SELECT id FROM policy_docs WHERE body LIKE 'common %'))
		OR EXISTS (SELECT FROM merged_scores WHERE score IS NULL OR score <= 0) THEN
		RAISE EXCEPTION 'incorrect hits or scores';
	END IF;
	PERFORM sift.verify('policy_idx', true);
	DROP TABLE serial_scores, merged_scores;
	DROP INDEX policy_idx;
	RETURN a;
END
$$;
TRUNCATE policy_docs;
INSERT INTO policy_docs SELECT i, 'common t' || lpad(i::text, 6, '0'), repeat('x', 128) FROM generate_series(1, 4 * 96) i;
VACUUM FREEZE ANALYZE policy_docs;
SELECT pg_temp.policy_test(4);
TRUNCATE policy_docs;
INSERT INTO policy_docs SELECT i, 'common t' || lpad(i::text, 6, '0'), repeat('x', 128) FROM generate_series(1, 16 * 96) i;
VACUUM FREEZE ANALYZE policy_docs;
SELECT pg_temp.policy_test(16);
CREATE INDEX pair_idx ON policy_docs USING sift (body) WITH (build_segments = 2, merge_fanin = 2);
SET sift.test_limits = 'bm25_merge_inputs=1';
DO $$
BEGIN
	PERFORM sift.merge('pair_idx');
	RAISE EXCEPTION 'admitted an infeasible pair';
EXCEPTION WHEN program_limit_exceeded THEN
	IF SQLERRM <> 'insufficient capacity for the minimum BM25 merge inputs' THEN RAISE; END IF;
END
$$;
SET sift.test_limits = 'bm25_merge_inputs=2';
SET maintenance_work_mem = '64kB';
SELECT sift.merge('pair_idx') = 1 AS pair_fits;
SELECT sift.verify('pair_idx', true) IS NOT NULL AS pair_verified;
SET maintenance_work_mem = '8MB';
DROP INDEX pair_idx;
SELECT pg_temp.policy_test(16, 2) AS pairs, pg_temp.policy_test(16, 2, true) AS forced;
RESET sift.test_limits;
TRUNCATE policy_docs;
INSERT INTO policy_docs SELECT i, 'common t' || lpad(i::text, 6, '0'), repeat('x', 128) FROM generate_series(1, 64 * 96) i;
VACUUM FREEZE ANALYZE policy_docs;
SELECT pg_temp.policy_test(64);
TRUNCATE policy_docs;
INSERT INTO policy_docs
SELECT i, 'common ' || md5(i::text) || ' ' || md5('x' || i) || ' ' || md5('y' || i), repeat('x', 128)
FROM generate_series(1, 64 * 96) i;
VACUUM FREEZE ANALYZE policy_docs;
SELECT pg_temp.policy_test(64, 4, false, 64) > 1 AS multiple_tiers;
DROP FUNCTION pg_temp.policy_test(int, int, bool, int), pg_temp.ranked();
DROP TABLE policy_docs;
DROP EXTENSION pg_sift_test;
