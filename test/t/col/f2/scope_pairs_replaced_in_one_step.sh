#!/usr/bin/env bash
# A manual direct-pair scope whose pair set over 16384 members is replaced where the journal cannot name the changes (truncated
# and reseeded onto new keys): the maintenance at the default maintenance_work_mem
# reconciles every member in one step, and every key
# reads as plain PostgreSQL
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
. "${SIFT_REPO:?}/test/t/lib/scope_delta.bash"
plan 4
node_init onestep 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start onestep || bail "start failed"
out=$({ scope_batch_sql; cat <<'SQL'
CREATE FUNCTION pg_temp.parity() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE d bigint;
BEGIN
 CREATE TEMP TABLE via_scope AS SELECT g,count(*) n,sum(x) sx,sum((scores->>'p')::float8) sp
  FROM generate_series(0,31) g,LATERAL (SELECT f.x,f.scores FROM facts f WHERE f.m IN (SELECT m FROM links WHERE k=g AND active)) t GROUP BY g;
 SET LOCAL sift.enable_agg=off;
 SET LOCAL sift.enable_scan=off;
 CREATE TEMP TABLE via_heap AS SELECT g,count(*) n,sum(x) sx,sum((scores->>'p')::float8) sp
  FROM generate_series(0,31) g,LATERAL (SELECT f.x,f.scores FROM facts f WHERE f.m IN (SELECT m FROM links WHERE k=g AND active)) t GROUP BY g;
 SELECT count(*) INTO d FROM ((TABLE via_scope EXCEPT ALL TABLE via_heap) UNION ALL (TABLE via_heap EXCEPT ALL TABLE via_scope)) x;
 DROP TABLE via_scope,via_heap;
 RETURN d;
END $$;
CREATE FUNCTION pg_temp.first_step(OUT dirty_members int8,OUT full_builds int8) LANGUAGE plpgsql AS $$
BEGIN
 PERFORM sift._test_f2_slab_flush('base',part_id,key_lo) FROM sift._test_f2_partitions('base') WHERE has_slab;
 PERFORM sift._test_f2_scope_refresh_stats(true);
 PERFORM pg_temp.step('rollup',10,0);
 SELECT r.dirty_members,r.full_builds INTO dirty_members,full_builds FROM sift._test_f2_scope_refresh_stats(false) r;
END $$;
CREATE FUNCTION pg_temp.drain() RETURNS int LANGUAGE plpgsql AS $$
DECLARE s record; steps int:=0;
BEGIN
 PERFORM sift._test_f2_slab_flush('base',part_id,key_lo) FROM sift._test_f2_partitions('base') WHERE has_slab;
 PERFORM sift._test_f2_scope_refresh_stats(true);
 LOOP
  SELECT * INTO s FROM pg_temp.step('rollup',10,0);
  steps:=steps+1;
  EXIT WHEN NOT s.more OR steps=40;
 END LOOP;
 RETURN steps;
END $$;
SET sift.test_limits='f2_granule_rows=128';
INSERT INTO facts SELECT i%16384+1,date '2025-02-01'+i%7,i%5,'v'||i%250,'v'||i%10,'v'||i%8,i%17,i%19,jsonb_build_object('p',i%7,'q',i%9)
 FROM generate_series(8193,32768) i;
TRUNCATE links;
INSERT INTO links SELECT m,(m+g)%16,true FROM generate_series(1,16384) m,generate_series(0,3) g;
SELECT 'settled',pg_temp.drain()<40;
TRUNCATE links;
INSERT INTO links SELECT m,(m+g)%16,true FROM generate_series(1,16384) m,generate_series(0,3) g WHERE (m+g)%16>=8;
INSERT INTO links SELECT m,16+(m+g)%16,true FROM generate_series(1,16384) m,generate_series(0,3) g;
SELECT 'first',* FROM pg_temp.first_step();
SELECT 'replaced',pg_temp.drain()<40,(SELECT full_builds FROM sift._test_f2_scope_refresh_stats(false));
SELECT 'parity',pg_temp.parity(),(SELECT count(*) FROM sift.check('rollup',true));
SET sift.test_limits='f2_granule_rows=8';
INSERT INTO facts SELECT i%16384+1,date '2025-03-01'+i%7,i%5,'v'||i%250,'v'||i%10,'v'||i%8,i%17,i%19,jsonb_build_object('p',i%7,'q',i%9)
 FROM generate_series(32769,81920) i;
SELECT 'fine',pg_temp.drain()<40;
TRUNCATE links;
INSERT INTO links SELECT m,(m+g)%16,true FROM generate_series(1,16384) m,generate_series(0,3) g;
SET maintenance_work_mem='1MB';
SELECT sift._test_mem_highwater(true) IS NOT NULL;
SELECT 'bounded',s.more,(SELECT coalesce(bool_and(peak<=budget),true) FROM sift._test_mem_highwater() WHERE scope='scope_refresh' AND begins>0),
 (SELECT max(peak) FROM sift._test_mem_highwater() WHERE scope='scope_refresh' AND begins>0)
 FROM pg_temp.step('rollup',10,0) s;
RESET maintenance_work_mem;
SELECT 'reparity',pg_temp.drain()<40,pg_temp.parity(),(SELECT count(*) FROM sift.check('rollup',true));
SQL
} | sql onestep 2>&1) || { diag "$out"; bail "pair replacement failed"; }
while read -r line; do diag "$line"; done <<<"$out"
check "one step reconciles the replaced pairs of every member without a full build" \
	awk -F'|' '$1=="first" {a=($2==16384 && $3==0)} $1=="replaced" {b=($2=="t" && $3==0)} END {exit !(a && b)}' <<<"$out"
check "every key reads as plain PostgreSQL with a clean check" grep -qx 'parity|0|0' <<<"$out"
check "a step that reconciles part of a replacement over fine granules under a 1 MB maintenance_work_mem ends within it" \
	awk -F'|' '$1=="bounded" {ok=($2=="t" && $3=="t")} END {exit !ok}' <<<"$out"
check "the rest of that replacement reads as plain PostgreSQL with a clean check" grep -qx 'reparity|t|0|0' <<<"$out"
finish
