#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 10
node_init cold 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start cold || bail "start failed"
sql cold <<'SQL' >/dev/null || bail "fixture failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE links(m int NOT NULL,k int NOT NULL,active bool NOT NULL);
CREATE UNIQUE INDEX direct ON links(m,k) WHERE active;
CREATE TABLE grants(m int,g int,k int NOT NULL);
CREATE UNIQUE INDEX direct_grant ON grants(m,k);
CREATE UNIQUE INDEX group_grant ON grants(g,k);
CREATE TABLE membership(g int,m int,PRIMARY KEY(g,m));
INSERT INTO links SELECT m,(m-1)/2048,true FROM generate_series(1,32768) m;
INSERT INTO grants SELECT NULL,g,(g-1)/16 FROM generate_series(1,256) g;
INSERT INTO grants VALUES(1,NULL,1);
INSERT INTO membership SELECT 1+(m-1)/128,m FROM generate_series(1,32768) m;
CREATE VIEW both_paths AS SELECT m,k FROM grants WHERE m IS NOT NULL
 UNION SELECT b.m,a.k FROM grants a JOIN membership b USING(g);
CREATE TABLE facts AS SELECT m,date '2025-01-01' AS day,m%17 x FROM generate_series(1,32768) m;
VACUUM (FREEZE,ANALYZE) facts,links,grants,membership;
CREATE INDEX base ON facts USING sift_col(m,day,x) WITH(key_order='m,day',track_changes='ctid');
CREATE INDEX one ON facts USING sift_scope(m,day) WITH(pairs='links(m,k) using direct',measures='x');
CREATE INDEX two ON facts USING sift_scope(m,day)
 WITH(pairs='grants(m,k) | grants(g,k) via membership(g,m)',measures='x');
UPDATE links SET k=2 WHERE m=1;
UPDATE membership SET g=33 WHERE m=2;
SQL
probe_fn=$(cat <<'SQL'
SET sift.agg_force=on;
CREATE FUNCTION pg_temp.probe(tag text,q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE p jsonb; a record; b record; maps int;
BEGIN
 PERFORM sift._test_mem_highwater(true);
 EXECUTE 'EXPLAIN (ANALYZE,TIMING OFF,FORMAT JSON) '||q INTO p;
 SELECT coalesce(sum(begins),0) INTO maps FROM sift._test_mem_highwater() WHERE scope='scope pair map';
 EXECUTE q INTO a;
 SET LOCAL sift.agg_force=off;
 SET LOCAL sift.enable_agg=off;
 SET LOCAL sift.enable_scan=off;
 EXECUTE q INTO b;
 SET LOCAL sift.enable_scan=on;
 SET LOCAL sift.enable_agg=on;
 SET LOCAL sift.agg_force=on;
 RETURN concat_ws('|',tag,a IS NOT DISTINCT FROM b,
    jsonb_path_query_first(p,'$.**."Scope Source"')#>>'{}',
    jsonb_path_query_first(p,'$.**."Summary Coverage"')#>>'{}',maps);
END $$;
SQL
)
queries="SELECT pg_temp.probe('direct','SELECT count(*),sum(x) FROM facts WHERE m IN (SELECT m FROM links WHERE active AND k=0)');
SELECT pg_temp.probe('two','SELECT count(*),sum(x) FROM facts WHERE m IN (SELECT m FROM both_paths WHERE k=0)');
SELECT pg_temp.probe('all','SELECT string_agg(concat_ws('':'',k,n,s),'','' ORDER BY k) FROM (SELECT k,count(*) n,sum(x) s FROM facts JOIN links USING(m) WHERE active GROUP BY k) t');
SELECT 'members',count(*) FROM facts WHERE m IN (SELECT m FROM both_paths WHERE k=0);"
out=$(sql cold <<SQL
$probe_fn
$queries
$queries
SELECT count(*) FROM sift.check('one',true) UNION ALL SELECT count(*) FROM sift.check('two',true);
SQL
) || bail "read failed"
while read -r line; do diag "$line"; done <<<"$out"
before=$(grep -m1 '^members|' <<<"$out" | cut -d'|' -f2)
for path in direct two; do
 check "$path corrects the stored result after one move" grep -Eq "^$path[|]t[|]Stored summary[|]Corrected with changes[|]" <<<"$out"
 check "$path cold read probes the edit without loading a whole pair map" grep -Eq "^$path[|]t[|]Stored summary[|]Corrected with changes[|]0$" <<<"$out"
done
check "repeated keyed reads load no whole pair map and reads of every key match the heap" test "$(grep -Ec '^(direct|two)[|]t[|].*[|]0$|^all[|]t[|]' <<<"$out")" = 6
check "both indexes verify" test "$(grep -cx 0 <<<"$out")" = 2
sql cold <<'SQL' >/dev/null || bail "second edits failed"
CREATE INDEX direct_by_key ON links(k,m) WHERE active;
CREATE INDEX grant_by_key ON grants(k) INCLUDE(m,g);
INSERT INTO grants VALUES(3,NULL,0);
UPDATE grants SET k=3 WHERE g=5;
SQL
out=$(sql cold <<SQL
$probe_fn
$queries
SELECT count(*) FROM sift.check('one',true) UNION ALL SELECT count(*) FROM sift.check('two',true);
SQL
) || bail "second read failed"
while read -r line; do diag "$line"; done <<<"$out"
check "a group move and a direct duplicate of an indirect pair keep every result" test "$(grep -Ec '^(direct|two|all)[|]t[|]' <<<"$out")" = 3
check "with reverse indexes a cold read probes only the edited members" test "$(grep -Ec '^(direct|two)[|]t[|].*[|]0$' <<<"$out")" = 2
after=$(grep -m1 '^members|' <<<"$out" | cut -d'|' -f2)
check "the group move takes its 128 members out of the key, the duplicate adds none" test $((before - after)) = 128
check "both indexes verify after the group move" test "$(grep -cx 0 <<<"$out")" = 2
finish
