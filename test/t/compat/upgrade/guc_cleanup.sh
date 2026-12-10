#!/usr/bin/env bash
# 5.1 -> 6.0 extension upgrade removed-GUC cleanup and file-setting warnings:
#  - clean upgrades emit no cleanup notices or warnings
#  - removed sift.* settings in pg_db_role_setting (database, role, role-in-database, role-all) are automatically reset
#    while active 6.0 sift.* settings and non-sift settings stay untouched, and subsequent sessions emit no warnings
#  - insufficient_privilege on pg_db_role_setting or pg_file_settings never aborts cleanup
#  - removed sift.* settings in postgresql.auto.conf and postgresql.conf emit actionable warnings naming the exact
#    ALTER SYSTEM RESET / sourcefile:sourceline, SELECT pg_reload_conf(), and the PostgreSQL restart needed to clear
#    the postmaster placeholder
#  - the -1 (unlimited) of sift.backend_cache_kb, which 6.0 no longer takes, is reset as a removed setting is; a cap in kB stays
. "${SIFT_REPO:?}/test/t/lib/common.bash"

q() { local db=$1; shift; PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir ug)/sock" -p "$(port ug)" -U postgres -d "$db" "${@/#/--command=}"; }
qn() { local user=$1 db=$2; shift 2; PGOPTIONS="-c client_min_messages=notice" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(dir ug)/sock" -p "$(port ug)" -U "$user" -d "$db" "${@/#/--command=}" 2>"$TAPDIR/err.txt"; }

plan 32
node_init ug 25 "sift.async_maintenance = on"
sed_i "/^sift\.test_/d;/^sift\.col_build_source/d" "$(dir ug)/data/postgresql.conf"
node_start ug || bail "start failed"

# 1. Clean 5.1 -> 6.0 upgrade is completely silent
q postgres "CREATE DATABASE clean_db" "CREATE DATABASE app" "CREATE DATABASE file_db" "CREATE DATABASE clean_after" >/dev/null || bail "db setup failed"
q clean_db "CREATE EXTENSION pg_sift VERSION '5.1'" >/dev/null || bail "5.1 install failed"
qn postgres clean_db "ALTER EXTENSION pg_sift UPDATE TO '6.0'" >/dev/null; rc=$?
check "clean 5.1 -> 6.0 upgrade succeeds" test $rc -eq 0
check "clean upgrade emits no upgrade cleanup notice or warning" test "$(grep -c -E 'pg_sift 6\.0 upgrade:|WARNING:' "$TAPDIR/err.txt")" == 0
cache_default=$(q clean_db "LOAD 'pg_sift'" "SELECT boot_val FROM pg_settings WHERE name = 'sift.backend_cache_kb'") || bail "cannot read backend cache default"

# 2. Stale removed sift.* settings in pg_db_role_setting across all scopes + active 6.0 & non-sift settings preserved
q app "CREATE EXTENSION pg_sift VERSION '5.1'" >/dev/null || bail "5.1 install on app failed"
q postgres "CREATE ROLE app_role LOGIN" \
	"ALTER DATABASE app SET sift.col_auto_merge = off" \
	"ALTER DATABASE app SET sift.enable_agg = off" \
	"ALTER DATABASE app SET work_mem = '32MB'" \
	"ALTER ROLE app_role SET sift.eval_methods = 'unit_rewrite'" \
	"ALTER ROLE app_role SET sift.simd = 'scalar'" \
	"ALTER ROLE app_role IN DATABASE app SET sift.col_format_minor = 4" \
	"ALTER ROLE app_role IN DATABASE app SET sift.enable_col_scan = off" \
	"ALTER ROLE ALL SET sift.table_auto_defrag = off" \
	"ALTER ROLE ALL SET sift.backend_cache_kb = 1024" \
	"UPDATE pg_db_role_setting SET setconfig = setconfig || ARRAY['sift.backend_cache_kb=-1'] WHERE setdatabase = (SELECT oid FROM pg_database WHERE datname = 'app') AND setrole = 0" \
	>/dev/null || bail "setting setup failed"

qn postgres app "ALTER EXTENSION pg_sift UPDATE TO '6.0'" >/dev/null; rc=$?
check "5.1 -> 6.0 upgrade with stale pg_db_role_setting succeeds" test $rc -eq 0
check "notice logged for reset of sift.col_auto_merge" grep -qF 'pg_sift 6.0 upgrade: reset removed setting sift.col_auto_merge (use sift.async_maintenance)' "$TAPDIR/err.txt"
check "detail names ALTER DATABASE RESET sift.col_auto_merge" grep -qF 'ALTER DATABASE app RESET sift.col_auto_merge;' "$TAPDIR/err.txt"
check "notice logged for reset of sift.eval_methods" grep -qF 'pg_sift 6.0 upgrade: reset removed setting sift.eval_methods (no replacement)' "$TAPDIR/err.txt"
check "detail names ALTER ROLE RESET sift.eval_methods" grep -qF 'ALTER ROLE app_role RESET sift.eval_methods;' "$TAPDIR/err.txt"
check "notice logged for reset of sift.col_format_minor" grep -qF 'pg_sift 6.0 upgrade: reset removed setting sift.col_format_minor (Format 2.0 has one version)' "$TAPDIR/err.txt"
check "detail names ALTER ROLE IN DATABASE RESET sift.col_format_minor" grep -qF 'ALTER ROLE app_role IN DATABASE app RESET sift.col_format_minor;' "$TAPDIR/err.txt"
check "notice logged for reset of sift.table_auto_defrag" grep -qF 'pg_sift 6.0 upgrade: reset removed setting sift.table_auto_defrag (use sift.async_maintenance)' "$TAPDIR/err.txt"
check "detail names ALTER ROLE ALL RESET sift.table_auto_defrag" grep -qF 'ALTER ROLE ALL RESET sift.table_auto_defrag;' "$TAPDIR/err.txt"
check "notice logged for reset of sift.backend_cache_kb = -1" grep -qF "pg_sift 6.0 upgrade: reset removed setting sift.backend_cache_kb (its value -1 (unlimited); 6.0 takes a cap in kB, $cache_default by default)" "$TAPDIR/err.txt"
check "the -1 of sift.backend_cache_kb is gone from pg_db_role_setting" test "$(q postgres "SELECT count(*) FROM pg_db_role_setting d, unnest(d.setconfig) c WHERE c = 'sift.backend_cache_kb=-1'")" == 0

stale_left=$(q postgres "SELECT count(*) FROM pg_db_role_setting d, unnest(d.setconfig) c WHERE split_part(c, '=', 1) IN ('sift.col_auto_merge', 'sift.eval_methods', 'sift.col_format_minor', 'sift.table_auto_defrag')")
check "all four removed sift.* settings are gone from pg_db_role_setting" test "$stale_left" == 0

preserved=$(q postgres "SELECT string_agg(c, ',' ORDER BY c) FROM pg_db_role_setting d, unnest(d.setconfig) c WHERE c IN ('sift.enable_agg=off', 'sift.simd=scalar', 'sift.enable_col_scan=off', 'sift.backend_cache_kb=1024', 'work_mem=32MB')")
check "active 6.0 sift.* settings and non-sift settings are preserved" test "$preserved" == "sift.backend_cache_kb=1024,sift.enable_agg=off,sift.enable_col_scan=off,sift.simd=scalar,work_mem=32MB"

qn app_role app "SELECT sift.version()" >/dev/null; rc=$?
check "new session as app_role after upgrade loads pg_sift cleanly" test $rc -eq 0
check "new session emits no invalid configuration parameter warnings" test "$(grep -c 'invalid configuration parameter name' "$TAPDIR/err.txt")" == 0

qn postgres app "SELECT sift_internal.upgrade_guc_cleanup()" >/dev/null; rc=$?
check "cleanup is idempotent and silent when nothing stale remains" test $rc -eq 0 -a "$(grep -c -E 'pg_sift 6\.0 upgrade:|WARNING:' "$TAPDIR/err.txt")" == 0

# 3. Non-privileged / insufficient_privilege safety check (never aborts on pg_db_role_setting or pg_file_settings)
q postgres "CREATE ROLE unpriv LOGIN" "CREATE DATABASE unpriv_db OWNER unpriv" \
	"ALTER DATABASE app SET sift.col_auto_merge = off" \
	"ALTER ROLE app_role SET sift.eval_methods = 'unit_rewrite'" \
	"ALTER DATABASE unpriv_db SET sift.table_auto_defrag = off" \
	"ALTER SYSTEM SET sift.enable_col = off" >/dev/null || bail "unpriv setup failed"
q app "GRANT USAGE ON SCHEMA sift_internal TO unpriv" \
	"GRANT EXECUTE ON FUNCTION sift_internal.upgrade_guc_cleanup() TO unpriv" >/dev/null || bail "grant setup failed"

qn unpriv app "SELECT sift_internal.upgrade_guc_cleanup()" >/dev/null; rc=$?
check "non-privileged cleanup succeeds without aborting on insufficient_privilege" test $rc -eq 0
check "non-privileged role logs insufficient privilege notice for owned database custom param" grep -qF 'Run as superuser: ALTER DATABASE unpriv_db RESET sift.table_auto_defrag;' "$TAPDIR/err.txt"
check "non-privileged role logs insufficient privilege notice for superuser database" grep -qF 'Run as superuser: ALTER DATABASE app RESET sift.col_auto_merge;' "$TAPDIR/err.txt"
check "non-privileged role logs insufficient privilege notice for superuser role" grep -qF 'Run as superuser: ALTER ROLE app_role RESET sift.eval_methods;' "$TAPDIR/err.txt"
check "non-privileged role emits no upgrade file-setting warning without pg_read_all_settings" test "$(grep -c 'WARNING:.*pg_sift 6\.0 upgrade:' "$TAPDIR/err.txt")" == 0

# Clean up those pg_db_role_setting entries via superuser before scenario 4
q app "SELECT sift_internal.upgrade_guc_cleanup()" >/dev/null 2>&1 || bail "superuser cleanup failed"
check "superuser cleanup resets the remaining stale pg_db_role_setting entries" test "$(q postgres "SELECT count(*) FROM pg_db_role_setting d, unnest(d.setconfig) c WHERE split_part(c, '=', 1) IN ('sift.col_auto_merge', 'sift.eval_methods', 'sift.table_auto_defrag')")" == 0

# 4. Stale removed sift.* settings in postgresql.auto.conf and postgresql.conf
conf="$(dir ug)/data/postgresql.conf"
echo "sift.col_auto_merge = off" >>"$conf"
conf_line=$(wc -l <"$conf" | tr -d ' ')
q postgres "SELECT pg_reload_conf()" >/dev/null || bail "reload failed"
q file_db "CREATE EXTENSION pg_sift VERSION '5.1'" >/dev/null 2>&1 || bail "5.1 install on file_db failed"

qn postgres file_db "ALTER EXTENSION pg_sift UPDATE TO '6.0'" >/dev/null; rc=$?
check "5.1 -> 6.0 upgrade succeeds with stale file settings" test $rc -eq 0
check "postgresql.auto.conf warning names file and setting" grep -qE 'WARNING:.*pg_sift 6\.0 upgrade: removed setting sift\.enable_col found in .*postgresql\.auto\.conf' "$TAPDIR/err.txt"
check "postgresql.auto.conf detail names ALTER SYSTEM RESET, pg_reload_conf, and PostgreSQL restart" grep -qE 'DETAIL:.*ALTER SYSTEM RESET sift\.enable_col; SELECT pg_reload_conf\(\);.*restart PostgreSQL to clear the postmaster placeholder' "$TAPDIR/err.txt"
check "postgresql.conf warning names exact sourcefile:sourceline" grep -qE "WARNING:.*pg_sift 6\.0 upgrade: removed setting sift\.col_auto_merge found at .*postgresql\.conf:${conf_line}" "$TAPDIR/err.txt"
check "postgresql.conf detail names sourcefile:sourceline, pg_reload_conf, and PostgreSQL restart" grep -qE "DETAIL:.*Remove it from .*postgresql\.conf:${conf_line}.*SELECT pg_reload_conf\(\);.*restart PostgreSQL to clear the postmaster placeholder" "$TAPDIR/err.txt"

# Remediate file settings, reload, restart, and verify subsequent upgrade is completely clean
q postgres "ALTER SYSTEM RESET sift.enable_col" >/dev/null || bail "alter system reset failed"
sed_i "/^sift\.col_auto_merge = /d" "$conf"
q postgres "SELECT pg_reload_conf()" >/dev/null || bail "reload after cleanup failed"
node_stop ug
node_start ug || bail "restart failed"

q clean_after "CREATE EXTENSION pg_sift VERSION '5.1'" >/dev/null || bail "5.1 install on clean_after failed"
qn postgres clean_after "ALTER EXTENSION pg_sift UPDATE TO '6.0'" >/dev/null; rc=$?
check "5.1 -> 6.0 upgrade after file remediation succeeds" test $rc -eq 0
check "upgrade after remediation emits zero upgrade warnings or notices" test "$(grep -c -E 'pg_sift 6\.0 upgrade:|WARNING:' "$TAPDIR/err.txt")" == 0
check "session after restart emits zero invalid configuration parameter warnings" test "$(qn postgres clean_after "SELECT sift.version()" >/dev/null; grep -c 'invalid configuration parameter name' "$TAPDIR/err.txt")" == 0

finish
