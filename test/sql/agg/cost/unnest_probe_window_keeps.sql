\set ON_ERROR_STOP on
SET client_min_messages=warning;
LOAD 'pg_sift';
SET sift.async_maintenance=off;
SET sift.explain_refusals=on;
SET jit=off;
SET max_parallel_workers_per_gather=0;
SET max_parallel_maintenance_workers=0;
SET work_mem='64MB';
SET maintenance_work_mem='96MB';
CREATE TEMP TABLE dim_a(k1 int PRIMARY KEY,attr1 int,attr2 int);
INSERT INTO dim_a SELECT i,i%3,i%5 FROM generate_series(0,47)i;
CREATE TEMP TABLE dim_b(k1 int PRIMARY KEY,k2 int);
INSERT INTO dim_b SELECT i,i%4 FROM generate_series(0,47)i;
CREATE TEMP TABLE t_fact(k int PRIMARY KEY,k1 int,d date,doc jsonb);
INSERT INTO t_fact
 SELECT i,i/500,date '2012-01-01'+(i*37)%730,
        jsonb_build_array(jsonb_build_object('code','a','v',i%9),jsonb_build_object('code','b','v',i%7))
 FROM generate_series(0,23999)i;
CREATE INDEX t_probe ON t_fact(k1,d);
VACUUM (FREEZE,ANALYZE) t_fact,dim_a,dim_b;
CREATE INDEX t_col ON t_fact USING sift_col(k,k1,d,doc)
 WITH(key_order='k1,d',paths='doc[]{code text, v float8}',preagg='off');
CREATE TEMP TABLE checks(kind text PRIMARY KEY,n int,provider text,raw int,pg int,touches int,refused bool);
CREATE PROCEDURE pg_temp.probe(kind text,axis text) LANGUAGE plpgsql AS $$
DECLARE
 q text:=format($q$
 WITH chosen AS MATERIALIZED (
   SELECT a.* FROM dim_a a JOIN dim_b b USING(k1) WHERE b.k2=1
 ), active AS (
   SELECT f.k,f.doc,a.attr1,a.attr2,'a'::text slot FROM t_fact f JOIN chosen a USING(k1)
   WHERE d BETWEEN '2012-01-01' AND %1$L
   UNION ALL
   SELECT f.k,f.doc,a.attr1,a.attr2,'b'::text slot FROM t_fact f JOIN chosen a USING(k1)
   WHERE d BETWEEN '2013-01-01' AND %2$L
 )
 SELECT slot,%3$s axis,count(DISTINCT k) n,avg(v::float8)
 FROM active CROSS JOIN LATERAL jsonb_to_recordset(doc) m(code text,v float8)
 GROUP BY 1,2
 $q$,date '2012-01-01'+30,date '2013-01-01'+30,axis);
 j jsonb;
 p jsonb;
 s jsonb;
 pg int;
BEGIN
 SET LOCAL sift.enable_agg=off;
 SET LOCAL sift.enable_scan=off;
 SET LOCAL sift.enable_col_scan=off;
 EXECUTE 'CREATE TEMP TABLE expected AS '||q;
 EXECUTE 'EXPLAIN (ANALYZE,BUFFERS,TIMING OFF,FORMAT JSON) '||q INTO j;
 p:=j#>'{0,Plan}';
 IF jsonb_path_exists(p,'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="t_col")') THEN
   RAISE EXCEPTION 'Accelerated reference';
 END IF;
 -- All test tables and indexes are TEMP; local blocks measure the query work
 -- without shared catalog/syscache lookup noise that varies by 1 across DBs.
 pg:=(p->>'Local Hit Blocks')::int+(p->>'Local Read Blocks')::int;
 SET LOCAL sift.enable_agg=on;
 SET LOCAL sift.enable_scan=on;
 SET LOCAL sift.enable_col_scan=on;
 -- Materialize and warm one-time catalog caches before measuring query buffers.
 EXECUTE 'CREATE TEMP TABLE got AS '||q;
 IF current_setting('server_version_num')::int >= 180000 THEN
   EXECUTE 'EXPLAIN (ANALYZE,BUFFERS,TIMING OFF,FORMAT JSON,SIFT) '||q INTO j;
 ELSE
   EXECUTE 'EXPLAIN (ANALYZE,BUFFERS,TIMING OFF,FORMAT JSON) '||q INTO j;
 END IF;
 IF (SELECT count(DISTINCT slot) FROM expected)<>2 OR
    EXISTS((TABLE expected EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE expected)) THEN
   RAISE EXCEPTION 'Invalid result for %',kind;
 END IF;
 p:=j#>'{0,Plan}';
 s:=jsonb_path_query_first(p,'strict $.** ? (exists(@."Custom Plan Provider"))');
 INSERT INTO checks VALUES(kind,(SELECT count(*) FROM got),s->>'Custom Plan Provider',
   (s#>>'{Sift,Granules,Scanned}')::int,pg,
   (p->>'Local Hit Blocks')::int+(p->>'Local Read Blocks')::int,
   coalesce((j#>>'{0,Sift Refusals}') LIKE '%normal plan is estimated cheaper%',false));
 DROP TABLE expected,got;
END$$;
CALL pg_temp.probe('one','attr1');
CALL pg_temp.probe('pair','jsonb_build_array(attr1,attr2)');
CALL pg_temp.probe('composition','code');
CALL pg_temp.probe('total','NULL::int');
TABLE checks;
\if :{?strict}
\if :strict
DO $$BEGIN
 IF EXISTS (SELECT FROM checks WHERE provider IS DISTINCT FROM 'Sift Aggregate' OR
            raw IS NULL OR raw<1 OR refused OR touches>=pg) THEN
   RAISE EXCEPTION 'Keep the lower-touch aggregate for both windows';
 END IF;
END$$;
\endif
\endif
