/*
 * core/sql/maintain.c - sift.maintain(rel): one maintenance step of a sift index, a sift_col index or a sift_table, now and in this session: the buffers promoted, the parts merged, the dead rows
 * cleared, the free end of the file returned. busy: the lock of the relation is held (a VACUUM, a merge, a worker) and nothing was done.
 *
 * Each kind runs the steps it has: sift and sift_col of Format 1 the promotion and the merges of core/maint/maint.h (what sift.promote and sift.merge call), the rewrite of the segments that churn left dirty (ops->rewrite_due) and the cut of the free end; a sift_table of
 * Format 1 sift_tbl_maintain (VACUUM's work on the segments and the file, without the indexes); sift_col of Format 2.0 the cleanup of its VACUUM (the slabs, the compaction, the summaries and the
 * end of the file); sift_table of Format 2.0 the relation_vacuum of its table access method, which is the same steps for the table. For Format 2.0 promoted and merged are read from the manifest
 * before and after: the slabs that are gone, and the parts that are gone net of the ones the slabs became; dead_rows is the dead rows that are gone.
 */
#include "postgres.h"

#include "access/relation.h"
#include "access/xact.h"
#include "catalog/objectaddress.h"
#include "catalog/pg_type_d.h"
#include "commands/vacuum.h"
#include "executor/instrument.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "tcop/utility.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "core/derived.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/inspect.h"
#include "core/maint/options.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/meta_peek.h"
#include "core/ops.h"
#include "core/sql/inspect_ops.h"

PG_FUNCTION_INFO_V1(sift_maintain);

void
sift_inspect_maintain_table_acl(Relation rel)
{
	if (pg_class_aclcheck(RelationGetRelid(rel), GetUserId(), ACL_MAINTAIN) != ACLCHECK_OK)
		aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(rel->rd_rel->relkind), RelationGetRelationName(rel));
}

/* columns of sift.maintain, in the order of sql/6.0/15-unified-api.sql */
enum MaintainCol
{
	MT_BUSY,
	MT_DEAD_ROWS,
	MT_PROMOTED,
	MT_MERGED,
	MT_BLOCKS_BEFORE,
	MT_BLOCKS_AFTER,
	MT_STATUS,
	MT_NCOLS
};

static const Oid maintain_types[MT_NCOLS] = {BOOLOID, INT8OID, INT4OID, INT4OID, INT8OID, INT8OID, TEXTOID};

static const char *
maintain_status_name(SiftMaintStep step, bool busy)
{
	if (busy && step == SIFT_MSTEP_DONE)
		return "busy";
	switch (step)
	{
		case SIFT_MSTEP_DONE:
			return "done";
		case SIFT_MSTEP_MORE:
			return "more";
		case SIFT_MSTEP_BUSY:
			return "busy";
		case SIFT_MSTEP_DEFERRED:
			return "deferred";
		case SIFT_MSTEP_FAILED:
			return "failed";
		case SIFT_MSTEP_GONE:
			return "gone";
	}
	return "done";
}

/*
 * sift.promote and sift.merge of a relation of Format 2.0, which has no directory of segments to seal or merge one by one: the step of sift.maintain (force: of a sift_col, every part compacted), and
 * the slabs and the parts it took away. False for any other relation
 */
bool
sift_maintain_f2(Oid relid, const char *what, bool force, int32 *promoted, int32 *merged)
{
	MaintainResult res = {0};
	SiftApiRel	r;
	Relation	rel;
	SiftApiAm	am;
	const SiftInspectOps *ops = NULL;

	if (!sift_may_inspect_rel(sift_rel_must_exist(relid)))
		sift_require_acl(relid, ACL_SELECT | ACL_MAINTAIN);
	rel = relation_open(relid, AccessShareLock);
	if (sift_api_am_of(rel, &am) && !sift_api_am_is_derived(am) && RELKIND_HAS_STORAGE(rel->rd_rel->relkind))
		ops = sift_meta_inspect_ops(sift_meta_peek_format(rel), am == SIFT_API_TABLE);

	relation_close(rel, AccessShareLock);
	if (ops == NULL || !ops->maintain_with_promote)
		return false;
	PreventCommandIfReadOnly(what);
	PreventCommandDuringRecovery(what);
	r = sift_api_open(relid, AccessShareLock);
	ops->maintain(&r, &res, force);
	sift_api_close(&r, AccessShareLock);
	*promoted = res.promoted;
	*merged = res.merged;
	return true;
}

