# A full stripe reads the MultiXactId of each entry that a prepared transaction marked held, with the stripe lock let go, to reclaim the ones whose holders all ended. Two such entries of one
# stripe name different MultiXactIds whose members still run (a holder past the eight of the room in a and in b): the request reads each once and goes on to take a chunk for its row, instead
# of reading the two in turn forever.

setup
{
	DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
	CREATE TABLE por (id int, v int) USING sift_table WITH (autovacuum_enabled = off);
	INSERT INTO por SELECT g, g FROM generate_series(1, 31000) g;
}
setup { BEGIN; SELECT count(*) FROM (SELECT 1 FROM por WHERE id <= 60 FOR SHARE) s; PREPARE TRANSACTION 'por_1'; }
setup { BEGIN; SELECT count(*) FROM (SELECT 1 FROM por WHERE id <= 60 FOR SHARE) s; PREPARE TRANSACTION 'por_2'; }
setup { BEGIN; SELECT count(*) FROM (SELECT 1 FROM por WHERE id <= 60 FOR SHARE) s; PREPARE TRANSACTION 'por_3'; }
setup { BEGIN; SELECT count(*) FROM (SELECT 1 FROM por WHERE id <= 60 FOR SHARE) s; PREPARE TRANSACTION 'por_4'; }
setup { BEGIN; SELECT count(*) FROM (SELECT 1 FROM por WHERE id <= 60 FOR SHARE) s; PREPARE TRANSACTION 'por_5'; }
setup { BEGIN; SELECT count(*) FROM (SELECT 1 FROM por WHERE id <= 60 FOR SHARE) s; PREPARE TRANSACTION 'por_6'; }
setup { BEGIN; SELECT count(*) FROM (SELECT 1 FROM por WHERE id <= 60 FOR SHARE) s; PREPARE TRANSACTION 'por_7'; }
setup { BEGIN; SELECT count(*) FROM (SELECT 1 FROM por WHERE id <= 60 FOR SHARE) s; PREPARE TRANSACTION 'por_8'; }

teardown
{
	DROP TABLE por;
}

session a
step a_share { BEGIN; SELECT count(*) FROM (SELECT 1 FROM por WHERE id <= 30 FOR SHARE) s; }
step a_commit { COMMIT; }

session b
step b_share { BEGIN; SELECT count(*) FROM (SELECT 1 FROM por WHERE id BETWEEN 31 AND 60 FOR SHARE) s; }
step b_commit { COMMIT; }

session c
step c_fill { SELECT count(*) AS locked FROM (SELECT 1 FROM por WHERE id > 1000 FOR UPDATE) s; }
step c_end_1 { ROLLBACK PREPARED 'por_1'; }
step c_end_2 { ROLLBACK PREPARED 'por_2'; }
step c_end_3 { ROLLBACK PREPARED 'por_3'; }
step c_end_4 { ROLLBACK PREPARED 'por_4'; }
step c_end_5 { ROLLBACK PREPARED 'por_5'; }
step c_end_6 { ROLLBACK PREPARED 'por_6'; }
step c_end_7 { ROLLBACK PREPARED 'por_7'; }
step c_end_8 { ROLLBACK PREPARED 'por_8'; }

permutation a_share b_share c_fill a_commit b_commit c_end_1 c_end_2 c_end_3 c_end_4 c_end_5 c_end_6 c_end_7 c_end_8
