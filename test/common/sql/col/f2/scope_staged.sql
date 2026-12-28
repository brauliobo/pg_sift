\if :{?extra_keys}
\else
\set extra_keys 123
\endif
CREATE FUNCTION step(regclass,int,int,OUT more bool,OUT step_bytes bigint,OUT wal_bytes bigint,OUT busy bool)
 LANGUAGE C STRICT AS 'pg_sift','sift_test_maint_budgeted_step';
SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024';
CREATE TABLE links(m int NOT NULL,k int NOT NULL,active bool NOT NULL);
CREATE UNIQUE INDEX direct ON links(m,k) WHERE active;
INSERT INTO links SELECT m,(m-1)/1024,true FROM generate_series(1,16384) m;
CREATE TABLE facts AS
SELECT i id,i m,date '2025-01-01'+i%31 AS day,i%5 kind,'v'||i%250 a,'v'||i%10 b,'v'||i%8 c,
 i%17 x,i%19 y,(SELECT string_agg(md5(i::text||j::text),'') FROM generate_series(1,9) j) pad,
 jsonb_build_object('p',i%7,'q',i%9) attrs FROM generate_series(1,16384) i;
VACUUM (FREEZE,ANALYZE) facts,links;
CREATE INDEX base ON facts USING sift_col(id,m,day,kind,a,b,c,x,y,pad,attrs)
 WITH(key_order='m,day',paths='attrs.* float8',preagg='off',track_changes='ctid');
SET sift.test_limits='f2_granule_rows=128';
CREATE INDEX rollup ON facts USING sift_scope(m,day)
 WITH(pairs='links(m,k) using direct',dims='kind,a,b,c',measures='x,y,attrs.*: [2, 4]',refresh='manual');
INSERT INTO facts SELECT 16384+i,i,'2025-01-02',1,'v1','v1','v1',1,2,md5(i::text),
 '{"r":3,"s":4}'::jsonb||(SELECT jsonb_object_agg('k'||j,j) FROM generate_series(1,:extra_keys) j) FROM generate_series(1,128) i;
SELECT bool_or(sift._test_f2_slab_flush('base',part_id,key_lo)) FROM sift._test_f2_partitions('base') WHERE has_slab \g /dev/null
