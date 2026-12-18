# The SQL of the small-batch scope refresh tests of test/t/col/f2/scope_*: 8192 events over 16 groups of a direct pair index,
# a base sift_col with wildcard float measures under scores.* and a manual scope with bucketed wildcard measures

# scope_step_sql: pg_temp.step(index, steps, room), one budgeted maintenance step
scope_step_sql() {
 cat <<'SQL'
CREATE FUNCTION pg_temp.step(regclass,int,int,OUT more bool,OUT step_bytes bigint,OUT wal_bytes bigint,OUT busy bool)
 LANGUAGE C STRICT AS 'pg_sift','sift_test_maint_budgeted_step';
SQL
}

# scope_batch_sql: the tables, the indexes and pg_temp.work(tag), which flushes the base slabs and runs up to five budgeted steps,
# as tag|full builds|granules built|pair map starts|WAL bytes|steps|work left|rebuild reason
scope_batch_sql() {
 scope_step_sql
 cat <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024';
CREATE TABLE links(m int NOT NULL,k int NOT NULL,active bool NOT NULL);
CREATE UNIQUE INDEX direct ON links(m,k) WHERE active;
INSERT INTO links SELECT m,(m-1)/512,true FROM generate_series(1,8192) m;
CREATE TABLE facts AS
SELECT i m,date '2025-01-01'+i%31 AS day,i%5 kind,'v'||i%250 a,'v'||i%10 b,'v'||i%8 c,
       i%17 x,i%19 y,jsonb_build_object('p',i%7,'q',i%9) scores
FROM generate_series(1,8192) i;
VACUUM (FREEZE,ANALYZE) facts,links;
CREATE INDEX base ON facts USING sift_col(m,day,kind,a,b,c,x,y,scores)
 WITH(key_order='m,day',paths='scores.* float8',preagg='off',track_changes='ctid');
CREATE INDEX rollup ON facts USING sift_scope(m,day)
 WITH(pairs='links(m,k) using direct',dims='kind,a,b,c',measures='x,y,scores.*: [2, 4]',refresh='manual');
CREATE FUNCTION pg_temp.work(tag text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE s record; steps int:=0; wal bigint:=0;
BEGIN
 PERFORM sift._test_f2_slab_flush('base',part_id,key_lo) FROM sift._test_f2_partitions('base') WHERE has_slab;
 PERFORM sift._test_f2_scope_build_stats(true);
 PERFORM sift._test_f2_scope_refresh_stats(true);
 PERFORM sift._test_mem_highwater(true);
 LOOP
  SELECT * INTO s FROM pg_temp.step('rollup',10,0);
  steps:=steps+1;
  wal:=wal+s.wal_bytes;
  EXIT WHEN NOT s.more OR steps=5;
 END LOOP;
 RETURN (SELECT concat_ws('|',tag,r.full_builds,b.granules,
     (SELECT coalesce(sum(begins),0) FROM sift._test_mem_highwater() WHERE scope='scope pair map'),
     wal,steps,s.busy OR s.more,r.rebuild_reason)
   FROM sift._test_f2_scope_refresh_stats(false) r,sift._test_f2_scope_build_stats(false) b);
END $$;
SQL
}
