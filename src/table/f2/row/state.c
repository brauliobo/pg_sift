/*
 * table/f2/row/state.c - the row on disk and in the stage of the transaction (f2_row_state.h).
 *
 * The deleter of a row is in its partition's delete vector, in the pending deletes that follow it (the pair of the old address and its successor of an update), or, for the transaction's own
 * deletes not yet written, in its stage: a row the transaction deleted is known to it whether or not a lock entry survived the escalation of its locks.
 */
#include "postgres.h"
#include "core/retry.h"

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
pending_state(Relation rel, const SiftF2Loc *loc, uint64 tid, SiftRowState *rs)
{
	const SiftPendDelLog *log = sift_pend_del_log(rel, &loc->entry, loc->captured_version, 0);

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

static void
read_state(Relation rel, uint64 tid, const SiftF2Loc *loc, void *arg)
{
	SiftRowState *rs = arg;
	SiftF2GranuleBuf *gb = loc->gb;

	*rs = (SiftRowState) {.found = true,.part_id = loc->entry.part_id};
	rs->xmin = gb->is_all_frozen ? FrozenTransactionId : gb->is_single_xact ? gb->single_xmin : gb->vers[loc->row].xmin;
	rs->cmin = gb->is_single_xact ? gb->single_cmin : gb->is_all_frozen ? 0 : gb->vers[loc->row].cmin;
	vector_state(rel, gb, loc->row, rs);
	pending_state(rel, loc, tid, rs);
	stage_state(rel, tid, rs);
}

SiftRowState
sift_row_state_at(Relation rel, uint64 tid, const SiftF2Loc *loc)
{
	SiftRowState rs;
	bool		guarded = sift_horizon_read_guard(rel);

	PG_TRY();
	{
		read_state(rel, tid, loc, &rs);
	}
	PG_FINALLY();
	{
		sift_horizon_read_unguard(rel, guarded);
	}
	PG_END_TRY();
	return rs;
}

SiftRowState
sift_row_state_read(Relation rel, uint64 tid)
{
	SiftF2Loc	loc;
	SiftRowState rs;

	if (!sift_f2_locate_checked(rel, sift_f2_store_open(rel), tid, read_state, &rs, &loc, NULL))
		return (SiftRowState) {0};
	sift_f2_gbuf_unref(loc.gb);
	return rs;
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

typedef struct SysAttr
{
	Snapshot	snap;
	SiftRowLockPeek held;
	SiftRowState state;
	SiftColDeltaWriters writers;
} SysAttr;

static void
read_sysattr(Relation rel, uint64 tid, const SiftF2Loc *loc, void *arg)
{
	SysAttr    *a = arg;

	a->held = sift_tbl_rowlock_peek(rel, tid);
	read_state(rel, tid, loc, &a->state);
	a->writers = delta_writers(rel, tid, a->snap, &a->held, loc);
}

SiftRowState
sift_row_sysattr_read(Relation rel, uint64 tid, Snapshot snap)
{
	SysAttr		a = {.snap = snap};
	SiftF2Loc	loc;
	SiftRowState rs;
	SiftColDeltaWriters w;

	if (sift_f2_locate_checked(rel, sift_f2_store_open(rel), tid, read_sysattr, &a, &loc, NULL))
		sift_f2_gbuf_unref(loc.gb);
	else
	{
		a = (SysAttr) {.held = sift_tbl_rowlock_peek(rel, tid)};
		a.state.found = sift_stage_find_insert(rel, tid, &a.state.xmin, &a.state.cmin);
		stage_state(rel, tid, &a.state);
	}
	rs = a.state;
	w = a.writers;
	if (w.seen.found)
	{
		rs.xmin = w.seen.xid;
		rs.cmin = w.seen.cid;
	}
	if (TransactionIdIsValid(rs.xmax))
		return rs;
	if (!w.newest.found)
		rs.xmax = a.held.locker;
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
	SIFT_RETRY_LOOP(attempt, SIFT_CHAIN_TRIES)
	{
		if (!sift_row_visible_successor(rel, cur, scan->rs_snapshot, &succ) || succ == SIFT_MOVED_PARTITIONS_TID)
			break;
		cur = succ;
	}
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

typedef struct LockedRow
{
	CommandId	cid;
	bool		raised;
	Snapshot	snap;
	TM_FailureData *tmfd;
	SiftColDeltaVerdict verdict;
} LockedRow;

static void
check_locked(Relation rel, uint64 tid, const SiftF2Loc *loc, void *arg)
{
	LockedRow  *r = arg;
	SiftColDeltaVerdict *v = &r->verdict;

	SIFT_F2_GATE(SIFT_F2_GATE_ROW_STATE);
	*v = (SiftColDeltaVerdict) {.result = TM_Ok};
	if (r->raised)
	{
		SiftRowState rs;

		read_state(rel, tid, loc, &rs);
		v->result = sift_row_state_result(&rs, r->cid, r->tmfd, tid);
	}
	if (v->result == TM_Ok && r->snap != NULL)
	{
		*v = sift_col_delta_modify_verdict(rel, loc, tid, r->cid, r->snap);
		if (v->result != TM_Ok)
		{
			r->tmfd->xmax = v->xmax;
			r->tmfd->cmax = v->cmax;
			sift_tbl_tid_unpack(&r->tmfd->ctid, tid);
		}
	}
}

TM_Result
sift_row_locked_result(Relation rel, uint64 tid, CommandId cid, bool raised, Snapshot delta_snapshot, TM_FailureData *tmfd, SiftF2Loc *locked)
{
	LockedRow	r = {.cid = cid,.raised = raised,.snap = delta_snapshot,.tmfd = tmfd};
	SiftF2Loc	loc;

	if (!sift_f2_locate_checked(rel, sift_f2_store_open(rel), tid, check_locked, &r, &loc, NULL))
	{
		if (!raised && locked == NULL)
			return TM_Ok;
		sift_tbl_tid_unpack(&tmfd->ctid, tid);
		return TM_Deleted;
	}
	if (r.verdict.result == TM_Ok && locked != NULL)
	{
		loc.gb = sift_f2_gbuf_hold(loc.gb);
		if (r.verdict.acked)
			sift_epq_ack_drop(&rel->rd_locator, tid, cid);
		*locked = loc;
	}
	else
		sift_f2_gbuf_unref(loc.gb);
	return r.verdict.result;
}

static void
read_latest(Relation rel, uint64 tid, const SiftF2Loc *loc, void *arg)
{
	*(SiftColDeltaLast *) arg = sift_col_delta_latest_of(rel, loc, tid);
}

bool
sift_row_delta_ack(Relation rel, uint64 tid, CommandId cid)
{
	SiftF2Loc	loc;
	SiftColDeltaLast last;

	if (!sift_f2_locate_checked(rel, sift_f2_store_open(rel), tid, read_latest, &last, &loc, NULL))
		return false;
	sift_f2_gbuf_unref(loc.gb);
	if (last.found)
		sift_epq_ack_record(&rel->rd_locator, tid, cid, &last);
	return last.found;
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
