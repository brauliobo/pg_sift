/*
 * table/f2/fetch.c - reading rows of a sift_table by address: the index fetch, and the fetch of a row version, which a transaction keeps one of for all its rows.
 *
 * The granule of the last row stays with the fetch, so that the rows of one granule in a row of calls cost one lookup; what the snapshot sees of the pending deletes (the stage of the
 * transaction being part of them) is asked of the row, by its address, in each call that is not of SnapshotAny: a fetch holds no index of them, so a probe costs the same at the first
 * delete of a transaction and at the last. Point fetches reuse column delta state while its partition and snapshot stamps hold.
 *
 * A row of a part that has a row pack (f2_row_pack.h) is found by the address hash of the part and read from its block, with no granule: when its granule needs no version (frozen, settled for the
 * snapshot, or the rows of one transaction) and holds no deleted row. A part with a column delta reads the granule too, for the map of the patches. Any other row is read from its granule.
 */
#include "postgres.h"

#include "access/xact.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "storage/procarray.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "col/f2/meta.h"
#include "col/f2/part/vis.h"
#include "core/damage.h"
#include "core/dispatch.h"
#include "core/f2/vis.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/gcache.h"
#include "table/f2/row/state.h"
#include "table/f2/slot.h"
#include "table/f2/tbl.h"

/* ---- fetches by TID ---- */

/*
 * What tells two snapshots apart for the transactions they see: the running ones at the time (xmin, xmax and the xids in progress, which a copy of a snapshot keeps while it zeroes its
 * count of completions), the commands and subtransactions of this one. The xids live in the context of the fetch
 */
typedef struct SnapKey
{
	SnapshotType type;
	TransactionId xmin;
	TransactionId xmax;
	CommandId	curcid;
	uint32		xcnt;
	int32		subxcnt;
	bool		suboverflowed;
	bool		own_xid;
	bool		serializable;
	SubTransactionId subid;
	TransactionId *xids;		/* xip, then subxip */
	int			cap;
} SnapKey;

/* The subxids a snapshot lists: an overflowed one outside recovery has none worth reading, and CopySnapshot leaves its subxip NULL */
static int
snap_nsubxids(Snapshot snap)
{
	return snap->suboverflowed && !snap->takenDuringRecovery ? 0 : Max(snap->subxcnt, 0);
}

typedef struct SiftTblF2Fetch
{
	IndexFetchTableData base;
	const SiftTableFormatOps *ops;
	SiftF2Store *store;
	MemoryContext cx;
	MemoryContext rowcx;
	SiftF2GranuleBuf *gb;
	uint64		gb_version;		/* the manifest version gb and entry were located under: a newer one may have given the partition its first pending delete or column delta */
	bool		held;			/* gb is held across the calls of an index scan (sift_f2_gbuf_hold); the fetch of a transaction gives it back at its end itself */
	bool		gb_ext_held;	/* tx_fetch holds gb via ext_holds so gbuf_subxact_end never frees it out from under tx_fetch */
	bool		reset;			/* reset since its last row: an index scan that ends resets it too, so its next row, not the reset, writes the column deltas staged since */
	SiftPartitionEntry entry;
	SnapKey		vis_key;
	SiftTblVis	vis;
	SiftTblPagePdel *page_pdel;
	MemoryContext page_cx;
	SiftColDeltaScan *delta;
	SiftF2Frame **frames;		/* by attribute, the copy of the frame a virtual slot last read a cell of it from (sift_f2_slot_store) */
} SiftTblF2Fetch;

StaticAssertDecl(offsetof(SiftTblF2Fetch, ops) == offsetof(SiftTblFetchHeader, ops), "a fetch starts with SiftTblFetchHeader");

static bool
xids_same(const TransactionId *a, const TransactionId *b, int n)
{
	return n == 0 || memcmp(a, b, n * sizeof(TransactionId)) == 0;
}

