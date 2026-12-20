-- A primary key on the fact id must not hide stored distinct id sets on a
-- map-expansion preagg when grouping omits the map key.
set client_min_messages = warning;
set jit = off;
set max_parallel_workers_per_gather = 0;

create function pg_temp.check_cube(label text, q text, expected_index text)
returns text language plpgsql as $$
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
    raise exception '%: parity failed, got %, expected %', label, actual, expected;
  end if;
  execute 'explain (analyze, verbose, timing off, format json) ' || q into plan;
  plan := plan #> '{0,Plan}';
  if (plan ->> 'Derived Index' = expected_index
      and (plan #>> '{Sift,Derived Coverage,Direct Granules}')::int > 0
      and (plan #>> '{Sift,Granules,Scanned}')::int = 0) is not true then
    raise exception '%: expected full % coverage, got % direct, % scanned (index %, reason %)',
      label, expected_index,
      plan #>> '{Sift,Derived Coverage,Direct Granules}',
      plan #>> '{Sift,Granules,Scanned}',
      plan ->> 'Derived Index',
      plan #>> '{Sift,Fallback Reason}';
  end if;
  return label || ': ok';
end
$$;

create temp table facts(
  id int not null,
  entity_id int,
  ts date,
  s int,
  deleted_at date,
  doc jsonb
);
insert into facts
select i, i % 4, date '2020-01-01' + i % 60, i % 3, null,
       jsonb_build_object('m', jsonb_build_object('a', i % 10, 'b', i % 5))
from generate_series(1, 10000) i;
vacuum analyze facts;

begin isolation level repeatable read;
create index fcol on facts using sift_col (id, entity_id, ts, s, deleted_at, doc)
  with (key_order='entity_id, ts', paths='doc.m.* float8', preagg=basic);
create index fday on facts using sift_preagg (entity_id, ts, s)
  with (base=fcol, unnest='doc.m.*', measures='avg(value), count(distinct id), per_fact', granularity=granule)
  where deleted_at is null;

\set q 'select entity_id k, count(distinct id) n from facts cross join lateral jsonb_each(doc->''m'') x where deleted_at is null group by 1'
select pg_temp.check_cube('no_pk', :'q', 'fday');

alter table pg_temp.facts add primary key (id);
select pg_temp.check_cube('with_pk', :'q', 'fday');
rollback;