static bool
maintain_fg_pace_enter(Oid relid)
{
	Relation	rel;
	int			rel_rate = -1;
	int			eff_rate;

	if (!sift_may_inspect_rel(relid))
		return false;
	rel = try_relation_open(relid, AccessShareLock);
	if (rel != NULL)
	{
		rel_rate = sift_maint_options(rel)->wal_rate;
		relation_close(rel, AccessShareLock);
	}
	eff_rate = rel_rate < 0 ? sift_maintenance_wal_rate : rel_rate;
	return eff_rate > 0 && sift_f2_pace_fg_enter(eff_rate, rel_rate > 0 ? relid : InvalidOid);
}

Datum
sift_maintain(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	MaintainResult res = {0};
	Oid         relid = PG_GETARG_OID(0);
	Datum		v[MT_NCOLS];
	bool		nulls[MT_NCOLS] = {false};
	bool		fg_paced;

	PreventCommandIfReadOnly("sift.maintain()");
	PreventCommandDuringRecovery("sift.maintain()");
	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(rsi->setDesc, maintain_types, MT_STATUS, MT_NCOLS);
	fg_paced = maintain_fg_pace_enter(relid);
	PG_TRY();
	{
		if (sift_am_oid_is_derived(sift_relid_relam(relid)))
			sift_derived_maintain(relid, &res);
		else
		{
			SiftApiRel r = sift_api_open(relid, AccessShareLock);
			TimestampTz start = GetCurrentTimestamp();
			uint64		wal_before = pgWalUsage.wal_bytes;
			uint64		wal_delta;

			if (r.inspect != NULL)
				r.inspect->maintain(&r, &res, false);
			sift_api_close(&r, AccessShareLock);
			wal_delta = pgWalUsage.wal_bytes >= wal_before ? pgWalUsage.wal_bytes - wal_before : 0;
			if (!res.busy)
				sift_maint_rel_obs_note_run(MyDatabaseId, relid, wal_delta,
											(uint64) Max(0, (GetCurrentTimestamp() - start) / 1000),
											0, 0, SIFT_DTRIG_MANUAL);
			sift_maint_history_note_step(MyDatabaseId, relid, SIFT_MK_N, SIFT_TIER_P1,
										 res.busy && res.step == SIFT_MSTEP_DONE ? SIFT_MSTEP_BUSY : res.step,
										 SIFT_DTRIG_MANUAL, SIFT_MHIST_MANUAL | SIFT_MHIST_HAS_BLOCKS,
										 start, 0, (int64) wal_delta, res.blocks_before, res.blocks_after,
										 res.shrink_blocked, 0);
		}
		if (fg_paced)
			sift_f2_pace_pay();
	}
	PG_FINALLY();
	{
		if (fg_paced)
			sift_f2_pace_fg_leave();
	}
	PG_END_TRY();
	v[MT_BUSY] = BoolGetDatum(res.busy);
	v[MT_DEAD_ROWS] = Int64GetDatum(res.dead_rows);
	v[MT_PROMOTED] = Int32GetDatum(res.promoted);
	v[MT_MERGED] = Int32GetDatum(res.merged);
	v[MT_BLOCKS_BEFORE] = Int64GetDatum(res.blocks_before);
	v[MT_BLOCKS_AFTER] = Int64GetDatum(res.blocks_after);
	if (rsi->setDesc->natts > MT_STATUS)
		v[MT_STATUS] = CStringGetTextDatum(maintain_status_name(res.step, res.busy));
	tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	return (Datum) 0;
}