/* Whether what the fetch learned of the transactions holds for the snapshot: SnapshotAny asks nothing of them, an MVCC snapshot of the same running transactions and commands sees them alike */
static bool
snap_same(const SnapKey *k, Snapshot snap)
{
	if (snap->snapshot_type != k->type || k->type == SNAPSHOT_ANY)
		return snap->snapshot_type == k->type;
	return k->type == SNAPSHOT_MVCC && k->xmin == snap->xmin && k->xmax == snap->xmax && k->curcid == snap->curcid && k->xcnt == snap->xcnt && k->subxcnt == snap->subxcnt &&
		k->suboverflowed == snap->suboverflowed && k->own_xid == FullTransactionIdIsValid(GetTopFullTransactionIdIfAny()) && k->serializable == IsolationIsSerializable() &&
		k->subid == GetCurrentSubTransactionId() && xids_same(k->xids, snap->xip, snap->xcnt) && xids_same(k->xids + snap->xcnt, snap->subxip, snap_nsubxids(snap));
}

static void
snap_key_set(SnapKey *k, Snapshot snap, MemoryContext cx)
{
	bool		mvcc = snap->snapshot_type == SNAPSHOT_MVCC;
	int			n = mvcc ? (int) snap->xcnt + snap_nsubxids(snap) : 0;

	if (n > k->cap)
	{
		if (k->xids != NULL)
			pfree(k->xids);
		k->cap = Max(n, 2 * k->cap);
		k->xids = MemoryContextAlloc(cx, k->cap * sizeof(TransactionId));
	}
	*k = (SnapKey) {.type = snap->snapshot_type,.xids = k->xids,.cap = k->cap};
	if (!mvcc)
		return;
	*k = (SnapKey) {.type = SNAPSHOT_MVCC,.xmin = snap->xmin,.xmax = snap->xmax,.curcid = snap->curcid,.xcnt = snap->xcnt,.subxcnt = snap->subxcnt,
		.suboverflowed = snap->suboverflowed,.own_xid = FullTransactionIdIsValid(GetTopFullTransactionIdIfAny()),.serializable = IsolationIsSerializable(),
	.subid = GetCurrentSubTransactionId(),.xids = k->xids,.cap = k->cap};
	if (snap->xcnt > 0)
		memcpy(k->xids, snap->xip, snap->xcnt * sizeof(TransactionId));
	if (snap_nsubxids(snap) > 0)
		memcpy(k->xids + snap->xcnt, snap->subxip, snap_nsubxids(snap) * sizeof(TransactionId));
}

static SiftTblF2Fetch *
fetch_new(Relation rel, MemoryContext parent, bool held)
{
	SiftTblF2Fetch *f = MemoryContextAllocZero(parent, sizeof(SiftTblF2Fetch));

	f->base.rel = rel;
	f->held = held;
	f->ops = &sift_tbl_v2_ops;
	f->store = sift_f2_store_open(rel);
	f->cx = parent;
	f->delta = sift_col_delta_scan_begin(rel, &f->vis, parent, true);
	/* MEM[MEM-TBL-11]: query-scoped f2 TID fetch ctx + rowcx (ALLOCSET_SMALL_SIZES) */
	f->rowcx = AllocSetContextCreate(parent, "sift f2 fetch row", ALLOCSET_SMALL_SIZES);
	f->frames = MemoryContextAllocZero(parent, Max(RelationGetDescr(rel)->natts, 1) * sizeof(SiftF2Frame *));
	return f;
}

bool
sift_tbl_f2_flush_host_pending(Relation rel)
{
	const SiftTxnStage *st = sift_stage_peek(rel);
	bool		any = st != NULL && st->host_pending > 0;

	sift_stage_flush_host_pending(rel);
	return any;
}

/* The column deltas of earlier commands are written before the index is read, as a sequential scan writes the stage at its start: a chain at its cap moves rows to new addresses */
struct IndexFetchTableData *
sift_tbl_f2_index_fetch_begin(Relation rel SIFT_TAM_FLAGS_PARAM)
{
	sift_stage_flush_host_pending(rel);
	return &fetch_new(rel, AllocSetContextCreate(CurrentMemoryContext, "sift f2 fetch", ALLOCSET_SMALL_SIZES), true)->base;
}

static void
fetch_drop_granule(SiftTblF2Fetch *f)
{
	if (f->gb == NULL)
		return;
	if (f->held)
		sift_f2_gbuf_unhold(f->gb);
	else
	{
		if (f->gb_ext_held)
		{
			f->gb->ext_holds--;
			f->gb_ext_held = false;
		}
		sift_f2_gbuf_unref(f->gb);
	}
	f->gb = NULL;
	f->gb_version = 0;
}

static void
fetch_drop_pdel(SiftTblF2Fetch *f)
{
	if (f->page_cx != NULL)
		MemoryContextReset(f->page_cx);
	f->page_pdel = NULL;
}

