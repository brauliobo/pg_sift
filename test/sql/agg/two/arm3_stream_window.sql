\set ON_ERROR_STOP on
SET client_min_messages=warning;
LOAD 'pg_sift';
SET jit=off;
SET sift.async_maintenance=off;
SET max_parallel_workers_per_gather=0;
SET max_parallel_maintenance_workers=0;
SET work_mem='64MB';
SET maintenance_work_mem='96MB';
CREATE TEMP TABLE dim_entity(id int PRIMARY KEY,kind text NOT NULL);
INSERT INTO dim_entity SELECT i,'k'||(i%4) FROM generate_series(0,127)i;
CREATE TEMP TABLE dim_group_members(gid int,entity_id int,PRIMARY KEY(gid,entity_id));
INSERT INTO dim_group_members SELECT i/4%4,i FROM generate_series(0,127)i;
CREATE TEMP TABLE dim_rules(id int PRIMARY KEY,kind text,tag text,code text,label_a text,label_b text,ids int[]);
INSERT INTO dim_rules
 SELECT i,'k'||(i%4),'t'||(i/4%16),'c'||(i/64),
        'a'||(i/4%4),CASE WHEN i/4%11<>0 THEN 'b'||(i/64%5) END,NULL
 FROM generate_series(0,16383)i;
CREATE UNIQUE INDEX rule_key ON dim_rules(kind,tag,code);
CREATE TEMP TABLE facts(id int PRIMARY KEY,entity_id int NOT NULL,event_date date NOT NULL,
 zone int,doc jsonb,inactive timestamp);
INSERT INTO facts
 SELECT i,i/128,date '2010-01-01'+CASE WHEN i%128<6 THEN 14+i%128/2*10+i%2*31 ELSE 100+i%128 END
 +CASE WHEN i>=16338 THEN 365 ELSE 0 END,i%3,
 jsonb_build_object('items',jsonb_build_array(
   jsonb_build_object('tag','t'||(i%16),'code','c'||(i%23),'flag','x','val',i%9),
   jsonb_build_object('tag','t'||(i%16),'code','c'||(i%23+1),'flag','y','val',i%9+1),
   jsonb_build_object('tag','t'||(i%16),'code','c'||(i%23+2),'flag','z','val',i%9+2)))
 || CASE WHEN i%13=0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,NULL
 FROM generate_series(0,16383)i;
CREATE INDEX by_day ON facts(event_date,entity_id);
VACUUM(FREEZE,ANALYZE) dim_entity,dim_group_members,dim_rules,facts;
CREATE INDEX entity_log ON dim_entity USING sift_col(id) WITH(track_changes='id');
CREATE INDEX rules_log ON dim_rules USING sift_col(id) WITH(track_changes='id');
CREATE INDEX facts_col ON facts USING sift_col(id,entity_id,event_date,zone,doc,inactive)
 WITH(key_order='entity_id,event_date',time_slice='1 year',
      paths='doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',preagg='off');
CREATE TEMP TABLE checks(stage text,engine text,n int,arms int,streamed int,stored_arms int,raw int,stored int,
 probes bigint,rule_rows bigint,touches bigint,ms numeric,PRIMARY KEY(stage,engine));
