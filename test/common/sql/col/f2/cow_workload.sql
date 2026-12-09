SET client_min_messages = warning;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE cow_rows (id int PRIMARY KEY, v int NOT NULL, a int[] NOT NULL, payload text NOT NULL)
WITH (fillfactor = 50, autovacuum_enabled = false);
INSERT INTO cow_rows SELECT i, i % 100, ARRAY[i, i + 1], repeat('a', 32) FROM generate_series(1, 20000) i;
CREATE INDEX cow_idx ON cow_rows USING sift_col (id, v, a, payload) WITH (key_order = 'id', track_changes = 'id', paths = 'a[] int4');
VACUUM (FREEZE, ANALYZE) cow_rows;

CREATE PROCEDURE pg_temp.cow_churn(nscalar int, narray int, ndelete int, first_id int DEFAULT 1) LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN first_id..first_id + nscalar - 1 LOOP
		UPDATE cow_rows SET payload = repeat('b', 432) WHERE id = i;
		COMMIT;
	END LOOP;
	FOR i IN first_id + nscalar..first_id + nscalar + narray - 1 LOOP
		UPDATE cow_rows SET a = ARRAY[0, id] WHERE id = i;
		COMMIT;
	END LOOP;
	FOR i IN first_id + nscalar + narray..first_id + nscalar + narray + ndelete - 1 LOOP
		DELETE FROM cow_rows WHERE id = i;
		COMMIT;
	END LOOP;
END $$;

CREATE VIEW pg_temp.cow_space AS
SELECT s.relation_blocks AS total_blocks, s.pending_blocks, st.util_pct, st.struct_pending_blocks,
       (SELECT sum(nblocks) FROM sift.col_extents('cow_idx')
        WHERE what IN ('meta', 'partdir', 'partlist', 'tier_dir', 'fsm_list', 'meta_pool')) AS meta_blocks,
       (SELECT max(part_gen) FROM sift.parts('cow_idx')) AS max_gen
FROM sift.space('cow_idx') s CROSS JOIN sift.status('cow_idx') st;

CREATE TEMP TABLE cow_before AS TABLE pg_temp.cow_space;
