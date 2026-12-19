#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 5
node_init pending 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start pending || bail "start failed"
out=$(sql pending <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits='f2_granule_rows=128';
CREATE TABLE links(m int,k int,PRIMARY KEY(m,k));
INSERT INTO links SELECT m,(m-1)/1024 FROM generate_series(1,16384) m;
CREATE TABLE facts AS SELECT i m,date '2025-01-01' AS day,'v'||i%250 a,i%19 y FROM generate_series(1,16384) i;
VACUUM (FREEZE,ANALYZE) facts,links;
CREATE INDEX base ON facts USING sift_col(m,day,a,y) WITH(key_order='m,day',preagg='off',track_changes='ctid');
CREATE INDEX rollup ON facts USING sift_scope(m,day) WITH(pairs='links(m,k)',dims='a',measures='y',refresh='manual');
INSERT INTO facts SELECT * FROM facts WHERE m<=1024;
SELECT bool_or(sift._test_f2_slab_flush('base',part_id,key_lo)) FROM sift._test_f2_partitions('base') WHERE has_slab;
CREATE TEMP VIEW work AS
 SELECT coalesce(sum(backend_visits) FILTER (WHERE resource_id IN ('spm_member_lower_bound.visits','pck2_find_block.visits')),0) searches
 FROM sift._test_phases() WHERE phase_id IN ('scope.pair.probe','scope.pair.ckpt_v2');
SET sift.agg_force=on;
SELECT searches FROM work \gset
SELECT sift._test_mem_highwater(true) \g /dev/null
CREATE TEMP TABLE live AS SELECT a,count(*) n,sum(y) s FROM facts WHERE m IN (SELECT m FROM links WHERE k=0) GROUP BY a;
SELECT 'read',searches-:searches,(SELECT coalesce(sum(begins),0) FROM sift._test_mem_highwater() WHERE scope='scope pair map') FROM work;
SELECT searches FROM work \gset
SELECT sift._test_mem_highwater(true) \g /dev/null
CREATE TEMP TABLE every AS SELECT k,count(*) n,sum(y) s FROM facts JOIN links USING(m) GROUP BY k;
SELECT 'every',searches-:searches,(SELECT coalesce(sum(begins),0) FROM sift._test_mem_highwater() WHERE scope='scope pair map') FROM work;
SET sift.agg_force=off;
SET sift.enable_agg=off;
SET sift.enable_scan=off;
CREATE TEMP TABLE expected AS SELECT a,count(*) n,sum(y) s FROM facts WHERE m IN (SELECT m FROM links WHERE k=0) GROUP BY a;
CREATE TEMP TABLE every_expected AS SELECT k,count(*) n,sum(y) s FROM facts JOIN links USING(m) GROUP BY k;
SELECT 'every parity',NOT EXISTS(TABLE every EXCEPT ALL TABLE every_expected) AND NOT EXISTS(TABLE every_expected EXCEPT ALL TABLE every),(SELECT sum(n) FROM every);
SELECT 'parity',NOT EXISTS(TABLE live EXCEPT ALL TABLE expected) AND NOT EXISTS(TABLE expected EXCEPT ALL TABLE live),
 (SELECT sum(n) FROM live),NOT EXISTS(SELECT FROM sift.check('rollup',true));
SQL
) || bail "pending read failed"
while read -r line; do diag "$line"; done <<<"$out"
IFS='|' read -r _ searches maps < <(grep '^read|' <<<"$out")
check "pending rows search at most four members apiece" test "$searches" -le 4096
check "pending rows load no whole pair map" test "$maps" = 0
IFS='|' read -r _ every_searches every_maps < <(grep '^every|' <<<"$out")
check "a read of every key searches at most four members per pending row and loads no whole pair map" test "$every_searches" -le 4096 -a "$every_maps" = 0
check "every key matches the heap" grep -Fxq 'every parity|t|17408' <<<"$out"
check "the lagging groups match the heap and the index verifies" grep -Fxq 'parity|t|2048|t' <<<"$out"
finish
