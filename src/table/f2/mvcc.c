/*
 * table/f2/mvcc.c - what a snapshot sees of a row of a sift_table, for every kind of snapshot.
 *
 * A row is inserted by (xmin, cmin) and dead by the delete of its deletion vector entry or of a pending delete (xmax, cmax). A granule of one inserter keeps no version bytes
 * (SIFT_GDESC_SINGLE_XACT), a frozen one neither, and a sealed part older than the snapshot is asked nothing. The transactions are asked of the log once each (SiftXidCache), and a
 * SERIALIZABLE transaction is told of the writers it cannot see: it reads the pending deletes again for every row (pd_epoch 0), as one written after the first look of the scan is such a
 * writer.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/transam.h"
#include "access/xact.h"
#include "lib/ilist.h"
#include "miscadmin.h"
#include "storage/procarray.h"
#include "utils/hsearch.h"

#include "col/f2/del/delvec_delta.h"
#include "core/cachebudget.h"
#include "core/compat.h"
#include "core/f2/gate.h"
#include "core/f2/vis.h"
#include "core/horizon.h"
#include "table/f2/chain_cache.h"
#include "table/f2/gcache.h"
#include "table/f2/tbl.h"

static uint64 pd_epochs = 0;

void
sift_tbl_f2_vis_begin(SiftTblVis *v, Relation rel, Snapshot snap)
{
	v->rel = rel;
	v->snap = snap;
	sift_xid_cache_init(&v->xc, snap);
	v->snap_xmin = sift_vis_snap_xmin(snap);
	v->serializable = IsolationIsSerializable() && CheckForSerializableConflictOutNeeded(rel, snap);
	v->pd_epoch = snap->snapshot_type == SNAPSHOT_MVCC && !v->serializable ? ++pd_epochs : 0;
	v->pd_cid = snap->curcid;
}

static void
conflict_out(SiftTblVis *v, TransactionId xid)
{
	if (v->serializable && TransactionIdIsNormal(xid) && !TransactionIdIsCurrentTransactionId(xid))
		CheckForSerializableConflictOut(v->rel, xid, v->snap);
}

static pg_attribute_always_inline bool
change_visible(SiftTblVis *v, TransactionId xid, CommandId cid, bool insert)
{
	if (!TransactionIdIsNormal(xid))
		return insert || v->snap->snapshot_type != SNAPSHOT_ANY;
	if (v->snap->snapshot_type != SNAPSHOT_MVCC)
		return sift_xid_nonmvcc_sees(v->snap, xid, insert);
	if (sift_xid_visible_cached(&v->xc, xid, cid, insert))
		return true;
	conflict_out(v, xid);
	return false;
}

/* A column delta never touches a column of an index, so a dirty snapshot has nothing to wait for in a writer that is running: the value is the committed one, which the log tells
 * without the process array. So is it for a snapshot that takes any row: the old row an UPDATE makes its new one from carries no value of a writer that may still roll back */
bool
sift_tbl_f2_delta_visible(SiftTblVis *v, TransactionId xmin, CommandId cid)
{
	if (v->snap->snapshot_type == SNAPSHOT_DIRTY || v->snap->snapshot_type == SNAPSHOT_ANY)
		return !TransactionIdIsNormal(xmin) || sift_xid_self_visible(xmin);
	return change_visible(v, xmin, cid, true);
}

typedef struct DirtySnapState
{
	TransactionId xmin;
	TransactionId xmax;
	uint32		speculative_token;
} DirtySnapState;

static inline DirtySnapState
dirty_snap_save(Snapshot snap)
{
	return (DirtySnapState) {snap->xmin, snap->xmax, snap->speculativeToken};
}

static inline void
dirty_snap_restore(Snapshot snap, DirtySnapState st)
{
	snap->xmin = st.xmin;
	snap->xmax = st.xmax;
	snap->speculativeToken = st.speculative_token;
}

/* ---- pending deletes ---- */

