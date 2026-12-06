-- Coalesced manifest directory commits in sift_proj_refresh: rebuilding K=1 vs K=10 projections
-- takes O(1) directory commits (register_lost + ready_built) rather than O(P) commits / O(P^2) metadata.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
\set VERBOSITY terse

CREATE TABLE p_one (id int, k1 int, k2 int, v int8);
INSERT INTO p_one SELECT i, i % 10, i % 20, i % 100 FROM generate_series(1, 2000) i;
CREATE INDEX p_one_idx ON p_one USING sift_col (id, k1, k2, v) WITH (key_order = 'id');
VACUUM p_one;
SELECT sift.create_projection('p_one_idx', 'p0', 'GROUP BY k1 MEASURES count(*), sum(v)');
VACUUM p_one;

CREATE TABLE p_ten (id int, k1 int, k2 int, v int8);
INSERT INTO p_ten SELECT i, i % 10, i % 20, i % 100 FROM generate_series(1, 2000) i;
CREATE INDEX p_ten_idx ON p_ten USING sift_col (id, k1, k2, v) WITH (key_order = 'id');
VACUUM p_ten;
DO $$
BEGIN
	FOR i IN 0..9 LOOP
		PERFORM sift.create_projection(
			'p_ten_idx',
			'p' || i,
			CASE WHEN i % 2 = 0
				THEN 'GROUP BY k1 MEASURES count(*), sum(v)'
				ELSE 'GROUP BY k2 MEASURES count(*), sum(v)'
			END);
	END LOOP;
END $$;
VACUUM p_ten;

-- Rebuild directories from sift.projection_defs via REINDEX + VACUUM and compare manifest_version deltas.
REINDEX INDEX p_one_idx;
SELECT manifest_version AS ver1_before FROM sift._test_f2_meta('p_one_idx') \gset
VACUUM p_one;
SELECT manifest_version - :ver1_before AS ver1_delta FROM sift._test_f2_meta('p_one_idx') \gset

REINDEX INDEX p_ten_idx;
SELECT manifest_version AS ver10_before FROM sift._test_f2_meta('p_ten_idx') \gset
VACUUM p_ten;
SELECT manifest_version - :ver10_before AS ver10_delta FROM sift._test_f2_meta('p_ten_idx') \gset

SELECT :ver1_delta <= 4 AS k1_coalesced,
       :ver10_delta <= 4 AS k10_coalesced,
       abs(:ver10_delta - :ver1_delta) <= 2 AS o1_refresh_ratio;

SELECT count(*) AS nprojs, count(*) FILTER (WHERE state = 'ready' AND rows > 0) AS nready
FROM sift.secondary_projections
WHERE relation = 'p_ten_idx'::regclass;

SELECT count(*) = 0 AS check_clean FROM sift.check('p_ten_idx', false, 100);
SELECT sift.verify('p_ten_idx') AS verify_ok;

DROP TABLE p_one, p_ten;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
