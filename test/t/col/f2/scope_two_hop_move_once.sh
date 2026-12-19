#!/usr/bin/env bash
# A manual scope whose pairs are direct grants plus group grants through a membership table: moving one member to another
# group is found by one edit probe, without a pair map or a full build, and the summary still reads as plain PostgreSQL
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
. "${SIFT_REPO:?}/test/t/lib/scope_delta.bash"
plan 4
node_init move 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
maintenance_work_mem = '128MB'"
node_start move || bail "start failed"
out=$({ scope_step_sql; cat <<'SQL'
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
SELECT bool_or(sift._test_f2_slab_flush('base',part_id,key_lo)) FROM sift._test_f2_partitions('base') WHERE has_slab \g /dev/null
SELECT * FROM pg_temp.step('rollup',10,0) \g /dev/null
SELECT 'settled',more,busy FROM pg_temp.step('rollup',10,0);
UPDATE membership SET g=33 WHERE m=2;
SELECT * FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_mem_highwater(true) \g /dev/null
SELECT 'move',more,busy FROM pg_temp.step('rollup',10,0);
SELECT 'work',full_builds,dirty_members,dirty_keys,
 (SELECT coalesce(sum(begins),0) FROM sift._test_mem_highwater() WHERE scope='scope pair map'),
 (SELECT coalesce(sum(begins),0) FROM sift._test_mem_highwater() WHERE scope='scope pair edit map')
 FROM sift._test_f2_scope_refresh_stats(false);
CREATE TEMP TABLE via_scope AS SELECT k,count(*) n,sum(x) sx,sum((scores->>'p')::float8) sp FROM generate_series(0,15) k,
 LATERAL (SELECT f.x,f.scores FROM facts f WHERE f.m IN (SELECT m FROM grants g WHERE g.k=k.k AND g.m IS NOT NULL
  UNION SELECT b.m FROM grants g JOIN membership b USING (g) WHERE g.k=k.k)) t GROUP BY k;
SET sift.enable_agg=off;
SET sift.enable_scan=off;
CREATE TEMP TABLE via_heap AS SELECT k,count(*) n,sum(x) sx,sum((scores->>'p')::float8) sp FROM generate_series(0,15) k,
 LATERAL (SELECT f.x,f.scores FROM facts f WHERE f.m IN (SELECT m FROM grants g WHERE g.k=k.k AND g.m IS NOT NULL
  UNION SELECT b.m FROM grants g JOIN membership b USING (g) WHERE g.k=k.k)) t GROUP BY k;
RESET sift.enable_agg;
RESET sift.enable_scan;
SELECT 'parity',(SELECT count(*) FROM ((TABLE via_scope EXCEPT ALL TABLE via_heap) UNION ALL (TABLE via_heap EXCEPT ALL TABLE via_scope)) d),
 (SELECT count(*) FROM sift.check('rollup',true));
SQL
} | sql move) || bail "move failed"
while read -r line; do diag "$line"; done <<<"$out"
check "the append settled before the move" grep -Fxq 'settled|f|f' <<<"$out"
check "the move finishes in one step" grep -Fxq 'move|f|f' <<<"$out"
check "one moved member uses one edit map, no pair map and no full build" grep -Fxq 'work|0|1|2|0|1' <<<"$out"
check "every key matches plain PostgreSQL and the two-hop summary verifies" grep -Fxq 'parity|0|0' <<<"$out"
finish