SiftPendDelIndex *
sift_tbl_f2_pending_index_head(Relation rel, uint64 part_id, BlockNumber pd_head, Snapshot snap)
{
	SiftTblVis	v;
	SiftPendDelRec *recs = NULL;
	const SiftTxnStage *st = sift_stage_peek(rel);
	uint64	   *dead;
	int			n = 0,
				nstaged = st != NULL ? st->ndels : 0,
				ndead = 0;
	SiftPendDelIndex *px;
	DirtySnapState dstate;

	if ((pd_head == InvalidBlockNumber && nstaged == 0) || snap->snapshot_type == SNAPSHOT_ANY)
		return NULL;
	dstate = dirty_snap_save(snap);
	sift_tbl_f2_vis_begin(&v, rel, snap);
	if (pd_head != InvalidBlockNumber)
		recs = sift_pend_del_read(rel, part_id, pd_head, &n, NULL, NULL);
	dead = palloc(sizeof(uint64) * Max(n + nstaged, 1));
	for (int i = 0; i < n; i++)
		if ((recs[i].tid & SIFT_PD_TID_SUCC) == 0 && change_visible(&v, recs[i].xmax, recs[i].cmax, false))
			dead[ndead++] = recs[i].tid & SIFT_PD_TID_MASK;
	for (int i = 0; i < nstaged; i++)
		if (change_visible(&v, st->dels[i].xmax, st->dels[i].cmax, false))
			dead[ndead++] = st->dels[i].tid;
	px = ndead > 0 ? sift_pdel_idx_build(dead, ndead) : NULL;
	pfree(dead);
	if (recs != NULL)
		pfree(recs);
	if (snap->snapshot_type == SNAPSHOT_DIRTY)
		dirty_snap_restore(snap, dstate);
	return px;
}

/* The snapshot sees the row at tid deleted by a pending delete of the partition or by one the transaction has not written yet: two lookups by address, none of them reads the chain again */
static bool
pending_dead(SiftTblVis *v, const SiftPartitionEntry *entry, uint64 captured_version, uint64 tid)
{
	TransactionId xmax;
	CommandId	cmax;
	bool		has_succ;
	uint64		succ;
	const SiftPendDelLog *log;

	sift_phase_visit(sift_resource_id(table_visibility_pending, pending_dead_visits, count));
	if (v->snap->snapshot_type == SNAPSHOT_ANY)
		return false;
	if (sift_stage_find_delete(v->rel, tid, &xmax, &cmax, &has_succ, &succ) && change_visible(v, xmax, cmax, false))
		return true;
	SIFT_F2_GATE(SIFT_F2_GATE_POINT_DELETE);
	log = sift_pend_del_log(v->rel, entry, captured_version, v->snap->curcid == v->pd_cid ? v->pd_epoch : 0);
	for (int i = log != NULL ? sift_pend_del_log_newest(log, tid) : -1; i >= 0; i = sift_pend_del_log_prev(log, i))
	{
		const SiftPendDelRec *r = sift_pend_del_log_rec(log, i);

		if (change_visible(v, r->xmax, r->cmax, false))
			return true;
	}
	return false;
}

bool
sift_tbl_f2_pending_dead(SiftTblVis *v, const SiftPartitionEntry *entry, uint64 tid)
{
	return pending_dead(v, entry, 0, tid);
}

/* ---- granules ---- */

static bool
row_dead_in_dv(SiftTblVis *v, const SiftDvGran *dvg, uint16 row)
{
	bool		dead;
	const SiftDvXmaxEntry *e = sift_dv_find(dvg, row, &dead);

	return dead && change_visible(v, e != NULL ? e->xmax : InvalidTransactionId, e != NULL ? e->cmax : 0, false);
}

static bool
row_inserted(SiftTblVis *v, SiftF2GranuleBuf *gb, uint16 row)
{
	if (gb->is_all_frozen)
		return true;
	if (gb->is_single_xact)
		return change_visible(v, gb->single_xmin, gb->single_cmin, true);
	return change_visible(v, gb->vers[row].xmin, gb->vers[row].cmin, true);
}

/*
 * A dirty snapshot keeps the xmin and xmax of the writers that run (sift_xid_nonmvcc_sees), so every change of the row is judged after they are cleared; entry: the pending deletes are looked up by
 * address. It asks the row lock entry for a running deleter before it reads the deletion vector or pending deletes (a deleter writes its delete before it commits and its entry settles after).
 * If the manifest changed since the row was located (e.g. VACUUM folded pending deletes into a deletion vector or compacted the part), *retry is set so the caller re-locates on the current manifest
 * instead of mixing a stale deletion vector with a newer partition entry; in-place DV delta-tail appends without a manifest bump are detected by re-checking stream length.
 */
