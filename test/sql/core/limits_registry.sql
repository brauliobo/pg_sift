-- the limit registry (src/core/limits.h): sift._test_limits() lists it, sift.test_limits lowers a hooked limit and refuses the rest
CREATE EXTENSION pg_sift_test;

SELECT id, macro, dflt, effective = dflt AS unchanged, hooked FROM sift._test_limits() ORDER BY id;

DO $$
BEGIN
	IF EXISTS (SELECT FROM sift._test_limits()
	           WHERE id IN ('agg_join_keys', 'stream_aggs', 'stream_filters', 'win_keys', 'win_funcs', 'winx_keys', 'winx_funcs', 'winx_filters')) THEN
		RAISE EXCEPTION 'retired clause limits are still registered';
	END IF;
END $$;

-- a hooked limit is lowered for the session and comes back with RESET
SET sift.test_limits = 'query_bytes=64, phrase_terms=3';
SELECT id, dflt, effective FROM sift._test_limits() WHERE effective <> dflt ORDER BY id;

CREATE TABLE items (id int, body text);
INSERT INTO items SELECT i, 'alpha beta gamma delta epsilon w' || i % 7 FROM generate_series(1, 300) i;
CREATE INDEX items_idx ON items USING sift (body);

SELECT count(*) FROM items WHERE body @@> 'alpha';
SELECT count(*) FROM items WHERE body @@> repeat('alpha ', 20);
SELECT count(*) FROM items WHERE body @@> '"alpha beta gamma"';
SELECT count(*) FROM items WHERE body @@> '"alpha beta gamma delta"';

RESET sift.test_limits;
SELECT count(*) FROM items WHERE body @@> repeat('alpha ', 20);
SELECT count(*) FROM items WHERE body @@> '"alpha beta gamma delta"';
SELECT count(*) FROM sift._test_limits() WHERE effective <> dflt;

-- the setting rejects what would pass a test for the wrong reason
SET sift.test_limits = 'no_such_limit=1';
SET sift.test_limits = 'scope_periods=2';
SET sift.test_limits = 'scope_dim_filters=1';
SET sift.test_limits = 'scope_dim_joins=1';
SET sift.test_limits = 'merge_disk_peak=1';
SET sift.test_limits = 'sec_decomp_max=134217728';
SET sift.test_limits = 'phrase_terms=1';
SET sift.test_limits = 'query_bytes=-1';
SET sift.test_limits = 'query_bytes=9999999';
SET sift.test_limits = 'query_bytes';
SET sift.test_limits = 'query_bytes=12x';
SHOW sift.test_limits;

SET sift.test_limits = 'f2_granule_rows=0';
SET sift.test_limits = 'shred_groups=0';
SET sift.test_limits = 'fsm_chain_slabs=4,fsm_root_slabs=4,rowlock_escalate_at=64,f2_granule_rows=512,l0_slab_flush_rows=64,tbl_wbuf_min_kb=32,dict_shm_cap_kb=256,max_wide_alloc_bytes=4194304,lookup_dense_max=2048';
SELECT id, effective FROM sift._test_limits() WHERE effective <> dflt ORDER BY id;
RESET sift.test_limits;

-- 0 is a value: a query of any length is too long
SET sift.test_limits = 'query_bytes=0';
SELECT count(*) FROM items WHERE body @@> 'alpha';
RESET sift.test_limits;

DROP TABLE items;
DROP EXTENSION pg_sift_test;
