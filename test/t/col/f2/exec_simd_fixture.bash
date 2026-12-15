# Shared 65,536-row deterministic fixture for exec_simd_predicates.sh and exec_live_mask.sh.
# 8 granules + partial tail across mixed part generations, dict cards 7 / 257 / 4097,
# float8 framed column, and bidirectional EXCEPT ALL oracle parity helper.

exec_fixture_setup() {
	local node=$1
	sql "$node" \
		"CREATE EXTENSION pg_sift_test CASCADE" \
		"CREATE TABLE exec_t (
			id int NOT NULL,
			k_small int NOT NULL,
			k_wide int NOT NULL,
			k_blk int NOT NULL,
			d7 text COLLATE \"C\" NOT NULL,
			d257 text COLLATE \"C\" NOT NULL,
			d4097 text COLLATE \"C\" NOT NULL,
			val_f float8 NOT NULL,
			val_i bigint NOT NULL
		) WITH (autovacuum_enabled = off)" \
		"CREATE INDEX exec_t_col ON exec_t USING sift_col (
			id, k_small, k_wide, k_blk, d7, d257, d4097, val_f, val_i
		)" \
		"INSERT INTO exec_t
		 SELECT g,
		        g % 64,
		        (g * 37) % 50000,
		        ((g - 1) % 8192) / 1024,
		        'c7_' || (g % 7),
		        'c257_' || (g % 257),
		        'c4097_' || (g % 4097),
		        ((g * 13) % 1000) / 10.0,
		        (g * 19) % 100000
		 FROM generate_series(1, 60000) g" \
		"VACUUM (FREEZE, ANALYZE) exec_t" \
		"INSERT INTO exec_t
		 SELECT g,
		        g % 64,
		        (g * 37) % 50000,
		        ((g - 1) % 8192) / 1024,
		        'c7_' || (g % 7),
		        'c257_' || (g % 257),
		        'c4097_' || (g % 4097),
		        ((g * 13) % 1000) / 10.0,
		        (g * 19) % 100000
		 FROM generate_series(60001, 65536) g" \
		"DELETE FROM exec_t WHERE id % 997 = 0" \
		"VACUUM (FREEZE, ANALYZE) exec_t" \
		"CREATE FUNCTION exec_parity(q text, simd_lvl text DEFAULT 'auto', par_workers int DEFAULT 0)
		 RETURNS bool LANGUAGE plpgsql AS \$\$
		 DECLARE
		   da bigint;
		   db bigint;
		 BEGIN
		   PERFORM set_config('sift.simd', simd_lvl, true);
		   PERFORM set_config('max_parallel_workers_per_gather', par_workers::text, true);
		   IF par_workers > 0 THEN
		     PERFORM set_config('parallel_setup_cost', '0', true);
		     PERFORM set_config('parallel_tuple_cost', '0', true);
		     PERFORM set_config('min_parallel_table_scan_size', '0', true);
		     PERFORM set_config('min_parallel_index_scan_size', '0', true);
		   END IF;
		   PERFORM set_config('sift.enable_agg', 'on', true);
		   PERFORM set_config('enable_seqscan', 'off', true);
		   EXECUTE format('CREATE TEMP TABLE _sift_r ON COMMIT DROP AS %s', q);
		   PERFORM set_config('sift.enable_agg', 'off', true);
		   PERFORM set_config('enable_seqscan', 'on', true);
		   PERFORM set_config('max_parallel_workers_per_gather', '0', true);
		   EXECUTE format('CREATE TEMP TABLE _pg_r ON COMMIT DROP AS %s', q);
		   SELECT count(*) INTO da FROM (SELECT * FROM _sift_r EXCEPT ALL SELECT * FROM _pg_r) d;
		   SELECT count(*) INTO db FROM (SELECT * FROM _pg_r EXCEPT ALL SELECT * FROM _sift_r) d;
		   DROP TABLE _sift_r, _pg_r;
		   RETURN da = 0 AND db = 0;
		 END \$\$" >/dev/null || bail "fixture setup failed"
}

exec_cfilt_stats() {
	local node=$1 reset=${2:-true}
	sql "$node" "SELECT packed_passes || '|' || full_decoded_arrays || '|' || blocks_touched || '|' || blocks_decoded || '|' || blocks_skipped || '|' || empty_mask_evals || '|' || dict_recheck_emitted || '|' || simd_vert_set || '|' || simd_vert_bm FROM sift._test_cfilt_stats($reset)" | tail -n 1
}
