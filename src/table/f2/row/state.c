/*
 * table/f2/row/state.c - the row on disk and in the stage of the transaction (f2_row_state.h).
 *
 * The deleter of a row is in its partition's delete vector, in the pending deletes that follow it (the pair of the old address and its successor of an update), or, for the transaction's own
 * deletes not yet written, in its stage: a row the transaction deleted is known to it whether or not a lock entry survived the escalation of its locks.
 */
#include "postgres.h"

#include "access/transam.h"
#include "access/xact.h"
#include "miscadmin.h"
#include "storage/procarray.h"
#include "utils/snapmgr.h"

#include "col/f2/del/delvec_delta.h"
#include "col/f2/meta.h"
#include "col/f2/l0/stage.h"
#include "core/f2/gate.h"
#include "core/f2/vis.h"
#include "core/horizon.h"
#include "table/f2/chain_cache.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/lock/rowlock.h"
#include "table/f2/row/state.h"
#include "table/f2/gcache.h"
#include "table/f2/tbl.h"
#include "core/compat.h"

static bool
newer_deleter(TransactionId xmax)
{
	return TransactionIdIsValid(xmax) && !TransactionIdDidAbort(xmax);
}

static void
pending_state(Relation rel, const SiftPartitionEntry *entry, uint64 tid, SiftRowState *rs)
{
	const SiftPendDelLog *log = sift_pend_del_log(rel, entry, 0);

	for (int i = log == NULL ? -1 : sift_pend_del_log_newest(log, tid); i >= 0; i = sift_pend_del_log_prev(log, i))
	{
		const SiftPendDelRec *r = sift_pend_del_log_rec(log, i);
		bool		paired = (r->tid & SIFT_PD_TID_UPDATED) != 0 && i + 1 < sift_pend_del_log_count(log) && (sift_pend_del_log_rec(log, i + 1)->tid & SIFT_PD_TID_SUCC) != 0;

		if (!newer_deleter(r->xmax))
			continue;
		rs->xmax = r->xmax;
		rs->cmax = r->cmax;
		rs->has_succ = paired;
		rs->succ = paired ? sift_pend_del_log_rec(log, i + 1)->tid & SIFT_PD_TID_MASK : 0;
		return;
	}
}

/* A deletion vector entry without a deleter is a settled delete (sift_dv_settle dropped its xmax): the row is dead for every snapshot */
static void
vector_state(Relation rel, SiftF2GranuleBuf *gb, uint16 row, SiftRowState *rs)
{
	const SiftDvGran *dvg;
	bool		dead;
	const SiftDvXmaxEntry *e;

	if (gb->pin != NULL && sift_dvd_part_takes(&gb->pin->desc))
		gb->pin->dv_current = false;
	dvg = gb->pin != NULL ? sift_f2_pin_dv_granule(rel, gb->pin, gb->granule_id) : NULL;
	if (dvg == NULL)
		return;
	e = sift_dv_find(dvg, row, &dead);
	if (!dead)
		return;
	if (!TransactionIdIsValid(e->xmax))
		rs->xmax = FrozenTransactionId;
	else if (newer_deleter(e->xmax))
	{
		rs->xmax = e->xmax;
		rs->cmax = e->cmax;
	}
}

static void
stage_state(Relation rel, uint64 tid, SiftRowState *rs)
{
	TransactionId xmax;
	CommandId	cmax;
	bool		has_succ;
	uint64		succ;

	if (!sift_stage_find_delete(rel, tid, &xmax, &cmax, &has_succ, &succ))
		return;
	rs->xmax = xmax;
	rs->cmax = cmax;
	rs->has_succ = has_succ;
	rs->succ = succ;
}

