-- Clean up removed 5.x sift.* settings on upgrade to 6.0:
--  1. Automatically RESET removed settings in pg_db_role_setting (database, role, role-in-database, and role-all scopes)
--     using the authoritative removed-GUC list from 27-upgrade-check.sql, without touching active 6.0 settings or aborting
--     on insufficient_privilege or concurrently dropped objects.
--  2. Emit actionable WARNINGs for removed settings still present in configuration files (pg_file_settings), since
--     ALTER SYSTEM RESET cannot run inside an extension update transaction and a PostgreSQL restart is required after
--     removing/resetting file-level settings to clear the postmaster GUC placeholder.
--  The value -1 (unlimited) of sift.backend_cache_kb, which 6.0 no longer accepts, is reset and warned about the same way.
-- Completely silent when no stale removed sift.* settings exist.
CREATE OR REPLACE FUNCTION sift_internal.upgrade_guc_cleanup() RETURNS void
LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog, pg_temp AS $fn$
DECLARE
	removed CONSTANT jsonb := sift_internal.removed_settings();
	test_only CONSTANT text[] := sift_internal.test_only_settings();
	level CONSTANT text := current_setting('client_min_messages');
	r record;
	guc_ident text;
	stmt text;
	reason text;
	detail_txt text;
	backend_cache_reason text;
BEGIN
	-- Ensure the 6.0 library is loaded so pg_settings holds every active setting of this build (and no placeholder).
	PERFORM sift.version();
	backend_cache_reason := format(
		'its value -1 (unlimited); 6.0 takes a cap in kB, %s by default',
		coalesce((SELECT boot_val FROM pg_catalog.pg_settings WHERE name = 'sift.backend_cache_kb'), '32768'));

	-- 1. Auto-reset removed sift.* settings stored in pg_db_role_setting.
	-- PostgreSQL runs an extension script with client_min_messages raised to warning, which would hide a notice:
	-- lower it only around each RAISE NOTICE and restore it immediately (respecting callers that set error/fatal).
	FOR r IN
		SELECT d.setdatabase, d.setrole, db.datname, ro.rolname,
			   split_part(c, '=', 1) AS guc
		FROM pg_catalog.pg_db_role_setting d
		LEFT JOIN pg_catalog.pg_database db ON db.oid = d.setdatabase
		LEFT JOIN pg_catalog.pg_roles ro ON ro.oid = d.setrole,
		unnest(d.setconfig) AS c
		WHERE c LIKE 'sift.%'
		  AND (d.setdatabase = 0 OR db.datname IS NOT NULL)
		  AND (d.setrole = 0 OR ro.rolname IS NOT NULL)
		  AND (((removed ? split_part(c, '=', 1)
				 OR split_part(c, '=', 1) = ANY (test_only)
				 OR split_part(c, '=', 1) LIKE 'sift.test\_%')
				AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_settings p WHERE p.name = split_part(c, '=', 1)))
			   OR (split_part(c, '=', 1) = 'sift.backend_cache_kb' AND substr(c, strpos(c, '=') + 1) ~ '^\s*-'))
		ORDER BY d.setdatabase, d.setrole, split_part(c, '=', 1)
	LOOP
		guc_ident := format('%I.%I', split_part(r.guc, '.', 1), substr(r.guc, strpos(r.guc, '.') + 1));
		IF r.setdatabase <> 0 AND r.setrole = 0 THEN
			stmt := format('ALTER DATABASE %I RESET %s', r.datname, guc_ident);
		ELSIF r.setdatabase = 0 AND r.setrole <> 0 THEN
			stmt := format('ALTER ROLE %I RESET %s', r.rolname, guc_ident);
		ELSIF r.setdatabase <> 0 AND r.setrole <> 0 THEN
			stmt := format('ALTER ROLE %I IN DATABASE %I RESET %s', r.rolname, r.datname, guc_ident);
		ELSE
			stmt := format('ALTER ROLE ALL RESET %s', guc_ident);
		END IF;
		reason := coalesce(removed->>r.guc, CASE WHEN r.guc = 'sift.backend_cache_kb' THEN backend_cache_reason ELSE 'a test-build setting only' END);
		BEGIN
			EXECUTE stmt;
			detail_txt := stmt || ';';
			IF level = 'warning' THEN PERFORM pg_catalog.set_config('client_min_messages', 'notice', true); END IF;
			RAISE NOTICE 'pg_sift 6.0 upgrade: reset removed setting % (%)', r.guc, reason
				USING DETAIL = detail_txt;
			PERFORM pg_catalog.set_config('client_min_messages', level, true);
		EXCEPTION
			WHEN insufficient_privilege THEN
				detail_txt := 'Run as superuser: ' || stmt || ';';
				IF level = 'warning' THEN PERFORM pg_catalog.set_config('client_min_messages', 'notice', true); END IF;
				RAISE NOTICE 'pg_sift 6.0 upgrade: could not reset removed setting % (insufficient privilege)', r.guc
					USING DETAIL = detail_txt;
				PERFORM pg_catalog.set_config('client_min_messages', level, true);
			WHEN undefined_object THEN
				NULL;
		END;
	END LOOP;

	-- 2. Warn about removed sift.* settings still present in configuration files (pg_file_settings).
	BEGIN
		FOR r IN
			SELECT f.name AS guc, coalesce(f.sourcefile, 'configuration file') AS sourcefile, f.sourceline
			FROM sift_internal.file_settings() f
			WHERE ((removed ? f.name
					OR f.name = ANY (test_only)
					OR f.name LIKE 'sift.test\_%')
				   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_settings p WHERE p.name = f.name))
			   OR (f.name = 'sift.backend_cache_kb' AND f.setting ~ '^\s*-')
			ORDER BY f.name, f.sourcefile, f.sourceline
		LOOP
			guc_ident := format('%I.%I', split_part(r.guc, '.', 1), substr(r.guc, strpos(r.guc, '.') + 1));
			reason := coalesce(removed->>r.guc, CASE WHEN r.guc = 'sift.backend_cache_kb' THEN backend_cache_reason ELSE 'a test-build setting only' END);
			IF r.sourcefile LIKE '%postgresql.auto.conf' THEN
				detail_txt := format('Removed in 6.0 (%s). Run "ALTER SYSTEM RESET %s; SELECT pg_reload_conf();" after the upgrade, then restart PostgreSQL to clear the postmaster placeholder.',
					reason, guc_ident);
				RAISE WARNING 'pg_sift 6.0 upgrade: removed setting % found in %', r.guc, r.sourcefile
					USING DETAIL = detail_txt;
			ELSE
				detail_txt := format('Removed in 6.0 (%s). Remove it from %s:%s and run "SELECT pg_reload_conf();", then restart PostgreSQL to clear the postmaster placeholder.',
					reason, r.sourcefile, r.sourceline);
				RAISE WARNING 'pg_sift 6.0 upgrade: removed setting % found at %:%', r.guc, r.sourcefile, r.sourceline
					USING DETAIL = detail_txt;
			END IF;
		END LOOP;
	EXCEPTION
		WHEN insufficient_privilege THEN
			NULL;
	END;
END
$fn$;
COMMENT ON FUNCTION sift_internal.upgrade_guc_cleanup() IS 'Internal: resets removed 5.x sift.* settings in pg_db_role_setting and warns about stale file settings during the 6.0 upgrade';
REVOKE EXECUTE ON FUNCTION sift_internal.upgrade_guc_cleanup() FROM PUBLIC;

DO $$ BEGIN
	PERFORM sift_internal.upgrade_guc_cleanup();
END $$;