static bool
dirty_dead(SiftTblVis *v, SiftF2GranuleBuf *gb, uint16 row, const SiftPartitionEntry *entry, uint64 captured_version, uint64 tid)
{
	const SiftDvGran *dvg;

	if (gb->pin != NULL && sift_dvd_part_takes(&gb->pin->desc))
		gb->pin->dv_current = false;
	dvg = gb->pin != NULL ? sift_f2_pin_dv_granule(v->rel, gb->pin, gb->granule_id) : NULL;
	return (dvg != NULL && row_dead_in_dv(v, dvg, row)) ||
		(entry != NULL && pending_dead(v, entry, captured_version, tid));
}

static bool
dirty_inserted(SiftTblVis *v, SiftF2GranuleBuf *gb, uint16 row, const SiftPartitionEntry *entry, uint64 tid)
{
	v->snap->xmin = v->snap->xmax = InvalidTransactionId;
	v->snap->speculativeToken = 0;
	if (!row_inserted(v, gb, row))
		return false;
	sift_tbl_rowlock_dirty_probe(v->rel, tid, entry, v->snap);
	return true;
}

static bool
sift_tbl_f2_vis_dirty_point(SiftTblVis *v, SiftF2GranuleBuf *gb, uint16 row, const SiftPartitionEntry *entry, uint64 manifest_ver, bool *retry)
{
	uint64		tid = sift_f2_gbuf_tids(gb)[row];
	bool		dead = false;

	*retry = false;
	if (!dirty_inserted(v, gb, row, entry, tid))
		return false;
	if (!sift_manifest_entry_current(v->rel, entry, manifest_ver, &manifest_ver))
	{
		*retry = true;
		return false;
	}
	if (sift_horizon_read_guard(v->rel))
	{
		PG_TRY();
		{
			if (!sift_manifest_entry_current(v->rel, entry, manifest_ver, &manifest_ver))
				*retry = true;
			else
				dead = dirty_dead(v, gb, row, entry, 0, tid);
		}
		PG_FINALLY();
		{
			sift_horizon_read_unguard(v->rel, true);
		}
		PG_END_TRY();
		if (*retry)
			return false;
	}
	else
		dead = dirty_dead(v, gb, row, entry, 0, tid);
	if (dead)
		return false;
	if (!sift_manifest_entry_current(v->rel, entry, manifest_ver, &manifest_ver))
	{
		*retry = true;
		return false;
	}
	return true;
}

static bool
row_visible(SiftTblVis *v, SiftF2GranuleBuf *gb, uint16 row, const SiftPendDelIndex *pdel, const SiftPartitionEntry *entry, uint64 captured_version)
{
	const SiftDvGran *dvg = gb->pin != NULL ? sift_f2_pin_dv_granule(v->rel, gb->pin, gb->granule_id) : NULL;
	uint64		tid = sift_f2_gbuf_tids(gb)[row];

	SIFT_INVARIANT(v->snap->snapshot_type != SNAPSHOT_DIRTY, "dirty snapshot visibility must use sift_tbl_f2_vis_dirty_point");
	if (!row_inserted(v, gb, row))
		return false;
	if (dvg != NULL && row_dead_in_dv(v, dvg, row))
		return false;
	return !(entry != NULL ? pending_dead(v, entry, captured_version, tid) : pdel != NULL && sift_pdel_idx_has(pdel, tid));
}

bool
sift_tbl_f2_vis_row(SiftTblVis *v, SiftF2GranuleBuf *gb, uint16 row, const SiftPendDelIndex *pdel)
{
	return row_visible(v, gb, row, pdel, NULL, 0);
}

bool
sift_tbl_f2_vis_point(SiftTblVis *v, SiftF2GranuleBuf *gb, uint16 row, const SiftPartitionEntry *entry)
{
	return row_visible(v, gb, row, NULL, entry, 0);
}

static void
select_all(uint64 *sel, uint16 nrows)
{
	memset(sel, 0, sizeof(uint64) * SIFT_DV_MASK_WORDS);
	for (uint16 r = 0; r < nrows; r++)
		sel[r / 64] |= UINT64CONST(1) << (r % 64);
}