SiftRowState
sift_tbl_f2_row_raw_versions(Relation rel, uint64 tid, const SiftF2Loc *loc, uint64 manifest_ver, bool *retry)
{
	SiftRowState rs = {.found = true,.part_id = loc->entry.part_id,.xmax = InvalidTransactionId};
	SiftF2GranuleBuf *gb = loc->gb;
	bool		skew = false;

	if (retry != NULL)
		*retry = false;
	rs.xmin = gb->is_all_frozen ? FrozenTransactionId : gb->is_single_xact ? gb->single_xmin : gb->vers[loc->row].xmin;
	rs.cmin = gb->is_single_xact ? gb->single_cmin : gb->is_all_frozen ? 0 : gb->vers[loc->row].cmin;
	if (retry != NULL && sift_vis_f2_manifest_now(rel) != manifest_ver)
	{
		*retry = true;
		return rs;
	}
	if (sift_horizon_read_guard(rel))
	{
		PG_TRY();
		{
			if (retry != NULL && sift_vis_f2_manifest_now(rel) != manifest_ver)
				skew = true;
			else
			{
				vector_state(rel, gb, loc->row, &rs);
				pending_state(rel, &loc->entry, tid, &rs);
			}
		}
		PG_FINALLY();
		{
			sift_horizon_read_unguard(rel, true);
		}
		PG_END_TRY();
		if (skew)
		{
			*retry = true;
			return rs;
		}
	}
	else
	{
		vector_state(rel, gb, loc->row, &rs);
		pending_state(rel, &loc->entry, tid, &rs);
	}
	stage_state(rel, tid, &rs);
	if (retry != NULL && sift_vis_f2_manifest_now(rel) != manifest_ver)
		*retry = true;
	return rs;
}

SiftRowState
sift_row_state_at(Relation rel, uint64 tid, const SiftF2Loc *loc)
{
	return sift_tbl_f2_row_raw_versions(rel, tid, loc, 0, NULL);
}

SiftRowState
sift_row_state_read(Relation rel, uint64 tid)
{
	SiftF2Store *store = sift_f2_store_open(rel);

	for (;;)
	{
		SiftF2Loc	loc;
		SiftRowState rs;
		uint64		ver = sift_vis_f2_manifest_now(rel);
		bool		retry = false;

		if (!sift_f2_locate_cached_read(rel, store, tid, &loc))
			return (SiftRowState) {0};
		rs = sift_tbl_f2_row_raw_versions(rel, tid, &loc, ver, &retry);
		sift_f2_gbuf_unref(loc.gb);
		if (!retry)
			return rs;
		CHECK_FOR_INTERRUPTS();
	}
}

/* The writers of the column deltas of the row, judged by the snapshot (an open cursor or the reader of a wCTE does not see the later or the running command): the one whose entry of the row lock has not committed is the newest, wherever its record is */
static SiftColDeltaWriters
delta_writers(Relation rel, uint64 tid, Snapshot snap, const SiftRowLockPeek *held, const SiftF2Loc *loc)
{
	SiftTblVis	vis;
	SiftColDeltaOps ops;
	SiftColDeltaWriters w;
	SiftColDeltaLast pending = {.found = TransactionIdIsValid(held->delta_xid),.xid = held->delta_xid,.cid = held->delta_cid};

	sift_tbl_f2_vis_begin(&vis, rel, snap);
	sift_col_delta_ops_init(&ops, &vis);
	w = sift_col_delta_writers_of(rel, loc, tid, &ops);
	if (!pending.found)
		return w;
	w.newest = pending;
	if (sift_tbl_f2_delta_visible(&vis, pending.xid, pending.cid))
		w.seen = pending;
	return w;
}

/*
 * A column delta is a new version of the row in place: the snapshot sees the version of the newest delta it sees (the insert without one), and a newer delta that it does not see is the
 * update that ended that version, as the xmax of the old tuple of a heap UPDATE is
 */
SiftRowState
sift_row_sysattr_read(Relation rel, uint64 tid, Snapshot snap)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	SiftRowState rs = {0};
	SiftRowLockPeek held = {0};
	SiftColDeltaWriters w = {0};

	for (;;)
	{
		SiftF2Loc	loc;
		uint64		ver;
		bool		retry = false;

		held = sift_tbl_rowlock_peek(rel, tid);
		ver = sift_vis_f2_manifest_now(rel);
		if (sift_f2_locate_cached_read(rel, store, tid, &loc))
		{
			rs = sift_tbl_f2_row_raw_versions(rel, tid, &loc, ver, &retry);
			if (!retry)
			{
				w = delta_writers(rel, tid, snap, &held, &loc);
				if (sift_vis_f2_manifest_now(rel) != ver)
					retry = true;
			}
			sift_f2_gbuf_unref(loc.gb);
		}
		else
		{
			if (sift_vis_f2_manifest_now(rel) != ver)
				retry = true;
			else
			{
				rs.found = sift_stage_find_insert(rel, tid, &rs.xmin, &rs.cmin);
				stage_state(rel, tid, &rs);
			}
		}
		if (!retry)
			break;
		CHECK_FOR_INTERRUPTS();
	}
	if (w.seen.found)
	{
		rs.xmin = w.seen.xid;
		rs.cmin = w.seen.cid;
	}
	if (TransactionIdIsValid(rs.xmax))
		return rs;
	if (!w.newest.found)
		rs.xmax = held.locker;
	else if (!w.seen.found || w.seen.xid != w.newest.xid || w.seen.cid != w.newest.cid)
	{
		rs.xmax = w.newest.xid;
		rs.cmax = w.newest.cid;
	}
	return rs;
}

