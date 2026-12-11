/*
 * col/f2/write.c - the writes of an index of format major 2 after its build: aminsert stages the row in the transaction (col/l0_stage.h), ambulkdelete finds the TIDs VACUUM says are
 * dead and puts them in the deletion vectors (col/delete.h), amvacuumcleanup compacts the partitions and gives the matured extents back (col/compact.h, core/fsm.h).
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/table.h"
#include "access/transam.h"
#include "access/xact.h"
#include "catalog/pg_trigger.h"
#include "commands/progress.h"
#include "commands/vacuum.h"
#include "miscadmin.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "storage/procarray.h"
#include "utils/backend_status.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"
#include "utils/timestamp.h"
#ifdef SIFT_TESTING
#include "funcapi.h"
#include "utils/builtins.h"
#endif

#include "col/f2/f2.h"
#include "col/track_hear.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/journal.h"
#include "col/f2/part/idx.h"
#include "col/f2/uniq/unique.h"
#include "col/f2/vac_sparse.h"
#include "col/f2/vacuum/vm.h"
#include "col/f2/heap_probe.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/compact/compact.h"
#include "col/f2/del/delete.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/scope/scope.h"
#include "col/f2/scope/int.h"
#include "col/f2/store/store.h"
#include "col/f2/tier/host.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/slab.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "core/cachebudget.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/errctx.h"
#include "core/horizon.h"
#include "core/visibility/visibility.h"
#include "core/f2/gate.h"
#include "core/maint/sched.h"
#include "core/f2/progress.h"
#include "core/memtrack.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/pace.h"
#include "core/page_io.h"
#include "core/restrict.h"
#include "col/scope/scope.h"
#include "core/xid_cache.h"
#include "core/sql/sql.h"
#include "table/utility/validate.h"

#define F2_TID_BATCH_GRANULES		1024
#define CIC_SNAPSHOT_LOG_MS		5000

#ifdef SIFT_TESTING
typedef struct VacStatsAccum
{
	uint64		parts_clean_skipped;
	uint64		parts_sparse_probed;
	uint64		parts_tid_scanned;
	uint64		granules_clean_skipped;
	uint64		granules_tid_scanned;
	uint64		sparse_hash_probes;
	uint64		slab_rows_offered;
} VacStatsAccum;

static VacStatsAccum vac_stats;

PG_FUNCTION_INFO_V1(sift_test_f2_vac_stats);

Datum
sift_test_f2_vac_stats(PG_FUNCTION_ARGS)
{
	bool		reset = PG_GETARG_BOOL(0);
	Datum		values[7];
	bool		nulls[7] = {false};

	values[0] = Int64GetDatum((int64) vac_stats.parts_clean_skipped);
	values[1] = Int64GetDatum((int64) vac_stats.parts_sparse_probed);
	values[2] = Int64GetDatum((int64) vac_stats.parts_tid_scanned);
	values[3] = Int64GetDatum((int64) vac_stats.granules_clean_skipped);
	values[4] = Int64GetDatum((int64) vac_stats.granules_tid_scanned);
	values[5] = Int64GetDatum((int64) vac_stats.sparse_hash_probes);
	values[6] = Int64GetDatum((int64) vac_stats.slab_rows_offered);
	if (reset)
		memset(&vac_stats, 0, sizeof(vac_stats));
	PG_RETURN_DATUM(sift_result_row(fcinfo, values, nulls));
}
#endif

static SiftCell *stage_cells = NULL;
static SiftCell **stage_elem = NULL;
static int	stage_scratch_cap = 0;
static bool stage_scratch_hooked = false;

static void
stage_scratch_xact(XactEvent event, void *arg pg_attribute_unused())
{
	if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_ABORT ||
		event == XACT_EVENT_PARALLEL_COMMIT || event == XACT_EVENT_PARALLEL_ABORT)
	{
		stage_cells = NULL;
		stage_elem = NULL;
		stage_scratch_cap = 0;
	}
}

void
sift_f2_stage_row(Relation index, const Datum *values, const bool *isnull, ItemPointer heap_tid, SiftStageBy by)
{
	SiftF2Rel  *f = sift_f2_rel(index);
	MemoryContext rowcxt = sift_col_rel_rowcxt(sift_col_rel(index));
	uint8		key[SIFT_BOUND_BYTES];
	SiftTxnStage *st = sift_stage_get(index, &f->spec);

	if (!stage_scratch_hooked)
	{
		sift_xact_callback(stage_scratch_xact, NULL);
		stage_scratch_hooked = true;
	}
	if (f->ncols > stage_scratch_cap)
	{
		int			cap = Max(f->ncols, 16);

		/* check-memory: allow bounded to SIFT_F2_MAX_COLS leaves */
		stage_cells = stage_cells != NULL ? repalloc(stage_cells, (Size) cap * sizeof(SiftCell))
			: MemoryContextAlloc(TopTransactionContext, (Size) cap * sizeof(SiftCell));
		/* check-memory: allow bounded to SIFT_F2_MAX_COLS leaves */
		stage_elem = stage_elem != NULL ? repalloc(stage_elem, (Size) cap * sizeof(SiftCell *))
			: MemoryContextAlloc(TopTransactionContext, (Size) cap * sizeof(SiftCell *));
		stage_scratch_cap = cap;
	}
	memset(stage_cells, 0, (Size) f->ncols * sizeof(SiftCell));
	memset(stage_elem, 0, (Size) f->ncols * sizeof(SiftCell *));
	sift_f2_row(index, f, rowcxt, heap_tid, values, isnull, stage_cells, stage_elem, key);
	sift_stage_add(index, st, key, sift_f2_tid(heap_tid), by,
				   stage_cells, (const SiftCell *const *) stage_elem);
	MemoryContextReset(rowcxt);
}