static uint16
count_set(const uint64 *sel)
{
	uint16		n = 0;

	for (int w = 0; w < SIFT_DV_MASK_WORDS; w++)
		n += pg_popcount64(sel[w]);
	return n;
}

static bool
inserts_all_visible(SiftTblVis *v, SiftF2GranuleBuf *gb)
{
	return gb->is_all_frozen || (gb->pin != NULL && sift_vis_part_inserts_settled(&gb->pin->desc, v->snap_xmin));
}

uint16
sift_tbl_f2_vis_inserts(SiftTblVis *v, SiftF2GranuleBuf *gb, uint64 *sel)
{
	bool		dirty = v->snap->snapshot_type == SNAPSHOT_DIRTY;
	DirtySnapState dstate = dirty ? dirty_snap_save(v->snap) : (DirtySnapState) {0};

	select_all(sel, gb->nrows);
	if (inserts_all_visible(v, gb))
		return gb->nrows;
	if (gb->is_single_xact && !change_visible(v, gb->single_xmin, gb->single_cmin, true))
		memset(sel, 0, sizeof(uint64) * SIFT_DV_MASK_WORDS);
	for (uint16 r = 0; !gb->is_single_xact && r < gb->nrows; r++)
		if (!change_visible(v, gb->vers[r].xmin, gb->vers[r].cmin, true))
			sel[r / 64] &= ~(UINT64CONST(1) << (r % 64));
	if (dirty)
		dirty_snap_restore(v->snap, dstate);
	return count_set(sel);
}

/* Did the insert of xmin end without a commit (aborted, or lost in a crash)? Its rows are dead to every snapshot */
static bool
insert_failed(TransactionId xmin)
{
	return TransactionIdIsNormal(xmin) && !TransactionIdIsCurrentTransactionId(xmin) && !TransactionIdIsInProgress(xmin) && !TransactionIdDidCommit(xmin);
}

uint16
sift_tbl_f2_vis_failed_inserts(const SiftF2GranuleBuf *gb, const uint64 *sel)
{
	TransactionId last = InvalidTransactionId;
	bool		last_failed = false;
	uint16		n = 0;

	if (gb->is_single_xact)
		return insert_failed(gb->single_xmin) ? gb->nrows - count_set(sel) : 0;
	for (uint16 r = 0; r < gb->nrows; r++)
	{
		if ((sel[r / 64] & (UINT64CONST(1) << (r % 64))) != 0)
			continue;
		if (gb->vers[r].xmin != last)
		{
			last = gb->vers[r].xmin;
			last_failed = insert_failed(last);
		}
		n += last_failed;
	}
	return n;
}

uint16
sift_tbl_f2_vis_deletes(SiftTblVis *v, SiftF2GranuleBuf *gb, const SiftPendDelIndex *pdel, uint64 *sel)
{
	const SiftDvGran *dvg = gb->pin != NULL ? sift_f2_pin_dv_granule(v->rel, gb->pin, gb->granule_id) : NULL;
	bool		fast = v->snap->snapshot_type == SNAPSHOT_MVCC && !v->serializable;
	bool		dirty = v->snap->snapshot_type == SNAPSHOT_DIRTY;
	DirtySnapState dstate = dirty ? dirty_snap_save(v->snap) : (DirtySnapState) {0};

	if (dvg != NULL && fast)
	{
		uint64		del[SIFT_DV_MASK_WORDS] pg_attribute_aligned(64);

		if (sift_dv_mask64(dvg, v->snap, del) > 0)
			for (int w = 0; w < SIFT_DV_MASK_WORDS; w++)
				sel[w] &= ~del[w];
	}
	else if (dvg != NULL)
		for (uint16 r = 0; r < gb->nrows; r++)
			if ((sel[r / 64] & (UINT64CONST(1) << (r % 64))) != 0 && row_dead_in_dv(v, dvg, r))
				sel[r / 64] &= ~(UINT64CONST(1) << (r % 64));
	if (pdel != NULL && gb->pin != NULL && sift_pdel_idx_may_hit_granule(pdel, &sift_f2_pin_tidx(v->rel, gb->pin)[gb->granule_id]))
	{
		const uint64 *tids = sift_f2_gbuf_tids(gb);

		for (uint16 r = 0; r < gb->nrows; r++)
			if ((sel[r / 64] & (UINT64CONST(1) << (r % 64))) != 0 && sift_pdel_idx_has(pdel, tids[r]))
				sel[r / 64] &= ~(UINT64CONST(1) << (r % 64));
	}
	if (dirty)
		dirty_snap_restore(v->snap, dstate);
	return count_set(sel);
}

