-- Binary-compatible RelabelType (varchar -> text) equality and IN quals on stored
-- dimensions bind to the column when operator-family and collation permit byte
-- equality. Non-deterministic ICU collations must still decline.
SET sift.test_create_format1 = off;
set client_min_messages = warning;
set jit = off;
set max_parallel_workers_per_gather = 0;

create function pg_temp.check_cube(q text, expected_index text) returns void language plpgsql as $$
declare
  actual jsonb;
  expected jsonb;
  plan jsonb;
  sql_rows text := format('select jsonb_agg(to_jsonb(t) order by t.k) from (%s) t', q);
begin
  set local sift.enable_scan = off;
  set local sift.enable_col_scan = off;
  set local sift.enable_agg = off;
  execute sql_rows into expected;
  set local sift.enable_scan = on;
  set local sift.enable_col_scan = on;
  set local sift.enable_agg = on;
  execute sql_rows into actual;
  if actual is distinct from expected or actual is null then
    raise exception 'parity failed, got %, expected %', actual, expected;
  end if;
  execute 'explain (analyze, verbose, timing off, format json) ' || q into plan;
  plan := plan #> '{0,Plan}';
  if (plan ->> 'Derived Index' = expected_index
      and (plan #>> '{Sift,Derived Coverage,Direct Granules}')::int > 0
      and (plan #>> '{Sift,Granules,Scanned}')::int = 0) is not true then
    raise exception 'expected full % coverage, got % direct, % scanned', expected_index,
      plan #>> '{Sift,Granules,Answered From Stored Aggregates}', plan #>> '{Sift,Granules,Scanned}';
  end if;
end
$$;

create temp table relabel_facts(id int, grp int, ts date, dim_vc varchar(2), dim_txt text, deleted_at date, doc jsonb);
insert into relabel_facts
select i, i % 2, date '2020-01-01' + i % 60, code, code, null,
       jsonb_build_object('m', jsonb_build_object('a', i % 10, 'b', i % 5))
from generate_series(1, 16000) i
cross join lateral (select (array['AA','BB','CC'])[1 + i % 3] as code) d;
vacuum analyze relabel_facts;

begin isolation level repeatable read;
create index relabel_col on relabel_facts using sift_col (id, grp, ts, dim_vc, dim_txt, deleted_at, doc)
  with (key_order='grp, ts', paths='doc.m.* float8', preagg=basic);
create index relabel_agg on relabel_facts using sift_preagg (grp, date_trunc('month', ts::timestamp), dim_vc, dim_txt)
  with (base=relabel_col, unnest='doc.m.*', measures='avg(value), count(distinct id)', granularity=granule)
  where deleted_at is null;

select pg_temp.check_cube($q$
  select x.key k, round(avg((x.value #>> '{}')::float8)::numeric, 8) v, count(distinct id) n
  from relabel_facts cross join lateral jsonb_each(doc->'m') x
  where deleted_at is null and dim_txt = 'AA' group by 1
$q$, 'relabel_agg');

select pg_temp.check_cube($q$
  select x.key k, round(avg((x.value #>> '{}')::float8)::numeric, 8) v, count(distinct id) n
  from relabel_facts cross join lateral jsonb_each(doc->'m') x
  where deleted_at is null and dim_vc = 'AA' group by 1
$q$, 'relabel_agg');

select pg_temp.check_cube($q$
  select x.key k, round(avg((x.value #>> '{}')::float8)::numeric, 8) v, count(distinct id) n
  from relabel_facts cross join lateral jsonb_each(doc->'m') x
  where deleted_at is null and dim_vc in ('AA','CC') group by 1
$q$, 'relabel_agg');

-- Negative case: non-deterministic ICU collation must not bind to the cube.
do $$
declare
  plan jsonb;
  q text := $q$
    select x.key k, round(avg((x.value #>> '{}')::float8)::numeric, 8) v, count(distinct id) n
    from relabel_facts cross join lateral jsonb_each(doc->'m') x
    where deleted_at is null and dim_vc = 'AA' collate nd_relabel group by 1
  $q$;
begin
  if exists (select 1 from pg_collation where collprovider = 'i') then
    create collation nd_relabel (provider = icu, locale = 'und', deterministic = false);
    set local sift.enable_scan = on;
    set local sift.enable_col_scan = on;
    set local sift.enable_agg = on;
    execute 'explain (analyze, verbose, timing off, format json) ' || q into plan;
    plan := plan #> '{0,Plan}';
    if coalesce((plan #>> '{Sift,Derived Coverage,Direct Granules}')::int, 0) > 0 then
      raise exception 'non-deterministic collation unexpectedly used stored aggregates: %', plan #> '{Sift,Derived Coverage}';
    end if;
  end if;
end
$$;
rollback;