SiftRowState
sift_row_version_at(Relation rel, uint64 tid, Snapshot snap, const SiftF2Loc *loc, SiftRowState base)
{
	SiftTblVis	vis;
	SiftColDeltaOps ops;
	SiftColDeltaWriters w;

	sift_tbl_f2_vis_begin(&vis, rel, snap);
	sift_col_delta_ops_init(&ops, &vis);
	w = sift_col_delta_writers_of(rel, loc, tid, &ops);
	if (w.seen.found)
	{
		base.xmin = w.seen.xid;
		base.cmin = w.seen.cid;
	}
	return base;
}

static bool sift_row_visible_successor(Relation rel, uint64 tid, Snapshot snap, uint64 *succ);

void
sift_tbl_f2_tuple_get_latest_tid(TableScanDesc scan, ItemPointer tid)
{
	Relation	rel = scan->rs_rd;
	uint64		cur = sift_tbl_tid_pack(tid),
				succ;

	sift_stage_flush(rel);
	while (sift_row_visible_successor(rel, cur, scan->rs_snapshot, &succ) && succ != SIFT_MOVED_PARTITIONS_TID)
		cur = succ;
	sift_tbl_tid_unpack(tid, cur);
}

TM_Result
sift_row_state_result(const SiftRowState *rs, CommandId cid, TM_FailureData *tmfd, uint64 tid)
{
	if (!rs->found)
		return TM_Deleted;
	if (TransactionIdIsNormal(rs->xmin) &&
		(TransactionIdIsCurrentTransactionId(rs->xmin) ? rs->cmin >= cid : (TransactionIdIsInProgress(rs->xmin) || !TransactionIdDidCommit(rs->xmin))))
		return TM_Invisible;
	if (!TransactionIdIsValid(rs->xmax))
		return TM_Ok;
	tmfd->xmax = rs->xmax;
	tmfd->cmax = rs->cmax;
	if (TransactionIdIsCurrentTransactionId(rs->xmax))
		return rs->cmax >= cid ? TM_SelfModified : TM_Invisible;
	if (TransactionIdIsInProgress(rs->xmax))
		return TM_BeingModified;
	if (rs->has_succ)
	{
		sift_tbl_tid_unpack(&tmfd->ctid, rs->succ);
		return TM_Updated;
	}
	sift_tbl_tid_unpack(&tmfd->ctid, tid);
	return TM_Deleted;
}

static bool
sift_row_visible_successor(Relation rel, uint64 tid, Snapshot snap, uint64 *succ)
{
	SiftRowState rs = sift_row_state_read(rel, tid);

	*succ = rs.succ;
	return rs.found && rs.has_succ && sift_vis_deleted(rs.xmax, rs.cmax, snap);
}

TM_Result
sift_row_locked_result(Relation rel, uint64 tid, CommandId cid, bool raised, Snapshot delta_snapshot, TM_FailureData *tmfd, SiftF2Loc *locked)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	SiftF2Loc	loc;
	TM_Result	res = TM_Ok;
	bool		acked;

	for (;;)
	{
		uint64		ver = sift_vis_f2_manifest_now(rel);
		bool		retry = false;

		res = TM_Ok;
		acked = false;
		if (!sift_f2_locate_cached_read(rel, store, tid, &loc))
		{
			if (sift_vis_f2_manifest_now(rel) != ver)
			{
				CHECK_FOR_INTERRUPTS();
				continue;
			}
			if (!raised && locked == NULL)
				return TM_Ok;
			sift_tbl_tid_unpack(&tmfd->ctid, tid);
			return TM_Deleted;
		}
		loc.gb = sift_f2_gbuf_hold(loc.gb);
		SIFT_F2_GATE(SIFT_F2_GATE_ROW_STATE);
		retry = sift_vis_f2_manifest_now(rel) != ver;
		if (!retry && raised)
		{
			SiftRowState rs = sift_tbl_f2_row_raw_versions(rel, tid, &loc, ver, &retry);

			if (!retry)
				res = sift_row_state_result(&rs, cid, tmfd, tid);
		}
		if (!retry && res == TM_Ok && delta_snapshot != NULL)
		{
			SiftColDeltaVerdict v = sift_col_delta_modify_verdict(rel, &loc, tid, cid, delta_snapshot);

			res = v.result;
			acked = v.acked;
			if (res != TM_Ok)
			{
				tmfd->xmax = v.xmax;
				tmfd->cmax = v.cmax;
				sift_tbl_tid_unpack(&tmfd->ctid, tid);
			}
			retry = sift_vis_f2_manifest_now(rel) != ver;
		}
		if (retry)
		{
			sift_f2_gbuf_unhold(loc.gb);
			CHECK_FOR_INTERRUPTS();
			continue;
		}
		break;
	}
	/* consume the EPQ acknowledgement only after the manifest version check commits to this verdict */
	if (res == TM_Ok && acked && locked != NULL)
		sift_epq_ack_drop(&rel->rd_locator, tid, cid);
	if (res == TM_Ok && locked != NULL)
		*locked = loc;
	else
		sift_f2_gbuf_unhold(loc.gb);
	return res;
}