/* indexUnchanged is derived from the SET list: a BEFORE UPDATE row trigger may change an indexed column the list does not name */
static bool
index_columns_kept(Relation heap, bool indexUnchanged)
{
	return indexUnchanged && !(heap->trigdesc != NULL && heap->trigdesc->trig_update_before_row);
}

bool
sift_f2_aminsert(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid, Relation heap, IndexUniqueCheck checkUnique, bool indexUnchanged, IndexInfo *indexInfo)
{
	sift_f2_journal_added(index);
	if (index_columns_kept(heap, indexUnchanged))
		sift_f2_track_note_unchanged(index, heap_tid);
	if (checkUnique != UNIQUE_CHECK_NO)
		return sift_f2_unique_insert(index, heap, values, isnull, heap_tid, checkUnique, indexInfo);
	sift_f2_stage_row(index, values, isnull, heap_tid, sift_stage_by(GetCurrentTransactionId(), GetCurrentCommandId(true)));
	return false;
}

static bool cic_scope_validating = false;
static bool cic_scope_deferred_slabs = false;

bool
sift_f2_try_settled_manifest(Relation rel, const SiftPartSpec *spec, uint64 budget, SiftManifestRead *out)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	bool		changed = false;
	bool		defer_slabs = false;

	if (cic_scope_validating)
	{
		uint64		part_rows = 0,
					slab_rows = 0;

		for (int i = 0; i < mr.n; i++)
		{
			BlockNumber l0_head = sift_part_l0_head(rel, &mr.entries[i]);

			part_rows += mr.entries[i].total_rows;
			if (l0_head != InvalidBlockNumber)
				slab_rows += sift_l0_slab_rows(rel, mr.entries[i].part_id, l0_head);
		}
		if (slab_rows > 0 && slab_rows * 100 < sift_f2s_overlay_rows(part_rows) * 80)
		{
			defer_slabs = true;
			cic_scope_deferred_slabs = true;
		}
	}
	for (int i = 0; i < mr.n; i++)
	{
		if (sift_maint_step_spent(budget))
			break;
		if (!defer_slabs && sift_part_l0_head(rel, &mr.entries[i]) != InvalidBlockNumber)
			changed |= sift_l0_slab_flush(rel, mr.entries[i].part_id, mr.entries[i].key_lo, spec);
		if (sift_maint_step_spent(budget))
			break;
		if (!defer_slabs && sift_part_pd_head(rel, &mr.entries[i]) != InvalidBlockNumber)
			changed |= sift_del_bulk(rel, mr.entries[i].part_id, mr.entries[i].key_lo, NULL, 0, true, spec) > 0;
		if (sift_maint_step_spent(budget))
			break;
		changed |= sift_dv_consolidate(rel, mr.entries[i].part_id, mr.entries[i].key_lo) > 0;
	}
	if (sift_maint_step_spent(budget))
	{
		pfree(mr.entries);
		return false;
	}
	if (changed)
	{
		pfree(mr.entries);
		mr = sift_manifest_read_range(rel, NULL, NULL);
	}
	*out = mr;
	return true;
}

SiftManifestRead
sift_f2_settled_manifest(Relation rel, const SiftPartSpec *spec)
{
	SiftManifestRead mr;

	(void) sift_f2_try_settled_manifest(rel, spec, UINT64_MAX, &mr);
	return mr;
}

typedef struct ProbeApplyCtx
{
	Relation	rel;
	const SiftPartSpec *spec;
	IndexBulkDeleteResult *stats;
	SiftPartitionEntry *slots;
	int			nslots;
	int			cap;
} ProbeApplyCtx;

static inline bool
probe_hit_less(const SiftProbeDeadHit *a, const SiftProbeDeadHit *b)
{
	return a->part_slot != b->part_slot ? a->part_slot < b->part_slot : a->rec.tid < b->rec.tid;
}

SIFT_DEFINE_SORT(sort_probe_hits, SiftProbeDeadHit, probe_hit_less)