bool
sift_tbl_f2_vis_scan_dirty_row(SiftTblVis *v, SiftF2Store **store, SiftF2GranuleBuf *gb, uint16 row,
							   const SiftPartitionEntry *entry, uint64 manifest_ver, SiftF2Loc *relocated, bool *use_relocated)
{
	bool		retry = false;
	bool		waiting = false;

	*use_relocated = false;
	if (manifest_ver != 0 && sift_tbl_f2_vis_dirty_point(v, gb, row, entry, manifest_ver, &retry))
		return true;
	if (!retry && manifest_ver != 0)
		return false;
	if (sift_tbl_f2_locate_visible(v->rel, store, sift_f2_gbuf_tids(gb)[row], v, false, relocated, NULL, &waiting, NULL) && !waiting)
	{
		*use_relocated = true;
		return true;
	}
	return false;
}

uint16
sift_tbl_f2_vis_granule(SiftTblVis *v, SiftF2GranuleBuf *gb, const SiftPendDelIndex *pdel, uint64 *sel)
{
	return sift_tbl_f2_vis_inserts(v, gb, sel) == 0 ? 0 : sift_tbl_f2_vis_deletes(v, gb, pdel, sel);
}

/* ---- SERIALIZABLE ---- */

void
sift_tbl_f2_predicate_scan(Relation rel, Snapshot snap)
{
	if (IsolationIsSerializable())
		PredicateLockRelation(rel, snap);
}

void
sift_tbl_f2_predicate_point(Relation rel, uint64 tid, Snapshot snap)
{
	if (IsolationIsSerializable())
		PredicateLockPage(rel, (BlockNumber) (tid >> 16), snap);
}

void
sift_tbl_f2_conflict_in(Relation rel, uint64 tid)
{
	CheckForSerializableConflictIn(rel, NULL, (BlockNumber) (tid >> 16));
}

/* ---- BM25 ---- */

typedef struct PagePdelKey
{
	uint64		part_id;
	BlockNumber head;
} PagePdelKey;

typedef struct PagePdelEntry
{
	PagePdelKey key;
	SiftPendDelIndex *index;
	dlist_node	lru;
} PagePdelEntry;

struct SiftTblPagePdel
{
	HTAB	   *entries;
	dlist_head	lru;
	Size		bytes;
};

static SiftTblPagePdel *
page_pdel_new(MemoryContext cx)
{
	SiftTblPagePdel *pdel = MemoryContextAllocZero(cx, sizeof(*pdel));
	HASHCTL		ctl = {.keysize = sizeof(PagePdelKey),.entrysize = sizeof(PagePdelEntry),.hcxt = cx};

	pdel->entries = hash_create("sift page pending deletes", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	dlist_init(&pdel->lru);
	return pdel;
}

static Size
page_pdel_bytes(const PagePdelEntry *e)
{
	return sizeof(*e) + (e->index == NULL ? 0 : sizeof(*e->index) + ((Size) e->index->mask + 1) * sizeof(uint64));
}

static const SiftPendDelIndex *
page_pdel_get(SiftTblPagePdel *pdel, uint64 part_id, BlockNumber pd_head, SiftTblVis *vis, MemoryContext cx)
{
	PagePdelKey key;
	PagePdelEntry *e;

	memset(&key, 0, sizeof(key));
	key.part_id = part_id;
	key.head = pd_head;
	e = hash_search(pdel->entries, &key, HASH_FIND, NULL);
	if (e == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);
		SiftPendDelIndex *index = sift_tbl_f2_pending_index_head(vis->rel, part_id, pd_head, vis->snap);

		MemoryContextSwitchTo(old);
		e = hash_search(pdel->entries, &key, HASH_ENTER, NULL);
		e->index = index;
		pdel->bytes += page_pdel_bytes(e);
		dlist_push_tail(&pdel->lru, &e->lru);
		while (pdel->bytes > sift_cache_scan_bytes() && dlist_head_element(PagePdelEntry, lru, &pdel->lru) != e)
		{
			PagePdelEntry *victim = dlist_head_element(PagePdelEntry, lru, &pdel->lru);

			pdel->bytes -= page_pdel_bytes(victim);
			sift_pdel_idx_free(victim->index);
			dlist_delete(&victim->lru);
			hash_search(pdel->entries, &victim->key, HASH_REMOVE, NULL);
		}
	}
	else
		dlist_move_tail(&pdel->lru, &e->lru);
	return e->index;
}

