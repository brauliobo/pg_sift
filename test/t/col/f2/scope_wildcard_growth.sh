#!/usr/bin/env bash
# New keys under a wildcard measure of a complete scope summary: each small batch adds its keys in place, one granule and
# no full build, while every key reads as plain PostgreSQL computes it
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
. "${SIFT_REPO:?}/test/t/lib/scope_delta.bash"
plan 11
node_init growth 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start growth || bail "start failed"
out=$({ scope_batch_sql; cat <<'SQL'
CREATE FUNCTION pg_temp.diff() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE bad bigint:=0; b bigint; q text;
BEGIN
 FOR q IN SELECT format($q$SELECT kind,count(*) n,sum((scores->>'p')::float8) p,sum((scores->>'r')::float8) r,
   sum((scores->>'s')::float8) s,sum((scores->>'t')::float8) t,count(scores->'s') sn,max((scores->>'t')::float8) tx,
   count(*) FILTER (WHERE (scores->>'s')::float8>=2 AND (scores->>'s')::float8<4) sb
   FROM facts WHERE m IN (SELECT m FROM links WHERE active AND k=%s)%s GROUP BY kind$q$,k,d)
  FROM generate_series(0,15,3) k,unnest(ARRAY['',$d$ AND day BETWEEN '2025-01-01' AND '2025-01-03'$d$]) d LOOP
  EXECUTE 'CREATE TEMP TABLE got AS '||q;
  SET LOCAL sift.enable_agg=off; SET LOCAL sift.enable_scan=off; SET LOCAL sift.agg_force=off;
  EXECUTE 'CREATE TEMP TABLE want AS '||q;
  SET LOCAL sift.enable_agg=on; SET LOCAL sift.enable_scan=on; SET LOCAL sift.agg_force=on;
  SELECT count(*) INTO b FROM ((TABLE got EXCEPT ALL TABLE want) UNION ALL (TABLE want EXCEPT ALL TABLE got)) x;
  bad:=bad+b;
  DROP TABLE got,want;
 END LOOP;
 RETURN bad;
END $$;
SET sift.agg_force=on;
PREPARE grow(jsonb) AS INSERT INTO facts SELECT i,'2025-01-02',1,'v1','v1','v1',1,2,$1 FROM generate_series(1,128) i;
EXECUTE grow('{"p":3}');
SELECT pg_temp.work('stable');
EXECUTE grow('{"r":3}');
SELECT pg_temp.work('first');
EXECUTE grow('{"s":3}');
SELECT pg_temp.work('second');
SELECT pg_temp.work('idle');
SELECT 'verified',count(*) FROM sift.check('rollup',true);
SELECT 'values',sum((scores->>'r')::float8),sum((scores->>'s')::float8)
 FROM facts WHERE m IN (SELECT m FROM links WHERE active AND k=0);
SELECT 'parity-second',pg_temp.diff();
EXECUTE grow('{"t":1,"s":2}');
SELECT pg_temp.work('together');
EXECUTE grow('{"q":5}');
SELECT pg_temp.work('missing');
SELECT 'parity-together',pg_temp.diff();
EXECUTE grow('{"s":null,"t":null}');
SELECT pg_temp.work('null');
SELECT 'parity-null',pg_temp.diff();
SELECT 'verified-end',count(*) FROM sift.check('rollup',true);
SQL
} | sql growth) || bail "growth setup or maintenance failed"
while read -r line; do diag "$line"; done <<<"$out"
for tag in stable first second together missing; do
 IFS='|' read -r name full gran maps wal steps pending reason < <(grep "^$tag|" <<<"$out")
 check "$tag batch uses at most one new granule and no full builds" test "$full" = 0 -a "$gran" -le 1
done
check "five appends reuse membership" awk -F'|' '/^(stable|first|second|together|missing)\|/ {n++; maps+=$4} END {exit !(n==5 && maps==0)}' <<<"$out"
check "each append settles within three steps and 512 KiB WAL" awk -F'|' '
 /^(stable|first|second|together|missing)\|/ && $5<=524288 && $6<=3 && $7=="f" {n++}
 END {exit n!=5}' <<<"$out"
check "settled summary has no further work" grep -Fxq 'idle|0|0|0|0|1|f|none' <<<"$out"
check "both new buckets survive maintenance and verify" bash -c 'grep -Fxq "verified|0" <<<"$1" && grep -Fxq "values|384|384" <<<"$1"' _ "$out"
check "old and new keys read as plain PostgreSQL after each growth" bash -c '
 grep -Fxq "parity-second|0" <<<"$1" && grep -Fxq "parity-together|0" <<<"$1"' _ "$out"
check "JSON nulls under new keys read as plain PostgreSQL and verify" bash -c '
 grep -Fxq "parity-null|0" <<<"$1" && grep -Fxq "verified-end|0" <<<"$1"' _ "$out"
finish