void
sift_tbl_f2_index_fetch_reset(struct IndexFetchTableData *data)
{
	SiftTblF2Fetch *f = (SiftTblF2Fetch *) data;

	fetch_drop_granule(f);
	fetch_drop_pdel(f);
	f->reset = true;
}

void
sift_tbl_f2_index_fetch_end(struct IndexFetchTableData *data)
{
	SiftTblF2Fetch *f = (SiftTblF2Fetch *) data;

	fetch_drop_granule(f);
	MemoryContextDelete(f->cx);
}

static int
row_in_granule(SiftF2GranuleBuf *gb, uint64 tid)
{
	const SiftGranuleDesc *t = &gb->gdesc;

	return tid < t->tid_min || tid > t->tid_max ? -1 : sift_f2_gbuf_row_of(gb, tid);
}

typedef struct PackedFetch
{
	SiftF2PackedTry try_packed;
	SiftTblF2Fetch *f;
	TupleTableSlot *slot;
	uint64		tid;
} PackedFetch;

/* Whether the snapshot sees the insert of the rows of the granule without a version of each: a frozen granule, a part whose inserters are all settled, or the rows of one transaction */
static bool
packed_inserted(SiftTblF2Fetch *f, const SiftF2PartPin *pin, const SiftGranuleDesc *gd)
{
	TransactionId xmin = XidFromFullTransactionId(gd->min_xid);

	if ((gd->flags & SIFT_GDESC_ALL_FROZEN) || (FullTransactionIdIsValid(f->vis.snap_xmin) && sift_vis_part_inserts_settled(&pin->desc, f->vis.snap_xmin)))
		return true;
	return (gd->flags & SIFT_GDESC_SINGLE_XACT) && (!TransactionIdIsNormal(xmin) || sift_vis_inserted_cached(&f->vis.xc, xmin, gd->single_cmin));
}

/* Whether the row is there for the snapshot, as sift_tbl_f2_vis_row decides it for a row of a granule that has no versions of its own */
static bool
packed_visible(SiftTblF2Fetch *f, SiftF2PartPin *pin, const SiftPartitionEntry *entry, uint32 granule_id, uint64 tid)
{
	if (!packed_inserted(f, pin, &pin->gdir[granule_id]) || sift_f2_pin_dv_granule(f->vis.rel, pin, granule_id) != NULL)
		return false;
	return !sift_tbl_f2_pending_dead(&f->vis, entry, tid);
}

static void
packed_store(PackedFetch *p, SiftF2PartPin *pin, const SiftPartitionEntry *entry, const SiftTidHashHit *hit)
{
	SiftTblF2Fetch *f = p->f;
	Relation	rel = f->base.rel;
	SiftF2GranuleBuf *volatile gb = NULL;
	const SiftColDeltaGranMap *gm = NULL;
	uint64		ver = p->try_packed.manifest_ver;

	if (!packed_visible(f, pin, entry, hit->granule_id, p->tid) ||
		!sift_manifest_entry_current(rel, entry, ver, &ver))
		return;
	PG_TRY();
	{
		if (entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA)
			gb = sift_f2_gcache_get(rel, f->store, pin, hit->granule_id);
		if (gb == NULL || sift_col_delta_scan_point(f->delta, entry, gb, ver, &gm))
		{
			sift_f2_slot_store_packed(p->slot, rel, f->store, pin, hit->granule_id,
									 (uint16) (hit->row_idx - pin->gdir[hit->granule_id].row_base),
									 sift_f2_gcache_row_pack_block(rel, pin, hit->row_idx / SIFT_ROW_PACK_ROWS), hit->row_idx % SIFT_ROW_PACK_ROWS,
									 p->tid, gb, sift_col_delta_scan_part_map(f->delta), gm, f->rowcx);
			p->try_packed.found = true;
		}
	}
	PG_FINALLY();
	{
		if (gb != NULL)
			sift_f2_gbuf_unref(gb);
	}
	PG_END_TRY();
}