CREATE PROCEDURE pg_temp.probe(stage text,days int,axis_expr text) LANGUAGE plpgsql AS $$
DECLARE
 q text:=format($q$
WITH chosen AS MATERIALIZED (
 SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid=1)
), slots(slot) AS (VALUES ('p'),('q')), active AS NOT MATERIALIZED (
 SELECT f.id,f.entity_id,e.kind,f.doc,'p'::text slot,%1$s axis
 FROM facts f JOIN chosen e ON e.id=f.entity_id
 WHERE inactive IS NULL AND event_date BETWEEN '2010-01-15' AND %2$L
 UNION ALL
 SELECT f.id,f.entity_id,e.kind,f.doc,'q'::text slot,%1$s axis
 FROM facts f JOIN chosen e ON e.id=f.entity_id
 WHERE inactive IS NULL AND event_date BETWEEN '2010-02-15' AND %3$L
), expanded AS NOT MATERIALIZED (
 SELECT f.id,entity_id,slot,axis,
   CASE WHEN jsonb_exists(doc,'fixed') THEN i.tag ELSE r.label_a END a,
   CASE WHEN jsonb_exists(doc,'fixed') THEN i.code ELSE r.label_b END b,i.flag,i.val
 FROM active f CROSS JOIN LATERAL jsonb_to_recordset(doc['items']) i(tag text,code text,flag text,val float8)
 LEFT JOIN LATERAL (SELECT label_a,label_b FROM dim_rules m
 WHERE coalesce(ids,'{}'::int[])='{}'::int[] AND label_a IS NOT NULL AND m.kind=f.kind AND m.tag=i.tag AND m.code=i.code
 AND NOT jsonb_exists(doc,'fixed') LIMIT 1) r ON true
 WHERE i.val IS NOT NULL
), cells AS (
 SELECT id,entity_id,slot,axis,a,b,avg(val) v,count(id) FILTER(WHERE flag='x') x,
 count(id) FILTER(WHERE flag='y') y,count(id) FILTER(WHERE flag='z') z,count(id) n
 FROM expanded WHERE a IS NOT NULL GROUP BY 1,2,3,4,5,6
 UNION ALL
 SELECT id,entity_id,slot,axis,a,NULL::text,avg(val),count(id) FILTER(WHERE flag='x'),
 count(id) FILTER(WHERE flag='y'),count(id) FILTER(WHERE flag='z'),count(id)
 FROM expanded WHERE a IS NOT NULL GROUP BY 1,2,3,4,5
 UNION ALL
 SELECT id,entity_id,slot,axis,NULL::text,NULL::text,avg(val),count(id) FILTER(WHERE flag='x'),
 count(id) FILTER(WHERE flag='y'),count(id) FILTER(WHERE flag='z'),count(id)
 FROM expanded GROUP BY 1,2,3,4
)
SELECT slot,axis,a,b,avg(v),sum(x) sx,sum(y) sy,sum(z) sz,sum(n) sn,count(DISTINCT id) nf,
 count(DISTINCT entity_id) ne,count(DISTINCT id) FILTER(WHERE v>=8) hi,count(DISTINCT id) FILTER(WHERE v<6) lo,
 count(DISTINCT id) FILTER(WHERE v>6 AND v<8) mid,count(DISTINCT id) FILTER(WHERE v<=6) low
FROM slots LEFT JOIN cells USING(slot) GROUP BY 1,2,3,4
$q$,axis_expr,date '2010-01-15'+days-1,date '2010-02-15'+days-1);
 j jsonb;
 p jsonb;
 g jsonb;
 fast bool;
 dst text;
 probes bigint;
 rule_rows bigint;
