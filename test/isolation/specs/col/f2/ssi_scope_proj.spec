# SERIALIZABLE write skew through the reads of a sift_col index of format major 2 that leave the heap out: the scope aggregate that scans the facts of a key (Sift Scope Summary), the
# summary of a scope, and the scan of a sort projection (Sift Projection Scan). Two transactions each read the rows of one key and delete a row the other one read. The delete writes no index
# entry, so the SIREAD lock of the index relation that index_beginscan takes does not see it: every read must leave the lock of the whole table, and the second committer fails with 40001.
# requires: col

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	DO $$ BEGIN
		IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
			PERFORM set_config('sift.test_create_format1', 'off', false);
		END IF;
	END $$;
	CREATE TABLE iso_sp (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = off);
	INSERT INTO iso_sp SELECT i, 1 + i % 10 FROM generate_series(1, 360) i;
	CREATE INDEX iso_sp_j ON iso_sp USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');
	CREATE TABLE iso_sf (id int PRIMARY KEY, dim_a_id int, kind text, amount int, at timestamp NOT NULL) WITH (autovacuum_enabled = off);
	-- The index only scan and the projection scan need rows visible to every snapshot. iso_sf and iso_pj are loaded frozen (COPY FREEZE) and indexed after the load, so
	-- they are whatever snapshot another session of the database holds; rows of an INSERT stay newer than that snapshot. Row i of iso_sf is at hour i of Julian day 2460677
	COPY iso_sf FROM PROGRAM $$for i in $(seq 6000); do printf '%d\t%d\tk%d\t%d\tJ%d %d:00\n' $i $((1 + i * 7919 % 360)) $((i % 4)) $((i % 100)) $((2460677 + i / 24)) $((i % 24)); done
		printf '90001\t2\tk0\t7\t2025-03-01\n90002\t3\tk0\t7\t2025-03-01\n'$$ WITH (FREEZE);
	CREATE INDEX iso_sf_col ON iso_sf USING sift_col (id, dim_a_id, kind, amount, at) WITH (scope = 'tenant_id: dim_a_id -> iso_sp(dim_a_id, tenant_id)', track_changes = 'ctid');
	CREATE TABLE iso_pj (id int PRIMARY KEY, k int4, v int4) WITH (autovacuum_enabled = off);
	COPY iso_pj FROM PROGRAM $$for i in $(seq 2000); do printf '%d\t%d\t%d\n' $i $((i % 97)) $((i % 50)); done; printf '90001\t1000\t7\n90002\t1001\t7\n'$$ WITH (FREEZE);
	CREATE INDEX iso_pj_idx ON iso_pj USING sift_col (id, k, v) WITH (key_order = 'id');
}

setup
{
	VACUUM (FREEZE, ANALYZE) iso_sf, iso_sp, iso_pj;
}

setup
{
	CREATE INDEX by_k ON iso_pj USING sift_proj (k, id) WITH (base = 'iso_pj_idx');
}

setup
{
	CREATE FUNCTION iso_node(q text) RETURNS text LANGUAGE plpgsql AS $$
	DECLARE l text; r text := 'heap';
	BEGIN
		FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
			IF r = 'heap' AND l ~ 'Custom Scan \(Sift' THEN r := substring(l from 'Custom Scan \((Sift [^)]+)\)'); END IF;
			IF r = 'heap' AND l ~ 'Index Only Scan using ' THEN r := substring(l from '(Index Only Scan using [a-z_]+)'); END IF;
			IF l ~ 'Scope Source: ' THEN r := r || ', ' || split_part(trim(substr(l, position('Scope Source: ' in l) + 14)), ' (', 1); END IF;
		END LOOP;
		RETURN r;
	END $$;
}

teardown
{
	DROP TABLE iso_sf, iso_sp, iso_pj;
	DROP FUNCTION iso_node(text);
}

session s1
setup		{ SET max_parallel_workers_per_gather = 0; SET seq_page_cost = 1000; SET random_page_cost = 1000; }
step s1b	{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s1bp	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; }
step s1scan	{ SELECT iso_node($$SELECT kind, sum(amount) FROM iso_sf e JOIN iso_sp s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 3 AND e.amount >= 0 GROUP BY kind$$) AS node; }
step s1sum	{ SELECT iso_node($$SELECT sum(e.amount) FROM iso_sf e JOIN iso_sp s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 3$$) AS node; }
step s1proj	{ SELECT iso_node($$SELECT id FROM iso_pj WHERE k BETWEEN 1000 AND 1000 ORDER BY k, id LIMIT 5$$) AS node; }
step s1ios	{ SELECT iso_node($$SELECT id FROM iso_sf WHERE dim_a_id = 2$$) AS node; }
step s1df	{ DELETE FROM iso_sf WHERE id = 90002; }
step s1dp	{ DELETE FROM iso_pj WHERE id = 90002; }
step s1c	{ COMMIT; }

session s2
setup		{ SET max_parallel_workers_per_gather = 0; SET seq_page_cost = 1000; SET random_page_cost = 1000; }
step s2b	{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step s2bp	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off; }
step s2scan	{ SELECT iso_node($$SELECT kind, sum(amount) FROM iso_sf e JOIN iso_sp s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 4 AND e.amount >= 0 GROUP BY kind$$) AS node; }
step s2sum	{ SELECT iso_node($$SELECT sum(e.amount) FROM iso_sf e JOIN iso_sp s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 4$$) AS node; }
step s2proj	{ SELECT iso_node($$SELECT id FROM iso_pj WHERE k BETWEEN 1001 AND 1001 ORDER BY k, id LIMIT 5$$) AS node; }
step s2ios	{ SELECT iso_node($$SELECT id FROM iso_sf WHERE dim_a_id = 3$$) AS node; }
step s2df	{ DELETE FROM iso_sf WHERE id = 90001; }
step s2dp	{ DELETE FROM iso_pj WHERE id = 90001; }
step s2c	{ COMMIT; }

session s3
step s3sum	{ SELECT iso_node($$SELECT sum(e.amount) FROM iso_sf e JOIN iso_sp s ON s.dim_a_id = e.dim_a_id WHERE s.tenant_id = 3$$) AS node; }

# the facts of the key, read heap-free
permutation s1b s2b s1scan s2scan s1df s2df s1c s2c
# the summary answers outside SERIALIZABLE, and a SERIALIZABLE read runs the join instead
permutation s3sum s1b s2b s1sum s2sum s1df s2df s1c s2c
# the scan of the sort projection
permutation s1bp s2bp s1proj s2proj s1dp s2dp s1c s2c
# the index only scan of the index, whose rows on all-visible pages leave the SIREAD lock of their heap page
permutation s1bp s2bp s1ios s2ios s1df s2df s1c s2c
