/*
 * col/f2/ops.c - the Format 2 table of the column access method (col/am/format_ops.h): what CREATE INDEX and REINDEX build, and what an index whose block 0 says format major 2 runs.
 */
#include "postgres.h"

#include "col/f2/rel_ops.h"

#include "col/f2/choices.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "col/f2/l0/stage.h"
#include "col/f2/scan/ord_stream.h"
#include "core/f2/progress.h"

static void
f2_flush_held(void)
{
	sift_stage_flush_all();
	sift_f2_journal_flush();
}

static Datum
f2_sql(SiftColSqlFn fn, FunctionCallInfo fcinfo)
{
	if (fn == SIFT_SQL_CHOICES)
		return sift_f2_index_choices(fcinfo);
	return sift_col_v2_sql(fn, fcinfo);
}

const SiftColFormatOps sift_col_v2_ops = {
	.major = SIFT_FORMAT2_MAJOR,
	.name = "f2",
	.first_build_phase = SIFT_F2_PHASE_SAMPLE,
	.infer_paths = true,
	.max_leaves = sift_f2_max_leaves,
	.init_rel = sift_f2_init_rel,
	.stored_layout = sift_f2_stored_layout,
	.rekey_layout = sift_f2_rekey_layout,
	.alter_check = sift_f2_alter_check,
	.take_leaves = sift_f2_take_leaves,
	.ambuild = sift_f2_ambuild,
	.ambuildempty = sift_f2_ambuildempty,
	.ambuildphasename = sift_f2_ambuildphasename,
	.aminsert = sift_f2_aminsert,
	.ambulkdelete = sift_f2_ambulkdelete,
	.amvacuumcleanup = sift_f2_amvacuumcleanup,
	.amcostestimate = sift_f2_amcostestimate,
	.ambeginscan = sift_f2_ambeginscan,
	.amrescan = sift_f2_amrescan,
	.amgetbitmap = sift_f2_amgetbitmap,
	.amgettuple = sift_f2_ord_gettuple,
	.amendscan = sift_f2_amendscan,
	.amcanreturn = sift_f2_amcanreturn,
	.ammarkpos = sift_f2_ord_markpos,
	.amrestrpos = sift_f2_ord_restrpos,
	.flush_held = f2_flush_held,
	.track_trigger = sift_f2_track_trigger,
	.track_reconcile = sift_f2_track_reconcile,
	.tracks_addresses = true,
	.deletes_heard = sift_f2_deletes_heard,
	.sql = f2_sql,
	.check = sift_f2_check,
	.journal = &sift_f2_journal_ops,
};