/* The row of the address among the rows the hash names: true when it is one of them, whether or not the snapshot sees it (the granule path decides that again) */
static bool
packed_hit(SiftF2PartPin *pin, const SiftPartitionEntry *entry, const SiftTidHashHit *hits, int nhits, void *arg)
{
	PackedFetch *p = arg;
	Relation	rel = p->f->base.rel;

	for (int i = 0; i < nhits; i++)
	{
		const SiftTidHashHit *h = &hits[i];
		const SiftRowPackBlk *blk;

		blk = sift_f2_gcache_row_pack_block(rel, pin, h->row_idx / SIFT_ROW_PACK_ROWS);
		if (sift_row_pack_holds(blk, h->row_idx % SIFT_ROW_PACK_ROWS, p->tid))
		{
			packed_store(p, pin, entry, h);
			return true;
		}
	}
	return false;
}

static inline void
packed_try_init(SiftF2PackedTry *t, SiftF2PackedHit fn, void *arg)
{
	t->hit = fn;
	t->arg = arg;
}

static void
fetch_snapshot(SiftTblF2Fetch *f, Snapshot snapshot)
{
	Relation	rel = f->base.rel;

	if (!snap_same(&f->vis_key, snapshot))
	{
		fetch_drop_granule(f);
		fetch_drop_pdel(f);
		sift_tbl_f2_vis_begin(&f->vis, rel, snapshot);
		snap_key_set(&f->vis_key, snapshot, f->cx);
		sift_col_delta_scan_reset(f->delta);
	}
	f->vis.snap = f->vis.xc.snap = snapshot;
}

int
sift_tbl_f2_fetch_filter_page(IndexFetchTableData *data, Snapshot snap, BlockNumber vblock, uint64 *offmask)
{
	SiftTblF2Fetch *f = (SiftTblF2Fetch *) data;
	int			left = 0;

	sift_stage_flush(data->rel);
	fetch_snapshot(f, snap);
	if (f->page_cx == NULL)
		f->page_cx = AllocSetContextCreate(f->cx, "sift f2 filter page", ALLOCSET_SMALL_SIZES);
	sift_tbl_f2_filter_page(&f->vis, vblock, offmask, &f->page_pdel, f->page_cx);
	if (f->vis.serializable || snap->snapshot_type != SNAPSHOT_MVCC)
		fetch_drop_pdel(f);
	for (int w = 0; w < SIFT_TBL_OFFMASK_WORDS; w++)
		left += pg_popcount64(offmask[w]);
	return left;
}

#define SIFT_POINT_FETCH_MAX_RETRIES	8

/* Returns >0 if stored in slot, 0 if row not visible/absent, <0 to retry after concurrent partition change. */
static int
fetch_one_attempt(SiftTblF2Fetch *f, uint64 tid, Snapshot snapshot, TupleTableSlot *slot, bool locked)
{
	Relation	rel = f->base.rel;
	const SiftColDeltaGranMap *gm;
	int			row;

	row = f->gb != NULL && snapshot->snapshot_type == SNAPSHOT_MVCC && !f->vis.serializable ? row_in_granule(f->gb, tid) : -1;
	if (row >= 0 && (sift_stage_holds_in(rel, tid, tid) || !sift_manifest_entry_current(rel, &f->entry, f->gb_version, &f->gb_version)))
		row = -1;
	if (row >= 0)
	{
		SIFT_POINT("sift-fetch-located");
		if (!sift_tbl_f2_vis_point(&f->vis, f->gb, (uint16) row, &f->entry))
		{
			if (locked || sift_manifest_entry_current(rel, &f->entry, f->gb_version, &f->gb_version))
				return 0;
			fetch_drop_granule(f);
			return -1;
		}
	}
	else
	{
		PackedFetch packed = {.f = f,.slot = slot,.tid = tid};
		SiftF2Loc	loc;
		uint64		loc_version = 0;
		bool		waiting;

		if (snapshot->snapshot_type == SNAPSHOT_MVCC)
			packed_try_init(&packed.try_packed, packed_hit, &packed);
		if (!sift_tbl_f2_locate_visible(rel, &f->store, tid, &f->vis, f->held, &loc, &loc_version, &waiting,
										snapshot->snapshot_type == SNAPSHOT_MVCC ? &packed.try_packed : NULL))
			return 0;
		if (packed.try_packed.found)
			return 1;
		fetch_drop_granule(f);
		if (waiting)
		{
			sift_tbl_f2_staged_stub(slot, tid);
			return 1;
		}
		f->gb = loc.gb;
		if (!f->held)
		{
			f->gb->ext_holds++;
			f->gb_ext_held = true;
		}
		f->entry = loc.entry;
		f->gb_version = loc_version;
		row = loc.row;
	}
	if (sift_col_delta_scan_point(f->delta, &f->entry, f->gb, f->gb_version, &gm))
	{
		sift_f2_slot_store(slot, rel, f->store, f->gb, (uint16) row, sift_col_delta_scan_part_map(f->delta), gm, f->rowcx, f->frames);
		return 1;
	}
	fetch_drop_granule(f);
	return -1;
}