/* The entries the heap has no live version for, deleted a partition at a time: the addresses resolve against the parts the partition holds now */
static void
apply_probe_dead(void *arg, const SiftProbeDeadHit *hits_in, int nhits)
{
	ProbeApplyCtx *ctx = arg;
	/* check-memory: allow bounded by maint_mem / 8 */
	SiftProbeDeadHit *hits = palloc((Size) nhits * sizeof(SiftProbeDeadHit));
	/* check-memory: allow bounded by maint_mem / 8 */
	SiftPendDelRec *recs = palloc((Size) nhits * sizeof(SiftPendDelRec));

	memcpy(hits, hits_in, (Size) nhits * sizeof(SiftProbeDeadHit));
	sort_probe_hits(hits, (size_t) nhits);
	for (int s0 = 0, s1; s0 < nhits; s0 = s1)
	{
		const uint16 pslot = hits[s0].part_slot;
		const SiftPartitionEntry *e;
		int			resolved;

		for (s1 = s0; s1 < nhits && hits[s1].part_slot == pslot; s1++)
			recs[s1 - s0] = hits[s1].rec;
		SIFT_INVARIANT(pslot < ctx->nslots, "sift: probe part_slot %u out of range %d", pslot, ctx->nslots);
		e = &ctx->slots[pslot];
		resolved = sift_del_bulk(ctx->rel, e->part_id, e->key_lo, recs, s1 - s0, false, ctx->spec);
		ctx->stats->tuples_removed += resolved;
		ctx->stats->num_index_tuples -= resolved;
	}
	pfree(recs);
	pfree(hits);
}

/* Collects the dead rows the callback of VACUUM names, in the list of a partition in cx; the list leaves for the partition's parts when it holds a quarter of the maintenance budget */
typedef struct DeadList
{
	SiftPendDelRec *recs;
	int			n;
	int			cap;
	int			max;
	MemoryContext cx;
	Relation	rel;
	const SiftPartitionEntry *entry;
	const SiftPartSpec *spec;
	IndexBulkDeleteResult *stats;
	const SiftVmDirtySet *vm;	/* the heap blocks that are not all-visible: the rows in the others have no dead tuple to offer */
	const SiftCdRemapMap *rm;	/* the rows that moved to another address in the column delta chain: the address offered is the one they have now */
	SiftHeapProbe *probe;		/* the validation of a concurrent build or online track_seal: rows without a live heap version are dead */
	ProbeApplyCtx *probe_ctx;
	uint16		part_slot;
	uint64	   *scanned;
	const uint64 *sparse_tids;
	int			sparse_ntids;
	bool		use_sparse;
	bool		probe_all;		/* online track_seal also probes slabs, non-build parts and VM all-visible pages */
	bool		folded;			/* the pending deletes of the partition were resolved by a flush of dead rows */
} DeadList;

/* The rows are gone from the index in the manifest before VACUUM marks their heap pages all-visible (core/vis_f2.h): never a pending delete */
static void
flush_dead(DeadList *dead)
{
	if (dead->n == 0)
		return;
	(void) sift_del_bulk(dead->rel, dead->entry->part_id, dead->entry->key_lo, dead->recs, dead->n, dead->probe == NULL, dead->spec);
	dead->folded = dead->probe == NULL;
	dead->stats->tuples_removed += dead->n;
	dead->stats->num_index_tuples -= dead->n;
	dead->n = 0;
}

static void
record_dead(void *arg, SiftPendDelRec rec)
{
	DeadList   *dead = arg;

	if (dead->n == dead->cap)
	{
		dead->cap = Min(Max(64, dead->cap * 2), dead->max);
		dead->recs = dead->recs ? repalloc(dead->recs, dead->cap * sizeof(SiftPendDelRec)) : MemoryContextAlloc(dead->cx, dead->cap * sizeof(SiftPendDelRec));
	}
	dead->recs[dead->n++] = rec;
	if (dead->n == dead->max)
		flush_dead(dead);
}

/* No row of the part has a heap tuple a vacuum may find dead: its addresses, and those its rows moved to, lie in blocks the visibility map says all-visible */
static bool
clean_part(const DeadList *dead, const SiftPartDesc *d)
{
	return d->tid_max != 0 && !sift_vm_dirty_overlaps(dead->vm, d->tid_min >> 16, d->tid_max >> 16) && !sift_cd_remap_part_in_dirty(dead->rm, d->part_gen, dead->vm);
}

static bool
clean_granule(const DeadList *dead, const SiftPartDesc *d, const SiftTidIndexEntry *t, uint32 g)
{
	return t != NULL && !sift_vm_dirty_overlaps_bloom(dead->vm, t->tid_min >> 16, t->tid_max >> 16, t->blk_bloom) && !sift_cd_remap_granule_in_dirty(dead->rm, d->part_gen, g, dead->vm);
}

/* The address of a row a vacuum is offered: the one its row has now, never the one it had, whose tuple the heap reclaims while the row stays */
static uint64
offered_tid(SiftCdRemapCursor *moves, int row, uint64 raw)
{
	uint64		moved = sift_cd_remap_cursor_new_tid(moves, (uint16) row);

	return moved != 0 ? moved : raw;
}

typedef struct PartOffer
{
	IndexBulkDeleteCallback callback;
	void	   *state;
	DeadList   *dead;
	const SiftDvMask *masks;
	uint64		gen;
	uint64		live;
	uint16		part_slot;
	bool		probe_part;
} PartOffer;

