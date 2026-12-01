/*
 * col/f1/ops.c - the Format 1 table of the column access method (col/am/format_ops.h)
 */
#include "postgres.h"

#include "col/f1/rel_ops.h"

#include "col/am/conn_route.h"
#include "core/sql/sql.h"

extern PGDLLEXPORT Datum sift_col_index_choices(PG_FUNCTION_ARGS);
extern const SiftColJournalOps sift_f1_journal_ops;

static Datum
f1_sql(SiftColSqlFn fn, FunctionCallInfo fcinfo)
{
	if (fn == SIFT_SQL_CHOICES)
		return sift_col_index_choices(fcinfo);
	switch (fn)
	{
		case SIFT_SQL_SPACE:
			return sift_col_f1_space(fcinfo);
		case SIFT_SQL_EXTENTS:
			return sift_col_f1_extents(fcinfo);
		case SIFT_SQL_SHRINK_HISTORY:
			return sift_col_f1_shrink_history(fcinfo);
		case SIFT_SQL_INDEX_INFO:
			return sift_col_f1_index_info(fcinfo);
		case SIFT_SQL_SEGMENTS:
			return sift_col_f1_segments(fcinfo);
		case SIFT_SQL_LEAVES:
			return sift_col_f1_leaves(fcinfo);
		case SIFT_SQL_SECTIONS:
			return sift_col_f1_sections(fcinfo);
		case SIFT_SQL_VERIFY:
			return sift_col_f1_verify(fcinfo);
		case SIFT_SQL_MAINTAIN:
			return sift_col_f1_maintain(fcinfo);
		case SIFT_SQL_MAINTENANCE_DUE:
			return sift_col_f1_maintenance_due(fcinfo);
		case SIFT_SQL_MAINTENANCE_STATUS:
			return sift_col_f1_maintenance_status(fcinfo);
		case SIFT_SQL_TRACKING:
			return sift_col_f1_tracking(fcinfo);
		case SIFT_SQL_WORKER_STATE:
			return sift_worker_state_dir(fcinfo);
		case SIFT_SQL_WORKER_HISTORY:
			return sift_worker_history_dir(fcinfo);
		case SIFT_SQL_REFRESH:
			return sift_col_f1_refresh(fcinfo);
		case SIFT_SQL_CLUSTERING:
			return sift_col_f1_clustering(fcinfo);
	}
	pg_unreachable();
}

const SiftColFormatOps sift_col_f1_ops = {
	.major = 1,
	.name = "f1",
	.first_build_phase = PG_INT64_MIN,
	.max_leaves = sift_f1_max_leaves,
	.init_rel = sift_f1_init_rel,
	.stored_layout = sift_f1_stored_layout,
	.rekey_layout = sift_f1_rekey_layout,
	.alter_check = sift_f1_alter_check,
	.derived_leaves = sift_f1_derived_leaves,
	.check_build_features = sift_f1_check_build_features,
	.ambuild = sift_col_ambuild,
	.ambuildempty = sift_col_ambuildempty,
	.ambuildphasename = sift_col_ambuildphasename,
	.aminsert = sift_col_aminsert,
	.ambulkdelete = sift_col_ambulkdelete,
	.amvacuumcleanup = sift_col_amvacuumcleanup,
	.amcostestimate = sift_col_amcostestimate,
	.ambeginscan = sift_col_ambeginscan,
	.amrescan = sift_col_amrescan,
	.amgetbitmap = sift_col_amgetbitmap,
	.amgettuple = sift_col_amgettuple,
	.amendscan = sift_col_amendscan,
	.amcanreturn = sift_col_amcanreturn,
	.ammarkpos = sift_col_ammarkpos,
	.amrestrpos = sift_col_amrestrpos,
	.flush_held = sift_col_f1_flush_held,
	.track_trigger = sift_col_f1_track_old_rows,
	.track_reconcile = sift_col_f1_track_reconcile,
	.tracks_addresses = false,
	.sql = f1_sql,
	.journal = &sift_f1_journal_ops,
	.check = sift_col_f1_check,
};