typedef struct PageFilter
{
	BlockNumber vblock;
	const uint64 *want;
	uint64	   *seen_visible;
	SiftTblVis *vis;
	SiftTblPagePdel *pdel;
	MemoryContext pdel_cx;
} PageFilter;

/* The valid TIDs of [tid_min, tid_max] (offsets 1..SIFT_TBL_ROWS_PER_VBLOCK of each virtual block): as many as the granule has distinct rows when it holds every one of them */
static bool
holds_every_tid(const SiftTidIndexEntry *t, uint16 nrows)
{
	const uint64 vmin = t->tid_min >> 16,
				vmax = t->tid_max >> 16;
	const uint32 omin = t->tid_min & 0xFFFF,
				omax = t->tid_max & 0xFFFF;

	if (omin < 1 || omin > SIFT_TBL_ROWS_PER_VBLOCK || omax < 1 || omax > SIFT_TBL_ROWS_PER_VBLOCK || t->tid_max < t->tid_min)
		return false;
	if (vmin == vmax)
		return (uint64) omax - omin + 1 == nrows;
	return (uint64) (SIFT_TBL_ROWS_PER_VBLOCK - omin + 1) + (vmax - vmin - 1) * SIFT_TBL_ROWS_PER_VBLOCK + omax == nrows;
}

/* Sets the 1-based offsets lo..hi of the page mask */
static void
set_offsets(uint64 *mask, uint32 lo, uint32 hi)
{
	for (uint32 bit = lo - 1; bit < hi; bit++)
		mask[bit / 64] |= UINT64CONST(1) << (bit % 64);
}

/*
 * A granule whose rows every snapshot sees (settled inserts, no deletion vector entry, no pending delete among its TIDs) and that holds every TID of its range shows the page the
 * offsets of that range, whichever rows they are: no TID is decoded
 */
static bool
page_all_visible(PageFilter *f, SiftF2GranuleBuf *gb, const SiftPendDelIndex *index)
{
	const SiftTidIndexEntry *t;
	uint64		vmin,
				vmax;

	if (f->vis->snap->snapshot_type != SNAPSHOT_MVCC || gb->pin == NULL || !inserts_all_visible(f->vis, gb) ||
		sift_f2_pin_dv_granule(f->vis->rel, gb->pin, gb->granule_id) != NULL)
		return false;
	t = &sift_f2_pin_tidx(f->vis->rel, gb->pin)[gb->granule_id];
	if (!holds_every_tid(t, gb->nrows) || (index != NULL && sift_pdel_idx_may_hit_granule(index, t)))
		return false;
	vmin = t->tid_min >> 16;
	vmax = t->tid_max >> 16;
	if (f->vblock >= vmin && f->vblock <= vmax)
		set_offsets(f->seen_visible, f->vblock == vmin ? t->tid_min & 0xFFFF : 1, f->vblock == vmax ? t->tid_max & 0xFFFF : SIFT_TBL_ROWS_PER_VBLOCK);
	return true;
}

static bool
filter_granule(SiftF2GranuleBuf *gb, const SiftPartitionEntry *entry, const SiftPartTailView *tail, void *arg)
{
	PageFilter *f = arg;
	const SiftPendDelIndex *index = page_pdel_get(f->pdel, entry->part_id, tail->pd_head, f->vis, f->pdel_cx);
	const uint64 *tids;

	if (page_all_visible(f, gb, index))
		return false;
	tids = sift_f2_gbuf_tids(gb);
	for (uint16 r = 0; r < gb->nrows; r++)
	{
		OffsetNumber off = tids[r] & 0xFFFF;
		uint32		bit = off - 1;

		if ((tids[r] >> 16) != f->vblock || off == 0 || off > SIFT_TBL_ROWS_PER_VBLOCK || (f->want[bit / 64] & (UINT64CONST(1) << (bit % 64))) == 0)
			continue;
		if (sift_tbl_f2_vis_row(f->vis, gb, r, index))
			f->seen_visible[bit / 64] |= UINT64CONST(1) << (bit % 64);
	}
	return false;
}