static void
validation_progress(DeadList *dead, uint64 n)
{
	if (dead->scanned != NULL)
	{
		*dead->scanned += n;
		pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, *dead->scanned);
	}
}

static void
offer_granule(void *arg, uint32 g, const uint64 *tids, uint16 nrows)
{
	PartOffer  *offer = arg;
	DeadList   *dead = offer->dead;
	const SiftDvMask *mask = offer->masks != NULL ? &offer->masks[g] : NULL;
	const int	live = nrows - (mask != NULL ? mask->ndead : 0);

	CHECK_FOR_INTERRUPTS();
	if ((mask == NULL || mask->ndead == 0) && dead->rm == NULL)
	{
		for (int r = 0; r < nrows; r++)
		{
			ItemPointerData ip;
			uint64		tid = tids[r];

			sift_f2_tid_set(&ip, tid);
			if (offer->callback != NULL && offer->callback(&ip, offer->state))
				record_dead(dead, (SiftPendDelRec) {.tid = tid,.xmax = InvalidTransactionId});
			else if (offer->probe_part)
				sift_heap_probe_add(dead->probe, tid, offer->part_slot, apply_probe_dead, dead->probe_ctx);
		}
	}
	else
	{
		SiftCdRemapCursor moves;

		sift_cd_remap_cursor_init(&moves, dead->rm, offer->gen, g);
		for (int r = 0; r < nrows; r++)
		{
			uint64		tid;
			ItemPointerData ip;

			if (sift_dv_mask_has(mask, (uint16) r))
				continue;
			tid = offered_tid(&moves, r, tids[r]);
			sift_f2_tid_set(&ip, tid);
			if (offer->callback != NULL && offer->callback(&ip, offer->state))
				record_dead(dead, (SiftPendDelRec) {.tid = tid,.xmax = InvalidTransactionId});
			else if (offer->probe_part)
				sift_heap_probe_add(dead->probe, tid, offer->part_slot, apply_probe_dead, dead->probe_ctx);
		}
	}
	offer->live += live;
	validation_progress(dead, live);
}

/*
 * The live rows of one part: each TID is offered to the callback, and the ones it says are dead are collected. Only the _tid column is read, the granules a batch at a time through one
 * stream of blocks; parts and granules that lie in blocks all-visible (or have no global sparse dead TIDs during VACUUM) are skipped or probed via SEC_TID_HASH.
 */
static uint64
offer_part(Relation rel, const SiftPartitionEntry *e, const SiftPartDesc *d,
		   IndexBulkDeleteCallback cb, void *state, DeadList *dead, uint32 batch_granules)
{
	SiftPart   *part;
	SiftGranuleDesc *dir;
	const SiftTidIndexEntry *tix;
	uint64		len;
	int			c0 = 0,
				c1 = 0;
	const bool	probe_part = dead->probe != NULL &&
		(dead->probe_all || (d->level > 0 && ((d->flags & SIFT_PART_FLAG_BUILT) != 0 || d->level >= SIFT_MAX_PART_LEVEL)));
	SiftIoMode	visit_mode = dead->probe != NULL ? SIFT_IOS_FULL_SEQ : SIFT_IOS_MAINT_SEQ;
	PartOffer	offer = {
		.callback = cb,
		.state = state,
		.dead = dead,
		.gen = d->part_gen,
		.part_slot = dead->part_slot,
		.probe_part = probe_part,
	};

	if (clean_part(dead, d))
	{
#ifdef SIFT_TESTING
		vac_stats.parts_clean_skipped++;
#endif
		return d->nrows - d->ndead;
	}
	if (dead->use_sparse)
	{
		if (dead->rm != NULL)
			sift_vac_sparse_remaps(rel, e, d, dead->rm, dead->sparse_tids, dead->sparse_ntids, record_dead, dead);
		if (d->tid_max != 0)
		{
			sift_vac_sparse_range(dead->sparse_tids, dead->sparse_ntids, d->tid_min, d->tid_max, &c0, &c1);
			if (c0 == c1)
			{
#ifdef SIFT_TESTING
				vac_stats.parts_clean_skipped++;
#endif
				return d->nrows - d->ndead;
			}
		}
	}
	part = sift_part_open_desc(rel, d, (uint32) e->part_id);
	if (dead->probe == NULL)
		part->io_mode = SIFT_IOS_MAINT_SEQ;
	dir = sift_part_granule_dir(rel, part);
	if (d->dv_blk != InvalidBlockNumber)
		offer.masks = sift_dv_read_masks(rel, d, dir, part->hdr.ngranules);
	if (dead->use_sparse && part->remote == NULL && d->tid_max != 0 && sift_part_section(part, SEC_TID_HASH) != NULL)
	{
#ifdef SIFT_TESTING
		uint64	   *probes = &vac_stats.sparse_hash_probes;

		vac_stats.parts_sparse_probed++;
#else
		uint64	   *probes = NULL;
#endif
		sift_vac_sparse_probe_hash(rel, part, d, dir, offer.masks, dead->rm, dead->sparse_tids + c0, c1 - c0, record_dead, dead, probes);
		return d->nrows - d->ndead;
	}
#ifdef SIFT_TESTING
	vac_stats.parts_tid_scanned++;
#endif
	tix = dead->vm->all_dirty ? NULL : sift_part_read_section(rel, part, SEC_TID_INDEX, &len);
	for (uint32 g0 = 0; g0 < part->hdr.ngranules;)
	{
		uint32		n = 0;
		bool		skip = clean_granule(dead, d, tix != NULL ? &tix[g0] : NULL, g0) ||
			(dead->use_sparse && d->tid_max != 0 &&
			 !sift_vac_sparse_granule_hits(dead->rm, dead->vm, d, tix != NULL ? &tix[g0] : NULL, g0, dead->sparse_tids + c0, c1 - c0));

		if (skip)
		{
			offer.live += dir[g0].nrows - (offer.masks != NULL ? offer.masks[g0].ndead : 0);
			g0++;
#ifdef SIFT_TESTING
			vac_stats.granules_clean_skipped++;
#endif
			continue;
		}
		n = 1;
		while (n < batch_granules && g0 + n < part->hdr.ngranules)
		{
			bool		next_skip = clean_granule(dead, d, tix != NULL ? &tix[g0 + n] : NULL, g0 + n) ||
				(dead->use_sparse && d->tid_max != 0 &&
				 !sift_vac_sparse_granule_hits(dead->rm, dead->vm, d, tix != NULL ? &tix[g0 + n] : NULL, g0 + n, dead->sparse_tids + c0, c1 - c0));

			if (next_skip)
				break;
			n++;
		}
#ifdef SIFT_TESTING
		vac_stats.granules_tid_scanned += n;
#endif
		sift_part_visit_tids(rel, part, dir, g0, n, visit_mode, offer_granule, &offer);
		g0 += n;
	}
	return offer.live;
}