/*
 * A SERIALIZABLE fetch locates each row again: the entry of its partition can have taken its first column delta since the last row of the granule; so does a row the stage holds a record of,
 * which locating writes, and any row once its partition entry changed since the granule was located.
 */
static bool
fetch_one(SiftTblF2Fetch *f, uint64 tid, Snapshot snapshot, TupleTableSlot *slot)
{
	Relation	rel = f->base.rel;
	volatile SiftManifestPublish publish = {0};
	int			res = -1;

	if (f->reset && sift_tbl_f2_flush_host_pending(rel))
		sift_col_delta_scan_reset(f->delta);
	f->reset = false;
	fetch_snapshot(f, snapshot);
	/* Acquire the page predicate lock before reading the manifest/slabs so a concurrent writer's conflict-in check cannot slip past before we lock. */
	sift_tbl_f2_predicate_point(rel, tid, snapshot);
	ExecClearTuple(slot);
	MemoryContextReset(f->rowcx);
	for (int attempt = 0; attempt < SIFT_POINT_FETCH_MAX_RETRIES; attempt++)
	{
		res = fetch_one_attempt(f, tid, snapshot, slot, false);
		if (res >= 0)
			return res > 0;
		CHECK_FOR_INTERRUPTS();
	}
	/* Flush any staged state for tid before taking the shared publish lock to avoid self-deadlock on flush. */
	if (sift_stage_holds_in(rel, tid, tid))
		sift_stage_flush(rel);
	PG_TRY();
	{
		publish = sift_manifest_publish_lock(rel, LW_SHARED);
		res = fetch_one_attempt(f, tid, snapshot, slot, true);
	}
	PG_FINALLY();
	{
		sift_manifest_publish_unlock(publish);
	}
	PG_END_TRY();
	return res > 0;
}

bool
sift_tbl_f2_index_fetch_tuple(struct IndexFetchTableData *scan, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot, bool *call_again, bool *all_dead)
{
	uint64		packed = sift_tbl_tid_pack(tid);
	bool		found = fetch_one((SiftTblF2Fetch *) scan, packed, snapshot, slot);
	TransactionId xmax;

	if (found)
		sift_epq_ack_on_mvcc_fetch(scan->rel, snapshot, packed);
	*call_again = false;
	if (all_dead != NULL)
		*all_dead = !found && snapshot->snapshot_type == SNAPSHOT_MVCC && sift_row_dead_to_all(scan->rel, GlobalVisTestFor(scan->rel), packed, &xmax);
	return found;
}

uint64
sift_tbl_f2_fetch_order(struct IndexFetchTableData *scan, const ItemPointerData *tid)
{
	return sift_f2_locate_order(scan->rel, sift_f2_store_open(scan->rel), sift_tbl_tid_pack(tid));
}

/* ---- the fetch of the transaction ---- */

static SiftTblF2Fetch *tx_fetch = NULL;
static Oid	tx_relid = InvalidOid;
static uint64 tx_manifest_version = 0;
static bool tx_callback_registered = false;

/* The transaction ends: the fetch gives its granule back; its contexts go with TopTransactionContext */
static void
tx_fetch_xact_callback(XactEvent event, void *arg pg_attribute_unused())
{
	if (tx_fetch == NULL || event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PARALLEL_PRE_COMMIT || event == XACT_EVENT_PRE_PREPARE)
		return;
	fetch_drop_granule(tx_fetch);
	tx_fetch = NULL;
}

/* A subtransaction aborts: drop the transaction fetch and its granule so TopTransactionContext-owned state never dangles or leaks across ROLLBACK TO SAVEPOINT */
static void
tx_fetch_subxact_callback(SubXactEvent event, SubTransactionId mySubid pg_attribute_unused(),
						  SubTransactionId parentSubid pg_attribute_unused(), void *arg pg_attribute_unused())
{
	if (tx_fetch == NULL || event != SUBXACT_EVENT_ABORT_SUB)
		return;
	fetch_drop_granule(tx_fetch);
	MemoryContextDelete(tx_fetch->cx);
	tx_fetch = NULL;
}

