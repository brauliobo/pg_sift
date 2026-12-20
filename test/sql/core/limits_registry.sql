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
SET sift.test_limits = 'retry_tries=1, query_bytes=64, phrase_terms=3';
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
SET sift.test_limits = 'owner_run=0';
SET sift.test_limits = 'fsm_release_batch=0';
SET sift.test_limits = 'fsm_chain_slabs=4,fsm_root_slabs=4,rowlock_escalate_at=64,f2_granule_rows=512,l0_slab_flush_rows=64,tbl_wbuf_min_kb=32,max_wide_alloc_bytes=4194304,lookup_dense_max=2048';
SELECT id, effective FROM sift._test_limits() WHERE effective <> dflt ORDER BY id;
RESET sift.test_limits;

-- 0 is a value: a query of any length is too long
SET sift.test_limits = 'query_bytes=0';
SELECT count(*) FROM items WHERE body @@> 'alpha';
RESET sift.test_limits;

DROP TABLE items;

\pset format unaligned
SET sift.test_create_format1 = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE facts (id int, k int, v int);
INSERT INTO facts SELECT i, i % 257, i % 17 FROM generate_series(1,1024) i;
CREATE INDEX facts_col ON facts USING sift_col (id, k, v);
ANALYZE facts;
DO $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON)
	         SELECT k,count(*),sum(v) FROM facts GROUP BY k' INTO plan;
	IF (plan->0->'Plan' @> '{"Custom Plan Provider":"Sift Aggregate","Strategy":"Hashed","Actual Rows":257}') IS NOT TRUE THEN
		RAISE EXCEPTION 'expected 257 hashed groups, got %', plan;
	END IF;
END $$;
CREATE TEMP TABLE grouped AS SELECT k,count(*) AS n,sum(v) AS total FROM facts GROUP BY k;
SET sift.enable_agg = off;
WITH native AS (SELECT k,count(*),sum(v) FROM facts GROUP BY k)
SELECT count(*) AS differences FROM (
	(TABLE grouped EXCEPT ALL TABLE native) UNION ALL (TABLE native EXCEPT ALL TABLE grouped)
) d;
DROP TABLE grouped, facts;

SELECT backend_visits > 0 AS published FROM sift._test_phases()
WHERE phase_id = 'core.manifest.publish' AND resource_id = 'mf_publish.visits';
SELECT count(*) AS phase_diff FROM (
	(SELECT phase_id, resource_id, unit, kind, test_id FROM sift._test_phases()
	 EXCEPT ALL
	 SELECT phase_id, resource_id, unit, kind, test_id FROM sift._test_phases('{
	"budget":131072,"shared":0,"leader":1,"active":3,"consumers":4,"participants":4,
	"limit_rows":5,"offset_rows":9,"granules":32,"scanned":31,
	"fanin":2,"feasible_readers":9,"generations":1,
	"claim_end":64,"cursor":63,"required_granules":128,"projected_bytes":12345,
	"batch_grant":8388609,"pool_grant":16384
}'))
	UNION ALL
	(SELECT phase_id, resource_id, unit, kind, test_id FROM sift._test_phases('{
	"budget":131072,"shared":0,"leader":1,"active":3,"consumers":4,"participants":4,
	"limit_rows":5,"offset_rows":9,"granules":32,"scanned":31,
	"fanin":2,"feasible_readers":9,"generations":1,
	"claim_end":64,"cursor":63,"required_granules":128,"projected_bytes":12345,
	"batch_grant":8388609,"pool_grant":16384
}')
	 EXCEPT ALL
	 SELECT phase_id, resource_id, unit, kind, test_id FROM sift._test_phases())
) d;
SELECT count(*) AS mismatches FROM sift._test_phases()
WHERE explanation->0 IS DISTINCT FROM jsonb_build_object(
	'Schema Version', 1, 'Schema Digest', schema_digest, 'Operation ID', regexp_replace(phase_id, '[.][^.]+$', ''),
	'Phase ID', phase_id, 'Resource ID', resource_id, 'Unit', unit, 'Kind', kind)
	OR schema_version <> 1 OR length(schema_digest) <> 64;

SELECT phase_id, resource_id, unit, kind, test_id, bound FROM sift._test_phases('{
	"budget":131072,"shared":0,"leader":1,"active":3,"consumers":4,"participants":4,
	"limit_rows":5,"offset_rows":9,"granules":32,"scanned":31,
	"fanin":2,"feasible_readers":9,"generations":1,
	"claim_end":64,"cursor":63,"required_granules":128,"projected_bytes":12345,
	"batch_grant":8388609,"pool_grant":16384
}') ORDER BY 1,2;

SET sift.test_limits = 'scope_batch_granules=2,scope_batch_bytes=4,scope_pool_inline=8,tourn_k=3,topn_frontier=2,bm25_merge_inputs=3';
SELECT resource_id, bound FROM sift._test_phases('{
	"claim_end":3,"cursor":0,"batch_grant":5,"pool_grant":9,
	"limit_rows":2,"offset_rows":2,"fanin":2,"feasible_readers":4
}') WHERE kind = 'hard' AND bound IS NOT NULL ORDER BY 1;
RESET sift.test_limits;

SELECT resource_id, bound FROM sift._test_phases('{
	"budget":1,"shared":1,"leader":0,"active":0,"consumers":4,
	"claim_end":0,"cursor":0,"required_granules":0,"projected_bytes":0,
	"limit_rows":0,"offset_rows":18446744073709551615,"fanin":2,"feasible_readers":0
}') WHERE bound = 0 ORDER BY 1;
SELECT resource_id, bound FROM sift._test_phases('{
	"budget":1,"shared":2,"leader":0,"active":0,"consumers":1,
	"claim_end":0,"cursor":1,"limit_rows":18446744073709551615,"offset_rows":1,
	"fanin":9223372036854775808,"feasible_readers":2,"required_granules":18446744073709551615
}') WHERE bound IS NOT NULL ORDER BY 1;
SELECT count(*) AS invalid_grants FROM sift._test_phases('{"budget":10,"shared":0,"leader":0,"active":0,"consumers":0}')
WHERE resource_id = 'grant.bytes' AND bound IS NOT NULL;
SELECT count(*) FROM sift._test_phases('{"budget":-1}');
SELECT count(*) FROM sift._test_phases('{"budget":18446744073709551616}');
\pset format aligned
DROP EXTENSION pg_sift_test;

SET sift.test_create_format1 = off;
CREATE TABLE retry_rows (id int) USING sift_table;
CREATE UNIQUE INDEX retry_key ON retry_rows USING sift_col (id) WITH (track_changes = off);
DO $$
BEGIN
  SET LOCAL sift.test_limits = 'retry_tries=0, chain_tries=3';
  INSERT INTO retry_rows VALUES (1);
  RAISE EXCEPTION 'missing serialization failure';
EXCEPTION WHEN serialization_failure THEN
  NULL;
END $$;
INSERT INTO retry_rows VALUES (1);
\pset format unaligned
SELECT array_agg(id) = ARRAY[1] AS recovered FROM retry_rows;
\pset format aligned
DROP TABLE retry_rows;
RESET sift.test_create_format1;
