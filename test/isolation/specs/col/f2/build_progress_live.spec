# requires: col gates
setup
{
    CREATE EXTENSION IF NOT EXISTS pg_sift_test;
    CREATE TABLE progress_facts AS SELECT i id, i % 7 v FROM generate_series(1,4096) i;
    ANALYZE progress_facts;
}
teardown { DROP TABLE progress_facts; }

session observer
step hold_scan { DO $$ BEGIN PERFORM pg_advisory_lock(20983,32); END $$; }
step hold_write { DO $$ BEGIN PERFORM pg_advisory_lock(20983,35); END $$; }
step scan { SELECT phase AS read FROM sift.progress WHERE job='build'
        AND segments_done = (SELECT count(*) FROM progress_facts) AND segments_total = segments_done;
}
step advance { DO $$ BEGIN PERFORM pg_advisory_unlock(20983,32); END $$; }
step written { SELECT phase AS wrote FROM sift.progress WHERE job='build'
        AND segments_done > 0 AND segments_done = segments_total AND bytes_written > 0;
}
step release { DO $$ BEGIN PERFORM pg_advisory_unlock(20983,35); END $$; }
step clean { DO $$ BEGIN IF EXISTS (SELECT FROM sift.progress WHERE job='build') THEN RAISE EXCEPTION 'build still visible'; END IF; END $$; }

session builder
setup { SET sift.test_progress_gate=10; SET max_parallel_maintenance_workers=0; }
step build { CREATE INDEX progress_col ON progress_facts USING sift_col (id,v); }

permutation hold_scan build scan advance clean
permutation hold_write build written release clean