/* The fetch for rows of the relation: kept while the relation, its store and its manifest are the ones it was made for, so that a transaction that fetches a row after row of it pays for the fetch once */
static SiftTblF2Fetch *
tx_fetch_for(Relation rel)
{
	SiftTblF2Fetch *f = tx_fetch;
	SiftF2Store *store = sift_f2_store_open(rel);
	uint64		version = sift_vis_f2_manifest_now(rel);

	if (f == NULL || f->base.rel != rel || tx_relid != RelationGetRelid(rel) || tx_manifest_version != version || f->store != store)
	{
		tx_fetch = NULL;
		if (f != NULL)
		{
			fetch_drop_granule(f);
			MemoryContextDelete(f->cx);
		}
		f = tx_fetch = fetch_new(rel, AllocSetContextCreate(TopTransactionContext, "sift f2 transaction fetch", ALLOCSET_SMALL_SIZES), false);
		tx_relid = RelationGetRelid(rel);
		tx_manifest_version = version;
		sift_xact_touch();
		if (!tx_callback_registered)
		{
			sift_xact_callback(tx_fetch_xact_callback, NULL);
			sift_subxact_callback(tx_fetch_subxact_callback, NULL);
			tx_callback_registered = true;
		}
	}
	return f;
}

bool
sift_tbl_f2_tuple_fetch_row_version(Relation rel, ItemPointer tid, Snapshot snapshot, TupleTableSlot *slot)
{
	SiftTblF2Fetch *f = tx_fetch_for(rel);
	bool		found;

	found = fetch_one(f, sift_tbl_tid_pack(tid), snapshot, slot);
	if (found)
		ExecMaterializeSlot(slot);
	return found;
}

bool
sift_tbl_f2_store_locked_row(Relation rel, SiftF2Store *store, SiftF2Loc *loc, TupleTableSlot *slot)
{
	SiftTblF2Fetch *f = tx_fetch_for(rel);
	const SiftColDeltaGranMap *gm;
	uint64		tid = sift_f2_gbuf_tids(loc->gb)[loc->row];
	volatile SiftManifestPublish publish = {0};
	bool		stored = false;
	bool		absent = false;

	fetch_snapshot(f, SnapshotAny);
	for (int retry = 0; retry < SIFT_POINT_FETCH_MAX_RETRIES; retry++)
	{
		SiftF2Loc	now;
		uint64		ver;

		if (sift_col_delta_scan_point(f->delta, &loc->entry, loc->gb, 0, &gm))
		{
			sift_f2_slot_store(slot, rel, store, loc->gb, loc->row, sift_col_delta_scan_part_map(f->delta), gm, CurrentMemoryContext, NULL);
			return true;
		}
		CHECK_FOR_INTERRUPTS();
		ver = sift_vis_f2_manifest_now(rel);
		if (sift_f2_locate_cached_read(rel, store, tid, &now))
		{
			now.gb = sift_f2_gbuf_hold(now.gb);
			sift_f2_gbuf_unhold(loc->gb);
			*loc = now;
		}
		else if (sift_manifest_entry_current(rel, &loc->entry, ver, NULL))
			return false;
	}
	PG_TRY();
	{
		SiftF2Loc	now;

		publish = sift_manifest_publish_lock(rel, LW_SHARED);
		if (sift_f2_locate_cached_read(rel, store, tid, &now))
		{
			now.gb = sift_f2_gbuf_hold(now.gb);
			sift_f2_gbuf_unhold(loc->gb);
			*loc = now;
			if (sift_col_delta_scan_point(f->delta, &loc->entry, loc->gb, 0, &gm))
			{
				sift_f2_slot_store(slot, rel, store, loc->gb, loc->row, sift_col_delta_scan_part_map(f->delta), gm, CurrentMemoryContext, NULL);
				stored = true;
			}
		}
		else
			absent = true;
	}
	PG_FINALLY();
	{
		sift_manifest_publish_unlock(publish);
	}
	PG_END_TRY();
	if (stored)
		return true;
	if (absent)
		return false;
	ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
					errmsg("sift table \"%s\": row moved repeatedly during materialization", RelationGetRelationName(rel))));
	return false;
}