void
sift_tbl_f2_filter_page(SiftTblVis *vis, BlockNumber vblock, uint64 *offmask, SiftTblPagePdel **pdel, MemoryContext cx)
{
	Relation	rel = vis->rel;
	uint64		visible[SIFT_TBL_OFFMASK_WORDS] = {0};
	PageFilter	f = {.vblock = vblock,.want = offmask,.seen_visible = visible,.vis = vis,.pdel_cx = cx};

	if (*pdel == NULL)
		*pdel = page_pdel_new(cx);
	f.pdel = *pdel;
	sift_tbl_f2_predicate_point(rel, (uint64) vblock << 16, vis->snap);
	sift_f2_visit_granules(rel, sift_f2_store_open(rel), (uint64) vblock << 16, ((uint64) vblock << 16) | 0xFFFF, filter_granule, &f);
	for (int w = 0; w < SIFT_TBL_OFFMASK_WORDS; w++)
		offmask[w] &= visible[w];
}

typedef struct PointVisibility
{
	SiftTblVis *vis;
	bool		visible;
} PointVisibility;

static void
check_visible(Relation rel pg_attribute_unused(), uint64 tid, const SiftF2Loc *loc, void *arg)
{
	PointVisibility *p = arg;
	SiftTblVis *v = p->vis;

	SIFT_POINT("sift-fetch-located");
	if (v->snap->snapshot_type == SNAPSHOT_DIRTY)
		p->visible = dirty_inserted(v, loc->gb, loc->row, &loc->entry, tid) &&
			!dirty_dead(v, loc->gb, loc->row, &loc->entry, loc->captured_version, tid);
	else
		p->visible = row_visible(v, loc->gb, loc->row, NULL, &loc->entry, loc->captured_version);
	SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_VISIBLE);
}

bool
sift_tbl_f2_locate_visible(Relation rel, SiftF2Store **store, uint64 tid, SiftTblVis *vis,
						   bool hold_gb, SiftF2Loc *loc, uint64 *manifest_ver, bool *waiting, SiftF2PackedTry *packed)
{
	PointVisibility p = {.vis = vis};

	*waiting = false;
	*store = sift_f2_store_open(rel);
	if (!sift_f2_locate_checked_packed(rel, *store, tid, check_visible, &p, packed, loc, manifest_ver))
	{
		if (vis->snap->snapshot_type != SNAPSHOT_DIRTY)
			return false;
		if (sift_tbl_f2_wait_staged(rel, tid, vis->snap))
		{
			*waiting = true;
			return true;
		}
		if (!sift_f2_locate_checked(rel, *store, tid, check_visible, &p, loc, manifest_ver))
			return false;
	}
	if (packed != NULL && packed->found)
		return true;
	if (!p.visible)
	{
		sift_f2_gbuf_unref(loc->gb);
		loc->gb = NULL;
	}
	else if (hold_gb)
		loc->gb = sift_f2_gbuf_hold(loc->gb);
	return p.visible;
}

bool
sift_tbl_f2_tuple_satisfies_snapshot(Relation rel, TupleTableSlot *slot, Snapshot snapshot)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	uint64		tid = sift_tbl_tid_pack(&slot->tts_tid);
	SiftTblVis	v;
	SiftF2Loc	loc;
	bool		waiting;
	bool		ok;

	sift_stage_flush(rel);
	sift_tbl_f2_predicate_point(rel, tid, snapshot);
	sift_tbl_f2_vis_begin(&v, rel, snapshot);
	ok = sift_tbl_f2_locate_visible(rel, &store, tid, &v, false, &loc, NULL, &waiting, NULL);
	if (ok && !waiting)
		sift_f2_gbuf_unref(loc.gb);
	return ok;
}
