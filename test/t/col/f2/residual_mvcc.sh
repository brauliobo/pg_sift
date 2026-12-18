#!/usr/bin/env bash
. "$SIFT_REPO/test/t/lib/common.bash"
. "$SIFT_REPO/test/t/lib/residual_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing
residual_fixture_init_node rc9mvcc "CREATE EXTENSION dblink;" "start rc9 mvcc server" "install extensions"

out=$({
	residual_fixture_preamble_sql
	cat <<'SQL'
SELECT dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L',
  current_database(), current_user, current_setting('port'),
  split_part(current_setting('unix_socket_directories'), ',', 1))) \g /dev/null
SELECT dblink_exec('writer', 'SET sift.async_maintenance = off') \g /dev/null
SQL
	residual_fixture_schema_sql
	cat <<'SQL'
-- First update + refresh so BATCH_CD is active
UPDATE facts SET amount = amount + 5 WHERE id = 10;
SELECT sift.maintain('facts_pa') \g /dev/null
SQL
	residual_fixture_check_funcs_sql
	cat <<'SQL'
CREATE FUNCTION public.pa_derived(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
  RETURN (jsonb_path_query_first(j, '$.**."Derived Index"') #>> '{}') = 'facts_pa'
     AND coalesce((jsonb_path_query_first(j, '$.**."Derived Coverage"."Direct Granules"') #>> '{}')::int, 0) > 0;
END $$;

-- Hold an old REPEATABLE READ snapshot while writer performs repeated updates, deletes, and pair edits
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT count(*) FROM facts \g /dev/null
SELECT dblink_exec('writer', 'UPDATE facts SET amount = amount + 100 WHERE id IN (10, 11)') \g /dev/null
SELECT dblink_exec('writer', 'DELETE FROM facts WHERE id = 12') \g /dev/null
SELECT dblink_exec('writer', 'UPDATE dim_pairs SET owner_id = 2 WHERE member = 0') \g /dev/null

SELECT 'old_pa',
  public.except_all_parity('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member'),
  public.pa_derived('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member');
SELECT 'old_scope',
  public.except_all_parity('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id'),
  public.scope_derived('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id');
COMMIT;

-- New snapshot sees all committed changes while staying derived
SELECT 'new_pa',
  public.except_all_parity('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member'),
  public.pa_derived('SELECT member, count(*), sum(amount) FROM facts GROUP BY member ORDER BY member');
SELECT 'new_scope',
  public.except_all_parity('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id'),
  public.scope_derived('SELECT p.owner_id, count(*), sum(f.amount) FROM facts f JOIN dim_pairs p ON p.member = f.member GROUP BY p.owner_id ORDER BY p.owner_id');

SELECT dblink_disconnect('writer') \g /dev/null
SQL
} | sql rc9mvcc 2>&1) || { diag "$out"; bail "rc9 residual mvcc test failed"; }

check "old snapshot preagg parity and derived" grep -qx 'old_pa|t|t' <<<"$out"
check "old snapshot scope parity and derived" grep -qx 'old_scope|t|t' <<<"$out"
check "new snapshot preagg parity and derived" grep -qx 'new_pa|t|t' <<<"$out"
check "new snapshot scope parity and derived" grep -qx 'new_scope|t|t' <<<"$out"