/*
 * The rows of the slab of a partition, offered as they are: the slab is read under share locks and nothing is written, so that a CREATE INDEX CONCURRENTLY that finds nothing dead
 * stops no writer. The rows the callback names are deleted by sift_del_bulk, which settles the slab first.
 * Slab rows were inserted after Phase 1 committed track_changes, so CIC never needs sift_heap_probe for them.
 */
static uint64
offer_slab(Relation rel, const SiftPartitionEntry *e, BlockNumber l0_head, const SiftPartSpec *spec, IndexBulkDeleteCallback cb, void *state, DeadList *dead)
{
	SiftRowBuf *rb;
	uint64		live;

	if (sift_l0_slab_is_href(rel, e->part_id, l0_head))
	{
		uint32		n;
		SiftL0HeapRef *refs = sift_l0_href_refs(rel, e->part_id, l0_head, &n);

		for (uint32 i = 0; i < n; i++)
		{
			ItemPointerData ip = refs[i].ctid;
			uint64		tid = sift_f2_tid(&ip);

			if (cb != NULL && cb(&ip, state))
				record_dead(dead, (SiftPendDelRec) {.tid = tid,.xmax = InvalidTransactionId});
			else if (dead->probe != NULL && dead->probe_all)
				sift_heap_probe_add(dead->probe, tid, dead->part_slot, apply_probe_dead, dead->probe_ctx);
		}
		pfree(refs);
#ifdef SIFT_TESTING
		vac_stats.slab_rows_offered += n;
#endif
		return n;
	}
	rb = sift_rowbuf_new(spec);
	sift_l0_slab_read(rel, e->part_id, l0_head, rb, spec, NULL, NULL, NULL);
	for (int r = 0; r < rb->n; r++)
	{
		ItemPointerData ip;

		sift_f2_tid_set(&ip, rb->tid[r]);
		if (cb != NULL && cb(&ip, state))
			record_dead(dead, (SiftPendDelRec) {.tid = rb->tid[r],.xmax = InvalidTransactionId});
		else if (dead->probe != NULL && dead->probe_all)
			sift_heap_probe_add(dead->probe, rb->tid[r], dead->part_slot, apply_probe_dead, dead->probe_ctx);
	}
	live = rb->n;
#ifdef SIFT_TESTING
	vac_stats.slab_rows_offered += live;
#endif
	sift_rowbuf_free(rb);
	return live;
}

/* Log the backends whose snapshot is old enough to stall WaitForOlderSnapshots: the wait of a concurrent build is normal, so it goes to the server log, as log_lock_waits does */
static void
log_older_snapshots(const char *phase)
{
	TransactionId limit_xmin = ActiveSnapshotSet() ? GetActiveSnapshot()->xmin : TransactionXmin;
	VirtualTransactionId *vxids;
	int			nvxids = 0;
	TimestampTz now;

	if (!TransactionIdIsNormal(limit_xmin))
		return;
	vxids = GetCurrentVirtualXIDs(limit_xmin, true, false,
								  PROC_IS_AUTOVACUUM | PROC_IN_VACUUM | PROC_IN_SAFE_IC, &nvxids);
	if (nvxids == 0)
	{
		pfree(vxids);
		return;
	}
	now = GetCurrentTimestamp();
	for (int i = 0; i < nvxids; i++)
	{
		const PgBackendStatus *s = vxids[i].procNumber != INVALID_PROC_NUMBER ? pgstat_get_beentry_by_proc_number(vxids[i].procNumber) : NULL;

		if (s != NULL && s->st_procpid > 0 && s->st_xact_start_timestamp != 0 &&
			TimestampDifferenceExceeds(s->st_xact_start_timestamp, now, CIC_SNAPSHOT_LOG_MS))
			ereport(LOG, (errmsg("CIC %s WaitForOlderSnapshots may block on PID %d (vxid %d/%u, app=%s, age=%lds)",
								 phase, s->st_procpid, vxids[i].procNumber, vxids[i].localTransactionId,
								 s->st_appname != NULL && s->st_appname[0] ? s->st_appname : "-",
								 (long) ((now - s->st_xact_start_timestamp) / USECS_PER_SEC))));
	}
	pfree(vxids);
}