bool
sift_row_delta_ack(Relation rel, uint64 tid, CommandId cid)
{
	SiftF2Store *store = sift_f2_store_open(rel);

	for (;;)
	{
		uint64		ver = sift_vis_f2_manifest_now(rel);
		SiftF2Loc	loc;
		bool		acked = false;

		if (!sift_f2_locate_cached_read(rel, store, tid, &loc))
		{
			if (sift_vis_f2_manifest_now(rel) != ver)
			{
				CHECK_FOR_INTERRUPTS();
				continue;
			}
			return false;
		}
		if ((loc.entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
			acked = sift_col_delta_ack_latest(rel, &loc, tid, cid);
		sift_f2_gbuf_unref(loc.gb);
		if (sift_vis_f2_manifest_now(rel) == ver)
			return acked;
		CHECK_FOR_INTERRUPTS();
	}
}

uint32
sift_row_part_count(Relation rel)
{
	return sift_col_meta_read(rel).npartitions;
}

bool
sift_row_dead_to_all(Relation rel, GlobalVisState *vistest, uint64 tid, TransactionId *xmax)
{
	SiftRowState rs = sift_row_state_read(rel, tid);

	*xmax = rs.xmax;
	return rs.found && TransactionIdIsValid(rs.xmax) && !TransactionIdIsInProgress(rs.xmax) && (!TransactionIdIsNormal(rs.xmax) || TransactionIdDidCommit(rs.xmax)) &&
		sift_vis_removable_xid(vistest, rs.xmax);
}

/*
 * Only a row on disk whose deleter committed before every snapshot is known dead: a row no part holds may be staged by a running transaction of any backend (its entry is in the index before
 * the row is written), and the orphan an aborted one left is VACUUM's to reap (table/f2/vm). A row the transaction staged itself is alive and is not read, as a read of it writes the stage out;
 * the others are read where they are: nothing is written to ask the relation about a row, which at every index page the btree tries to clean made a part of the stage or of a micro-slab.
 *
 * What the btree reads back (access/tableam.h): an entry its caller marked deletable stays deletable, and the array ends at the last deletable entry, so that no deletable entry at all is
 * an empty array, which only a bottom-up caller may get.
 */
TransactionId
sift_tbl_f2_index_delete_tuples(Relation rel, TM_IndexDeleteOp *delstate)
{
	GlobalVisState *vistest = GlobalVisTestFor(rel);
	TransactionId horizon = InvalidTransactionId;
	int			final_ndeltids = 0;

	for (int i = 0; i < delstate->ndeltids; i++)
	{
		TM_IndexStatus *status = &delstate->status[delstate->deltids[i].id];
		uint64		tid = sift_tbl_tid_pack(&delstate->deltids[i].tid);
		TransactionId xmax = InvalidTransactionId;
		bool		deletable = !sift_stage_holds_in(rel, tid, tid) && sift_row_dead_to_all(rel, vistest, tid, &xmax);

		status->knowndeletable |= deletable;
		if (deletable && TransactionIdIsNormal(xmax) && (!TransactionIdIsValid(horizon) || TransactionIdFollows(xmax, horizon)))
			horizon = xmax;
		if (status->knowndeletable)
			final_ndeltids = i + 1;
	}
	delstate->ndeltids = final_ndeltids;
	return horizon;
}
