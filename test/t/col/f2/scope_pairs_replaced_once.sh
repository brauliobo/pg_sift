#!/usr/bin/env bash
# A manual direct-pair scope over 8192 members after pair changes the journal names (one moved member) and after pairs it
# cannot name (truncated and reseeded the same, with every member on another key, emptied, refilled): a moved member is
# probed once, a reseed reads the live pairs once without a full rebuild, and every state reads as plain PostgreSQL
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
. "${SIFT_REPO:?}/test/t/lib/scope_delta.bash"
plan 7
node_init replaced 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start replaced || bail "start failed"
out=$({ scope_batch_sql; cat <<'SQL'
CREATE FUNCTION pg_temp.edit_maps() RETURNS bigint LANGUAGE sql AS
 $$SELECT coalesce(sum(begins),0) FROM sift._test_mem_highwater() WHERE scope='scope pair edit map'$$;
CREATE FUNCTION pg_temp.parity() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE d bigint;
BEGIN
 CREATE TEMP TABLE via_scope AS SELECT g,count(*) n,sum(x) sx,sum((scores->>'p')::float8) sp
  FROM generate_series(0,15) g,LATERAL (SELECT f.x,f.scores FROM facts f WHERE f.m IN (SELECT m FROM links WHERE k=g AND active)) t GROUP BY g;
 SET LOCAL sift.enable_agg=off;
 SET LOCAL sift.enable_scan=off;
 CREATE TEMP TABLE via_heap AS SELECT g,count(*) n,sum(x) sx,sum((scores->>'p')::float8) sp
  FROM generate_series(0,15) g,LATERAL (SELECT f.x,f.scores FROM facts f WHERE f.m IN (SELECT m FROM links WHERE k=g AND active)) t GROUP BY g;
 SELECT count(*) INTO d FROM ((TABLE via_scope EXCEPT ALL TABLE via_heap) UNION ALL (TABLE via_heap EXCEPT ALL TABLE via_scope)) x;
 DROP TABLE via_scope,via_heap;
 RETURN d;
END $$;
UPDATE links SET k=(k+1)%16 WHERE m=5;
SELECT pg_temp.work('move'),pg_temp.edit_maps();
SELECT pg_temp.work('poll'),pg_temp.edit_maps();
TRUNCATE links;
INSERT INTO links SELECT m,(m-1)/512,true FROM generate_series(1,8192) m WHERE m<>5;
INSERT INTO links VALUES (5,1,true);
SELECT pg_temp.work('same'),pg_temp.edit_maps();
TRUNCATE links;
INSERT INTO links SELECT m,((m-1)/512+2)%16,true FROM generate_series(1,8192) m;
SELECT pg_temp.work('disjoint'),pg_temp.edit_maps();
SELECT pg_temp.work('settled'),pg_temp.edit_maps();
SELECT 'parity',pg_temp.parity(),(SELECT count(*) FROM sift.check('rollup',true));
TRUNCATE links;
SELECT pg_temp.work('empty'),pg_temp.edit_maps();
INSERT INTO links SELECT m,(m-1)/512,true FROM generate_series(1,8192) m;
SELECT pg_temp.work('refill'),pg_temp.edit_maps();
SELECT 'parity',pg_temp.parity(),(SELECT count(*) FROM sift.check('rollup',true));
SQL
} | sql replaced) || bail "pair changes failed"
while read -r line; do diag "$line"; done <<<"$out"
# work rows: tag|full builds|granules|pair map starts|WAL|steps|work left|reason|edit map starts
check "a moved member is probed by one edit map without a pair map or full build" awk -F'|' '
 $1=="move" {ok=($2==0 && $4==0 && $7=="f" && $9==1)} END {exit !ok}' <<<"$out"
check "the poll after the move reads no pairs and writes nothing" awk -F'|' '
 $1=="poll" {ok=($2==0 && $3==0 && $4==0 && $5==0 && $9==0)} END {exit !ok}' <<<"$out"
check "a reseed of the same pairs reads the live pairs once and folds no granule" awk -F'|' '
 $1=="same" {ok=($2==0 && $3==0 && $4<=1 && $7=="f")} END {exit !ok}' <<<"$out"
check "a disjoint reseed reads the live pairs once and reconciles without a full build" awk -F'|' '
 $1=="disjoint" {ok=($2==0 && $4<=1 && $7=="f")} END {exit !ok}' <<<"$out"
check "the replaced pairs settle with no further pair reads" awk -F'|' '
 $1=="settled" {ok=($2==0 && $3==0 && $4==0 && $5==0 && $9==0)} END {exit !ok}' <<<"$out"
check "emptying and refilling the pairs avoid full builds and read the live pairs once each" awk -F'|' '
 ($1=="empty" || $1=="refill") && $2==0 && $4<=1 && $7=="f" {n++} END {exit n!=2}' <<<"$out"
check "every group matches plain PostgreSQL and the scope verifies" test "$(grep -c '^parity|0|0$' <<<"$out")" = 2
finish