/* The validation pass of a concurrent build (the only caller of ambulkdelete that asks for progress reports): the journals of the relations of the pairs are filled, and the summaries the first pass prebuilt are patched with what changed since */
static bool
scope_validated(Relation rel)
{
	Relation	heap = table_open(rel->rd_index->indrelid, AccessShareLock);
	bool		deferred = false;
	bool		replaced = false;

	SIFT_SCOPE_NOTE_VALIDATED();
	log_older_snapshots("scope journal validation");
	sift_scope_journals_validate();
	SIFT_F2_GATE(SIFT_COL_GATE_FILL);
	sift_f2_progress_scopes(heap, rel);
	cic_scope_validating = true;
	cic_scope_deferred_slabs = false;
	PG_TRY();
	{
		replaced = sift_f2_scope_validate(heap, rel);
		deferred = cic_scope_deferred_slabs;
	}
	PG_FINALLY();
	{
		cic_scope_validating = false;
		cic_scope_deferred_slabs = false;
	}
	PG_END_TRY();
	if (deferred)
		(void) sift_f2_maint_request(rel, SIFT_MK_SLAB_FLUSH, 0, NULL);
	sift_f2_progress_scopes_done(heap, rel);
	table_close(heap, NoLock);
	return replaced;
}

/*
 * The live rows of every part offered to the callback (VACUUM), or probed against the heap: the validation of a concurrent build (validate), and a seal of track_changes
 * that has no callback and finds the dead rows in the heap alone
 */
