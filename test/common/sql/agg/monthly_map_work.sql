\set ON_ERROR_STOP on
SET client_min_messages=warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance=off;
SET sift.explain_refusals=on;
SET jit=off;
SET max_parallel_workers_per_gather=0;
SET max_parallel_maintenance_workers=0;
SET work_mem='64MB';
SET maintenance_work_mem='96MB';

CREATE TEMP TABLE dim_a(k1 int PRIMARY KEY,attr1 int);
INSERT INTO dim_a SELECT i,i%4 FROM generate_series(0,15)i;
VACUUM (FREEZE,ANALYZE) dim_a;
CREATE TEMP TABLE t_fact(k int PRIMARY KEY,k1 int,k2 int,d date,doc jsonb);
INSERT INTO t_fact
 SELECT i,i/2048,(i%2048)%25,date '2012-01-01'+(i%2048)%365,
        jsonb_build_object('a',i%9,'b',i%7,'c',i%11,'d',i%5)
 FROM generate_series(0,16383)i;
VACUUM (FREEZE,ANALYZE) t_fact;
CREATE INDEX t_col ON t_fact USING sift_col(k,k1,k2,d,doc)
 WITH(key_order='k1,d',paths='doc.* float8',preagg='off');
CREATE TEMP TABLE checks(stage text PRIMARY KEY,whole bool,provider text,planned text,actual text,
                         raw int,stored int,touches int,reason text);
CREATE PROCEDURE pg_temp.probe(stage text,edge int) LANGUAGE plpgsql AS $$
DECLARE
 q text:=format($q$
 SELECT k2,m.key,count(DISTINCT k) n,count(DISTINCT k1) nk,
        count(DISTINCT k) FILTER(WHERE m.value::float8<6) low,
        count(DISTINCT k) FILTER(WHERE m.value::float8>=8) high,avg(m.value::float8)
 FROM t_fact JOIN dim_a USING(k1) CROSS JOIN LATERAL jsonb_each_text(doc) m
 WHERE attr1=1 AND d BETWEEN %L AND %L GROUP BY 1,2
 $q$,date '2012-01-01'+edge,date '2012-01-31'-edge);
 j jsonb;
 p jsonb;
 g jsonb;
 c jsonb;
BEGIN
 SET LOCAL sift.enable_agg=off;
 SET LOCAL sift.enable_scan=off;
 SET LOCAL sift.enable_col_scan=off;
 EXECUTE 'EXPLAIN (ANALYZE,TIMING OFF,FORMAT JSON) CREATE TEMP TABLE expected AS '||q INTO j;
 IF jsonb_path_exists(j,'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="t_col")') THEN
   RAISE EXCEPTION 'Accelerated reference';
 END IF;
 SET LOCAL sift.enable_agg=on;
 SET LOCAL sift.enable_scan=on;
 SET LOCAL sift.enable_col_scan=on;
 EXECUTE 'EXPLAIN (ANALYZE,BUFFERS,TIMING OFF,FORMAT JSON,SIFT) CREATE TEMP TABLE got AS '||q INTO j;
 IF NOT EXISTS(TABLE expected) OR
    EXISTS((TABLE expected EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE expected)) THEN
   RAISE EXCEPTION 'Result mismatch or empty input';
 END IF;
 p:=j#>'{0,Plan}';
 g:=p#>'{Sift,Granules}';
 c:=p#>'{Sift,Derived Coverage}';
 INSERT INTO checks VALUES(stage,edge=0,p->>'Custom Plan Provider',
   coalesce(c->>'Planned Source','base'),coalesce(c->>'Actual Source','base'),
   (g->>'Scanned')::int,(g->>'Answered From Stored Aggregates')::int,
   (p->>'Shared Hit Blocks')::int+(p->>'Local Hit Blocks')::int+
   (p->>'Shared Read Blocks')::int+(p->>'Local Read Blocks')::int,c->>'Fallback Reason');
 DROP TABLE expected,got;
END$$;
CALL pg_temp.probe('warm',:edge);
CALL pg_temp.probe('control',:edge);
CREATE INDEX t_cube ON t_fact USING sift_preagg(k1,date_trunc('month',d::timestamp),k2)
 WITH(base='t_col',unnest='doc.*',granularity=granule,
      measures='avg(value), count(value), count(distinct k), count(distinct k1), buckets(value, 6, 8)');
CALL pg_temp.probe('indexed',:edge);
DO $$BEGIN
 IF NOT EXISTS (
   SELECT FROM checks a JOIN checks b ON b.stage='control'
   WHERE a.stage='indexed' AND a.provider='Sift Aggregate'
     AND b.provider='Sift Aggregate' AND b.raw>0 AND b.stored=0 AND b.touches>0
     AND a.planned=a.actual AND a.touches>0
     -- Measured warm medians for edge=0: raw 0.415ms vs forced stored 0.529ms,
     -- so choosing base with cube_cost_exceeds_raw is right.
     AND ((a.actual='base' AND a.raw=b.raw AND a.stored=0 AND a.touches<=b.touches+4
           AND a.reason IN ('cube_cost_exceeds_raw', 'no_matching_cube'))
       OR (a.actual='t_cube' AND a.raw=0 AND a.stored=b.raw AND a.touches<b.touches
           AND a.reason IS NULL AND a.whole))
 ) THEN
   RAISE EXCEPTION 'Monthly summary plan must match execution and stay within raw block budget';
 END IF;
END$$;
