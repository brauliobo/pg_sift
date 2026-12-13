CREATE OR REPLACE FUNCTION sift.resource_usage()
RETURNS TABLE (
	schema_version int, schema_digest text, registry_epoch text, source text, db_oid oid, rel_oid oid, heap_oid oid,
	operation_id text, generation bigint, parent_generation bigint, path_id text,
	leader_pid int, leader_start timestamptz, participant_id int, participant_pid int, scope text,
	planned int, launched int, attached int, finished int,
	owner_id text, phase_id text, phase_seq bigint, pass_no bigint, resource_id text, unit text,
	kind text, bound_source text, limit_ids text[], effective_bound numeric, action text,
	current_value numeric, reserved numeric, concurrent_peak numeric, total numeric, remaining numeric,
	done numeric, goal numeric, progress_unit text, status text, measurement_state text,
	bound_state text, spill_reason text, throttle_reason text, wait_event text, lock_kind text,
	reason text, started_at timestamptz, updated_at timestamptz, update_seq bigint
)
AS 'MODULE_PATHNAME', 'sift_resource_usage'
LANGUAGE C VOLATILE PARALLEL UNSAFE SECURITY INVOKER SET search_path = pg_catalog, pg_temp;

CREATE OR REPLACE FUNCTION sift.resource_bounds()
RETURNS TABLE (
	schema_version int, schema_digest text, operation_id text, path_id text, phase_id text, resource_id text,
	unit text, kind text, reduction text, bound_source text, expression text, limit_ids text[], action text,
	owner_id text, test_id text, coverage text, effective_bound numeric, resource_role text, limit_defaults bigint[]
)
AS 'MODULE_PATHNAME', 'sift_resource_bounds'
LANGUAGE C STABLE PARALLEL RESTRICTED SECURITY INVOKER SET search_path = pg_catalog, pg_temp;

GRANT EXECUTE ON FUNCTION sift.resource_usage(), sift.resource_bounds() TO PUBLIC;
COMMENT ON FUNCTION sift.resource_usage() IS 'Build-local checkpoints, the calling session''s last operation and reporting capacity. NULL means unknown.';
COMMENT ON FUNCTION sift.resource_bounds() IS 'Declared resources and formulas. A declaration alone does not establish a measurement.';