static void
probe_index_parts(Relation rel, Relation heap, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *callback_state,
				  bool all_dirty, bool validate, bool probe_all)
{
	SiftF2Rel  *f = sift_f2_rel(rel);
	SiftManifestRead mr;
	SiftVmDirtySet vm;
	SiftHeapProbe probe;
	MemoryContext part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 bulkdelete part"),
				partition_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 bulkdelete partition"),
				probe_cx = NULL;
	uint64		scanned = 0;
	int			dead_max = (int) Max(64, Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1) / sizeof(SiftPendDelRec), MaxAllocSize / sizeof(SiftPendDelRec)));
	uint32		batch_granules = (uint32) Max(64, Min(F2_TID_BATCH_GRANULES,
													  (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1) / 16384)));
	uint64	   *sparse_tids = NULL;
	int			sparse_ntids = 0;
	bool		use_sparse = false;
	ProbeApplyCtx probe_ctx = {.rel = rel,.spec = &f->spec,.stats = stats};
	const bool	use_probe = validate || callback == NULL;

	if (validate)
		pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, 0);
	if (use_probe)
	{
		sift_heap_probe_begin(&probe, heap, !probe_all);
		probe_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 bulkdelete probe");
	}
	mr = sift_manifest_read_range(rel, NULL, NULL);
	if (use_probe && mr.n > 0)
	{
		MemoryContext p_old = MemoryContextSwitchTo(probe_cx);

		probe_ctx.cap = Min(mr.n, (int) PG_UINT16_MAX);
		/* check-memory: allow bounded by Min(mr.n, PG_UINT16_MAX) partitions per batch */
		probe_ctx.slots = palloc((Size) probe_ctx.cap * sizeof(SiftPartitionEntry));
		MemoryContextSwitchTo(p_old);
	}
	sift_vm_dirty_build(&vm, heap, all_dirty);
	if (!use_probe)
		use_sparse = sift_vac_sparse_collect(&vm, callback, callback_state, &sparse_tids, &sparse_ntids);
	for (int i = 0; i < mr.n; i++)
	{
		const SiftPartitionEntry *e = &mr.entries[i];
		MemoryContext old = MemoryContextSwitchTo(partition_cx);
		SiftPartDesc *parts;
		SiftCdRemapMap *rm = sift_cdi_remap_load(rel, e, NULL, mr.version);
		int			np;
		uint16		part_slot = 0;
		DeadList	dead = {
			.max = dead_max,
			.cx = partition_cx,
			.rel = rel,
			.entry = e,
			.spec = &f->spec,
			.stats = stats,
			.vm = &vm,
			.rm = rm,
			.probe = use_probe ? &probe : NULL,
			.probe_ctx = use_probe ? &probe_ctx : NULL,
			.scanned = validate ? &scanned : NULL,
			.sparse_tids = sparse_tids,
			.sparse_ntids = sparse_ntids,
			.use_sparse = use_sparse,
			.probe_all = probe_all,
		};

		sift_vacuum_delay_point();
		if (use_probe)
		{
			MemoryContext p_old;

			if (probe_ctx.nslots >= probe_ctx.cap)
			{
				MemoryContextSwitchTo(old);
				sift_heap_probe_flush(&probe, apply_probe_dead, &probe_ctx);
				MemoryContextReset(probe_cx);
				p_old = MemoryContextSwitchTo(probe_cx);
				probe_ctx.cap = Min(mr.n - i, (int) PG_UINT16_MAX);
				/* check-memory: allow bounded by Min(mr.n, PG_UINT16_MAX) partitions per batch */
				probe_ctx.slots = palloc((Size) probe_ctx.cap * sizeof(SiftPartitionEntry));
				probe_ctx.nslots = 0;
				MemoryContextSwitchTo(partition_cx);
			}
			p_old = MemoryContextSwitchTo(probe_cx);
			part_slot = (uint16) probe_ctx.nslots++;
			probe_ctx.slots[part_slot] = *e;
			MemoryContextSwitchTo(p_old);
			dead.part_slot = part_slot;
		}
		{
			SiftPartTailView tv;

			sift_part_tail_read(rel, e, &tv);
			if (tv.l0_head != InvalidBlockNumber)
			{
				uint64		n = offer_slab(rel, e, tv.l0_head, &f->spec, callback, callback_state, &dead);

				stats->num_index_tuples += n;
				validation_progress(&dead, n);
			}
		}
		parts = sift_manifest_read_parts(rel, e, &np);
		for (int p = 0; p < np; p++)
		{
			sift_vacuum_delay_point();
			MemoryContextSwitchTo(part_cx);
			stats->num_index_tuples += offer_part(rel, e, &parts[p], callback, callback_state, &dead, batch_granules);
			MemoryContextSwitchTo(partition_cx);
			MemoryContextReset(part_cx);
		}
		flush_dead(&dead);
		if (!dead.folded && dead.probe == NULL && sift_part_pd_head(rel, e) != InvalidBlockNumber)
			(void) sift_del_bulk(rel, e->part_id, e->key_lo, NULL, 0, true, &f->spec);
		MemoryContextSwitchTo(old);
		MemoryContextReset(partition_cx);
	}
	if (use_probe)
	{
		sift_heap_probe_flush(&probe, apply_probe_dead, &probe_ctx);
		sift_heap_probe_end(&probe);
		MemoryContextDelete(probe_cx);
	}
	if (sparse_tids != NULL)
		pfree(sparse_tids);
	MemoryContextDelete(part_cx);
	MemoryContextDelete(partition_cx);
	sift_mem_release_os(dead_max * sizeof(SiftPendDelRec));
	sift_vm_dirty_free(&vm);
}

void
sift_f2_track_probe_heap(Relation rel, Relation heap)
{
	IndexBulkDeleteResult stats = {0};

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		probe_index_parts(rel, heap, &stats, NULL, NULL, true, false, true);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
}

typedef struct TrackSwap
{
	Oid			origin;
	Oid			copy;
	Oid			trigger;
} TrackSwap;

static List *track_swaps;
static MemoryContext track_swap_cx;

static void
move_trigger_dependency(Oid from, Oid to, Oid trigger)
{
	ObjectAddress idx, trg;

	sift_undepend(RelationRelationId, from, DEPENDENCY_NORMAL, TriggerRelationId, trigger);
	sift_undepend(TriggerRelationId, trigger, DEPENDENCY_AUTO, RelationRelationId, from);
	ObjectAddressSet(idx, RelationRelationId, to);
	ObjectAddressSet(trg, TriggerRelationId, trigger);
	sift_depend(&idx, &trg, DEPENDENCY_NORMAL);
}

/* PostgreSQL exchanges the dependencies of both indexes. Keep each trigger
 * with the format it served during validation, before the seal callback. */
static void
track_swap_xact(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_PRE_COMMIT && TransactionIdIsValid(GetTopTransactionIdIfAny()))
	{
		CommandCounterIncrement();
		foreach_ptr(TrackSwap, swap, track_swaps)
		{
			if (!get_index_isvalid(swap->copy))
				continue;
			if (!get_index_isvalid(swap->origin))
			{
				Relation	copy = index_open(swap->copy, NoLock);

				foreach_ptr(HearTrig, t, sift_col_hear_find(copy, false))
					move_trigger_dependency(swap->copy, swap->origin, t->oid);
				move_trigger_dependency(swap->origin, swap->copy, swap->trigger);
				index_close(copy, NoLock);
			}
			pfree(swap);
			track_swaps = foreach_delete_current(track_swaps, swap);
		}
	}
	if (event == XACT_EVENT_ABORT || track_swaps == NIL)
	{
		UnregisterXactCallback(track_swap_xact, NULL);
		sift_cache_delete_context(track_swap_cx);
		track_swap_cx = NULL;
		track_swaps = NIL;
	}
}

