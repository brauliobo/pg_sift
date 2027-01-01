# A statement that writes the column deltas of its transaction and is canceled while it waits, inside a savepoint: after ROLLBACK TO SAVEPOINT the transaction still has the deltas and writes them at its
# next flush, those of an index and those of a sift_table.
setup {
  CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
  SET sift.test_create_format1 = off;
  CREATE TABLE fch (id int, v int);
  INSERT INTO fch SELECT g, 0 FROM generate_series(1, 20) g;
  CREATE INDEX fch_i ON fch USING sift_col (id, v);
  CREATE TABLE fct (id int, v int) USING sift_table;
  INSERT INTO fct SELECT g, 0 FROM generate_series(1, 20) g;
}
teardown { DROP TABLE fch, fct; }

session writer
setup { SET sift.test_create_format1 = off; SET sift.async_maintenance = off; SET enable_seqscan = off; SET sift.test_phase_gate = 7300; }
step begin { BEGIN; }
step change_heap { UPDATE fch SET v = v + 1 WHERE id IN (5, 6, 7); }
step change_table { UPDATE fct SET v = v + 1 WHERE id IN (5, 6, 7); }
step savepoint { SAVEPOINT a; }
step read_heap { SELECT count(*) FROM fch WHERE id > 0; }
step read_table { SELECT count(*) FROM fct; }
step back { ROLLBACK TO a; }
step more_heap { UPDATE fch SET v = v + 10 WHERE id = 4; }
step more_table { UPDATE fct SET v = v + 10 WHERE id = 4; }
step commit { COMMIT; }
step result_heap { SELECT id, v FROM fch WHERE id BETWEEN 4 AND 8 ORDER BY id; }
step result_table { SELECT id, v FROM fct WHERE id BETWEEN 4 AND 8 ORDER BY id; }

session holder
step hold { SELECT pg_advisory_lock(7300 + sift._test_phase('SIFT_F2_GATE_COL_DELTA_RUN')); }
step cancel { SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name = 'isolation/col/f2/delta_flush_canceled/writer'; }
step free { SELECT pg_advisory_unlock_all(); }

permutation begin change_heap hold savepoint read_heap cancel back free more_heap commit result_heap
permutation begin change_table hold savepoint read_table cancel back free more_table commit result_table
