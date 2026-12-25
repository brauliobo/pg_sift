#!/usr/bin/env bash
# One member moves to another group of a two-hop scope summary: the publication rewrites only what changed and the live bytes
# of the backing parts it left sparse (under the cc2424b368 dead-span bounds), the move and the following poll write at most
# 240 KiB of WAL and the poll writes nothing
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
. "${SIFT_REPO:?}/test/t/lib/scope_delta.bash"
plan 5
node_init move 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
maintenance_work_mem = '128MB'"
node_start move || bail "start failed"
total="SELECT k,sum(x),count(*) FROM facts f JOIN (SELECT m,k FROM grants WHERE m IS NOT NULL
 UNION SELECT s.m,g.k FROM grants g JOIN membership s USING (g)) p USING (m) GROUP BY k"
digest="SELECT md5(string_agg(concat_ws(',',k,sum,count),';' ORDER BY k)) FROM ($total) t"
out=$({ scope_step_sql; cat <<SQL
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024';
CREATE TABLE grants(m int,g int,k int NOT NULL);
CREATE UNIQUE INDEX direct_grant ON grants(m,k);
CREATE UNIQUE INDEX group_grant ON grants(g,k);
CREATE TABLE membership(g int,m int,PRIMARY KEY(g,m));
INSERT INTO grants SELECT NULL,g,(g-1)/16 FROM generate_series(1,256) g;
INSERT INTO grants SELECT m,NULL,((m-1)/512+1)%16 FROM generate_series(1,8192,64) m;
INSERT INTO membership SELECT 1+(m-1)/32,m FROM generate_series(1,8192) m;
CREATE TABLE facts AS
SELECT i id,i m,date '2025-01-01'+i%31 AS day,i%5 kind,'v'||i%250 a,'v'||i%10 b,'v'||i%8 c,
 i%17 x,i%19 y,jsonb_build_object('p',i%7,'q',i%9) scores FROM generate_series(1,8192) i;
VACUUM (FREEZE,ANALYZE) facts,grants,membership;
CREATE INDEX base ON facts USING sift_col(id,m,day,kind,a,b,c,x,y,scores)
 WITH(key_order='m,day',paths='scores.* float8',preagg='off',track_changes='ctid');
SET sift.test_limits='f2_granule_rows=128';
CREATE INDEX rollup ON facts USING sift_scope(m,day)
 WITH(pairs='grants(m,k) | grants(g,k) via membership(g,m)',dims='kind,a,b,c',
      measures='x,y,scores.*: [2, 4]',refresh='manual');
INSERT INTO facts SELECT id+8192,m,date '2025-01-01'+(id+8192)%31,(id+8192)%5,'v'||(id+8192)%250,
 'v'||(id+8192)%10,'v'||(id+8192)%8,(id+8192)%17,(id+8192)%19,jsonb_build_object('p',(id+8192)%7,'q',(id+8192)%9)
 FROM facts WHERE m<=128;
SELECT bool_or(sift._test_f2_slab_flush('base',part_id,key_lo)) FROM sift._test_f2_partitions('base') WHERE has_slab;
SELECT * FROM pg_temp.step('rollup',10,0) \g /dev/null
SELECT 'settled',more,busy,wal_bytes FROM pg_temp.step('rollup',10,0);
UPDATE membership SET g=33 WHERE m=2;
SELECT 'move',more,busy,wal_bytes FROM pg_temp.step('rollup',10,0);
SELECT 'idle',more,busy,wal_bytes FROM pg_temp.step('rollup',10,0);
SELECT 'verified',count(*) FROM sift.check('rollup',true);
CREATE TEMP TABLE got AS $digest;
SET sift.enable_agg=off;
SET sift.enable_scan=off;
SELECT 'parity',(SELECT md5 FROM got)=($digest);
SQL
} | sql move) || bail "move failed"
while read -r line; do diag "$line"; done <<<"$out"
check "append settled before the move" grep -Fxq 'settled|f|f|0' <<<"$out"
check "the move and following poll together write at most 240 KiB WAL" awk -F'|' '
 /^(move|idle)\|/ && $3=="f" {n++; wal+=$4} END {exit !(n==2 && wal<=245760)}' <<<"$out"
check "the poll after the move has no repack debt" grep -Fxq 'idle|f|f|0' <<<"$out"
check "two-hop summary verifies" grep -Fxq 'verified|0' <<<"$out"
check "two-hop totals match plain PostgreSQL" grep -Fxq 'parity|t' <<<"$out"
finish