static void
defer_track_swap(Oid origin, Relation copy, Oid trigger)
{
	MemoryContext old;
	TrackSwap  *swap;

	if (track_swap_cx == NULL)
	{
		RegisterXactCallback(track_swap_xact, NULL);
		track_swap_cx = sift_cache_create_context("sift concurrent track swaps");
	}
	old = MemoryContextSwitchTo(track_swap_cx);
	swap = palloc(sizeof(*swap));
	*swap = (TrackSwap) {origin, RelationGetRelid(copy), trigger};
	track_swaps = lappend(track_swaps, swap);
	MemoryContextSwitchTo(old);
}

IndexBulkDeleteResult *
sift_f2_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *callback_state)
{
	Relation	rel = info->index;
	SiftErrCtx	ctx;
	SiftF2Trace tr;
	volatile bool scope_replaced = false;
	bool		custom = info->report_progress && sift_concurrent_validation_start(info->heaprel, rel);

	if (!info->report_progress && !AmAutoVacuumWorkerProcess())
		(void) sift_maint_rel_vacuum_begin(RelationGetRelid(rel), true);

	if (stats == NULL)
		stats = palloc0(sizeof(IndexBulkDeleteResult));
	sift_f2_pace_begin();
	sift_f2_trace_begin(&tr, rel, SIFT_JOB_VACUUM, false);
	sift_errctx_push(&ctx, RelationGetRelid(rel));
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		Oid			origin = info->report_progress ? sift_col_ric_origin(rel) : InvalidOid;
		uint32		witness = 0;
		Oid			own_trigger = InvalidOid;
		bool		seal = false;

		if (info->report_progress && sift_col_track_on(rel))
		{
			bool		can_seal = sift_col_track_deaf(info->heaprel) == NULL;
			uint32		w[2];

			if (OidIsValid(origin) && sift_f2_track_swap_witness(info->heaprel, rel, w) && w[0] == w[1])
			{
				witness = w[0];
				seal = can_seal;
			}
			else
			{
				List	   *own = sift_col_hear_find(rel, true);
				Hear		h[2];

				sift_col_hear_read(RelationGetRelid(info->heaprel), rel, own, h);
				if (h[0].ok && h[1].ok && h[0].witness == h[1].witness)
				{
					own_trigger = ((HearTrig *) linitial(own))->oid;
					witness = h[0].witness;
					seal = can_seal;
				}
				list_free_deep(own);
			}
		}
		sift_stage_flush(rel);

		sift_f2_trace_phase(&tr, "bulkdelete");
		/* CIC and RIC hold ShareUpdateExclusiveLock, so VACUUM cannot mark pages
		 * with untracked deletes all-visible during the build. */
		probe_index_parts(rel, info->heaprel, stats, custom ? NULL : callback, callback_state,
						  info->report_progress && !custom, info->report_progress, false);
		sift_f2_trace_step(1, 0);
		if (info->report_progress)
		{
			SIFT_TEST_GATE(sift_test_build_gate, 20);
			if (sift_f2_scoped(rel))
				scope_replaced = scope_validated(rel);
			log_older_snapshots("validation");
			if (sift_col_track_on(rel))
			{
				if (seal)
				{
					if (OidIsValid(origin))
						sift_col_meta_set_probed(rel, witness, GetTopTransactionId());
					sift_f2_track_defer_seal(rel, witness, OidIsValid(origin));
				}
				if (OidIsValid(origin) && OidIsValid(own_trigger))
					defer_track_swap(origin, rel, own_trigger);
				if (sift_f2_journal_on(rel))
				{
					sift_f2_journal_raise_trim(rel, ReadNextTransactionId());
					if (!seal && OidIsValid(origin))
						sift_f2_track_defer_seal(rel, 0, true);
				}
				if (!seal)
					(void) sift_f2_maint_request(rel, SIFT_MK_TRACK_SEAL, 0, NULL);
			}
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	if (scope_replaced)
	{
		SiftFsmStats fs;

		sift_f2_tail_relocate(rel, sift_f2_store_open(rel), sift_standby_safe_horizon(rel, false), sift_f2_hot_cut(sift_f2_rel(rel)));
		fs = sift_fsm_stats_fast(rel);
		if (sift_fsm_reusable_blocks(rel) >= SIFT_TAIL_SHRINK_MIN_BLOCKS || fs.quarantine_blocks >= SIFT_TAIL_SHRINK_MIN_BLOCKS)
			(void) sift_f2_maint_request(rel, SIFT_MK_TAIL_SHRINK, 0, NULL);
	}
	sift_errctx_pop(&ctx);
	sift_f2_trace_end(&tr);
	if (custom)
		sift_concurrent_validation_arm(info->heaprel, rel);
	if (!info->report_progress)
		SIFT_F2_GATE(SIFT_F2_GATE_VACUUM_BULK_SETTLED);
	return stats;
}

IndexBulkDeleteResult *
sift_f2_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats)
{
	return sift_f2_vacuum_run(info, stats, SIFT_F2_VACUUM_CLEANUP);
}