BEGIN
 FOREACH fast IN ARRAY ARRAY[false,true] LOOP
   PERFORM set_config('sift.enable_agg',fast::text,true),set_config('sift.enable_scan',fast::text,true),
           set_config('sift.enable_col_scan',fast::text,true);
   dst:=CASE WHEN fast THEN 'got' ELSE 'wanted' END;
   -- Materialize and warm one-time catalog caches before measuring query buffers.
   EXECUTE 'CREATE TEMP TABLE '||dst||' AS '||q;
   probes:=pg_stat_get_xact_numscans('rule_key'::regclass);
   rule_rows:=pg_stat_get_xact_tuples_returned('dim_rules'::regclass);
   IF current_setting('server_version_num')::int >= 180000 THEN
     EXECUTE 'EXPLAIN (ANALYZE,BUFFERS,TIMING OFF,FORMAT JSON,SIFT) '||q INTO j;
   ELSE
     EXECUTE 'EXPLAIN (ANALYZE,BUFFERS,TIMING OFF,FORMAT JSON) '||q INTO j;
   END IF;
   probes:=pg_stat_get_xact_numscans('rule_key'::regclass)-probes;
   rule_rows:=pg_stat_get_xact_tuples_returned('dim_rules'::regclass)-rule_rows;
   p:=j#>'{0,Plan}';
   g:=p#>'{Sift,Granules}';
   IF fast THEN
     IF days = 1 AND stage = 'base' THEN
       IF p->>'Custom Plan Provider' IS NOT NULL THEN
         RAISE EXCEPTION 'Expected native plan for %',stage;
       END IF;
     ELSIF p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate'
       OR (p->>'Input Aggregate Count')::int IS DISTINCT FROM 3 OR g IS NULL THEN
       RAISE EXCEPTION 'Expected three-arm plan for %',stage;
     END IF;
     IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
       RAISE EXCEPTION 'Parity failed for %',stage;
     END IF;
   ELSIF jsonb_path_exists(j,'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="facts_col")')
     OR (SELECT count(DISTINCT slot) FROM wanted WHERE nf>0)<>2 THEN
     RAISE EXCEPTION 'Invalid reference for %',stage;
   END IF;
   INSERT INTO checks VALUES(stage,CASE WHEN fast THEN 'sift' ELSE 'pg' END,(SELECT count(*) FROM wanted),
     (p->>'Input Aggregate Count')::int,coalesce((p->>'Streamed Arms')::int,0),
     coalesce((p->>'Stored Preaggregate Arms')::int,0),(g->>'Scanned')::int,
     (g->>'Answered From Stored Aggregates')::int,probes,rule_rows,
     -- All test tables and indexes are TEMP; local blocks measure the query work
     -- without shared catalog/syscache lookup noise that varies by 1 across DBs.
     (p->>'Local Hit Blocks')::bigint+(p->>'Local Read Blocks')::bigint,(j#>>'{0,Execution Time}')::numeric);
 END LOOP;
 DROP TABLE wanted,got;
END$$;
CALL pg_temp.probe('base',1,'NULL::jsonb');
CALL pg_temp.probe('base_wide',31,'NULL::jsonb');
SELECT $$entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label_a, label_b) $$ ||
       $$where COALESCE(ids, '{}'::integer[]) = '{}'::integer[] AND label_a IS NOT NULL bypass doc.fixed$$ lookup \gset
CREATE INDEX monthly ON facts USING sift_preagg(entity_id,date_trunc('month',event_date::timestamp))
 WITH(base='facts_col',unnest='doc.items',dims='label_a, label_b',
      measures='avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',element_enum=flag,list_lookup=:'lookup',granularity=part) WHERE inactive IS NULL;
CREATE INDEX daily ON facts USING sift_preagg(entity_id,event_date)
 WITH(base='facts_col',unnest='doc.items',dims='label_a, label_b',
      measures='avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',element_enum=flag,list_lookup=:'lookup',granularity=granule) WHERE inactive IS NULL;
CALL pg_temp.probe('indexed',1,'NULL::jsonb');
CALL pg_temp.probe('extra',31,$$jsonb_build_object('zone',zone)$$);
CALL pg_temp.probe('wide',31,'NULL::jsonb');
CREATE TEMP TABLE coverage AS
 SELECT 'clean'::text AS stage,relation,state,live_rows,dirty_granules FROM sift.status()
 WHERE relation IN ('facts_col'::regclass,'monthly'::regclass,'daily'::regclass);
UPDATE facts SET inactive='2011-01-01' WHERE id=512;
DO $$BEGIN PERFORM sift.maintain('monthly'); END$$;
DO $$BEGIN PERFORM sift.maintain('daily'); END$$;
INSERT INTO coverage
 SELECT 'patched',relation,state,live_rows,dirty_granules FROM sift.status()
 WHERE relation IN ('facts_col'::regclass,'monthly'::regclass,'daily'::regclass);
CALL pg_temp.probe('patched',1,'NULL::jsonb');
SELECT stage,engine,n,arms,streamed,stored_arms,raw,stored,probes,rule_rows,
 CASE WHEN engine='sift' THEN sign(touches-(SELECT touches FROM checks WHERE stage=c.stage AND engine='pg')) END touches_vs_pg
FROM checks c;
SELECT * FROM coverage ORDER BY stage,relation::text;
DO $$BEGIN
 IF (SELECT count(*) FROM checks)<>12 OR EXISTS (SELECT FROM checks WHERE engine='sift'
     AND (n<=0 OR touches IS NULL OR
          (stage IN ('base_wide','wide') AND (raw IS NULL OR stored IS NULL OR raw+stored=0)) OR
          (stage='base_wide' AND (streamed<>3 OR raw<1 OR stored<>0 OR probes<1 OR rule_rows<>0))))
   OR (SELECT count(*) FROM coverage)<>6 OR EXISTS (SELECT FROM coverage
     WHERE (stage='clean' OR relation<>'monthly'::regclass) AND live_rows IS DISTINCT FROM 16384) THEN
   RAISE EXCEPTION 'Missing control, plan work or clean coverage';
 END IF;
END$$;
\if :{?strict}
\if :strict
DO $$BEGIN
 IF EXISTS (SELECT FROM checks c JOIN checks b ON b.engine=c.engine
    AND b.stage=CASE WHEN c.stage='wide' THEN 'base_wide' ELSE 'base' END
    WHERE c.engine='sift' AND (
      (c.stage='wide' AND (c.streamed<>2 OR c.stored_arms<>1 OR c.raw>b.raw OR c.probes>b.probes OR c.rule_rows>0 OR c.touches>2*b.touches)) OR
      (c.stage IN ('extra','patched') AND c.touches>2*b.touches)))) THEN
    RAISE EXCEPTION 'Share one scan and one lookup across all three arms for sparse windows';
 END IF;
END$$;
\endif
\endif
\if :{?coverage}
\if :coverage
DO $$BEGIN
 IF EXISTS (SELECT FROM coverage WHERE stage='patched' AND live_rows IS DISTINCT FROM 16384) THEN
   RAISE EXCEPTION 'Refresh the changed input and retain coverage of its entire part';
 END IF;
END$$;
\endif
\endif
DROP PROCEDURE pg_temp.probe(text,int,text);
DROP TABLE checks,coverage,facts,dim_rules,dim_group_members,dim_entity;
