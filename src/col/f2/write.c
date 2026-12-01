/*
 * col/f2/write.c - the writes of an index of format major 2 after its build: aminsert stages the row in the transaction (col/l0_stage.h), ambulkdelete finds the TIDs VACUUM says are
 * dead and puts them in the deletion vectors (col/delete.h), amvacuumcleanup compacts the partitions and gives the matured extents back (col/compact.h, core/fsm.h).
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/table.h"
#include "access/transam.h"
#include "access/xact.h"
#include "commands/progress.h"
#include "commands/vacuum.h"
#include "miscadmin.h"
#include "pgstat.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "storage/procarray.h"
#include "utils/backend_status.h"
#include "utils/snapmgr.h"
#include "utils/timestamp.h"
#ifdef SIFT_TESTING
#include "funcapi.h"
#include "utils/builtins.h"
#endif

#include "col/f2/f2.h"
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
#include "col/f2/proj/proj.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/tier/host.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/l0/slab.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/errctx.h"
#include "core/horizon.h"
#include "core/visibility/visibility.h"
#include "core/f2/gate.h"
#include "core/f2/progress.h"
#include "core/memtrack.h"
#include "core/f2/fsm/fsm.h"
#include "core/page_io.h"
#include "col/scope/scope.h"
#include "core/xid_cache.h"

#define F2_TID_BATCH_GRANULES		1024
#define CIC_SNAPSHOT_WARN_MS		5000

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
	TupleDesc	desc;
	Datum		values[7];
	bool		nulls[7] = {false};

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	values[0] = Int64GetDatum((int64) vac_stats.parts_clean_skipped);
	values[1] = Int64GetDatum((int64) vac_stats.parts_sparse_probed);
	values[2] = Int64GetDatum((int64) vac_stats.parts_tid_scanned);
	values[3] = Int64GetDatum((int64) vac_stats.granules_clean_skipped);
	values[4] = Int64GetDatum((int64) vac_stats.granules_tid_scanned);
	values[5] = Int64GetDatum((int64) vac_stats.sparse_hash_probes);
	values[6] = Int64GetDatum((int64) vac_stats.slab_rows_offered);
	if (reset)
		memset(&vac_stats, 0, sizeof(vac_stats));
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, values, nulls)));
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
sift_f2_stage_row(Relation index, const Datum *values, const bool *isnull, ItemPointer heap_tid)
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
	sift_stage_add(index, st, key, sift_f2_tid(heap_tid), GetCurrentTransactionId(), GetCurrentCommandId(true),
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
	sift_f2_stage_row(index, values, isnull, heap_tid);
	return false;
}

SiftManifestRead
sift_f2_settled_manifest(Relation rel, const SiftPartSpec *spec)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	bool		changed = false;

	for (int i = 0; i < mr.n; i++)
	{
		if (mr.entries[i].l0_slab_blk != InvalidBlockNumber)
			changed |= sift_l0_slab_flush(rel, mr.entries[i].part_id, mr.entries[i].key_lo, spec);
		changed |= sift_dv_consolidate(rel, mr.entries[i].part_id, mr.entries[i].key_lo) > 0;
	}
	return changed ? sift_manifest_read_range(rel, NULL, NULL) : mr;
}

static uint16 *
granule_rows(const SiftGranuleDesc *dir, uint32 n)
{
	uint16	   *rows = palloc(Max(n, 1) * sizeof(uint16));

	for (uint32 g = 0; g < n; g++)
		rows[g] = dir[g].nrows;
	return rows;
}

typedef struct ProbeSlotInfo
{
	SiftPartitionEntry entry;
	uint64	   *part_gens;
	int			nparts;
} ProbeSlotInfo;

typedef struct ProbeApplyCtx
{
	Relation	rel;
	const SiftPartSpec *spec;
	IndexBulkDeleteResult *stats;
	ProbeSlotInfo *slots;
	int			nslots;
	int			cap;
} ProbeApplyCtx;

static inline bool
probe_hit_less(const SiftProbeDeadHit *a, const SiftProbeDeadHit *b)
{
	if (a->part_slot != b->part_slot)
		return a->part_slot < b->part_slot;
	if (a->p_idx != b->p_idx)
		return a->p_idx < b->p_idx;
	if (a->gran_row != b->gran_row)
		return a->gran_row < b->gran_row;
	return a->rec.tid < b->rec.tid;
}

SIFT_DEFINE_SORT(sort_probe_hits, SiftProbeDeadHit, probe_hit_less)

static void
apply_probe_part(Relation rel, uint64 part_id, const SiftPartDesc *d, const SiftProbeDeadHit *hits, int nhits,
				 MemoryContext scratch, uint64 *dv_gen, SiftPartDesc *updated, int *nupdated,
				 SiftExtent *rel_ext, int *nrel, IndexBulkDeleteResult *stats)
{
	MemoryContext old = MemoryContextSwitchTo(scratch);
	SiftPart   *part = sift_part_open_desc(rel, d, (uint32) part_id);
	SiftGranuleDesc *dir = sift_part_granule_dir(rel, part);
	uint16	   *grows = granule_rows(dir, part->hdr.ngranules);
	SiftDvImage *img = NULL;
	bool		unaborted = false;
	SiftDvMark *marks = palloc((Size) nhits * sizeof(SiftDvMark));
	int			nmarks = 0;

	if (d->dv_blk != InvalidBlockNumber)
		img = sift_dv_image_read(rel, d, grows, &unaborted);
	for (int i = 0; i < nhits; i++)
	{
		uint32		g = hits[i].gran_row >> SIFT_PROBE_ROW_BITS;
		uint16		r = (uint16) (hits[i].gran_row & SIFT_PROBE_ROW_MASK);

		if (i > 0 && hits[i].gran_row == hits[i - 1].gran_row)
			continue;
		if (g >= part->hdr.ngranules || r >= dir[g].nrows)
			continue;
		if (img != NULL && sift_dv_image_dead(img, g, r))
			continue;
		marks[nmarks++] = (SiftDvMark) {.granule = g,.row = r,.xmax = hits[i].rec.xmax,.cmax = hits[i].rec.cmax};
	}
	if (nmarks > 0)
	{
		if (!unaborted && sift_dvd_part_takes(d) && img != NULL && sift_dv_append_delta(rel, d, img, marks, nmarks))
		{
			const uint32 flags = SIFT_PART_FLAG_DV_TAIL_KNOWN | SIFT_PART_FLAG_HAS_DELTA_TAIL;

			if ((d->flags & flags) != flags)
			{
				updated[*nupdated] = *d;
				updated[(*nupdated)++].flags |= flags;
			}
		}
		else
		{
			SiftDvStream stream;
			SiftPartDesc *out = &updated[(*nupdated)++];

			if (*dv_gen == 0)
				*dv_gen = sift_manifest_new_gen(rel, 1);
			stream.dv_gen = (*dv_gen)++;
			stream.bytes = sift_dv_image_merge(img, marks, nmarks, d->part_gen, stream.dv_gen, part->hdr.ngranules, grows, &stream.len);
			*out = *d;
			sift_dv_write_streams(rel, (uint32) part_id, &stream, &out, 1);
			pfree(stream.bytes);
			if (d->dv_blk != InvalidBlockNumber)
				rel_ext[(*nrel)++] = (SiftExtent) {d->dv_blk, d->dv_nblocks};
		}
		stats->tuples_removed += nmarks;
		stats->num_index_tuples -= nmarks;
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(scratch);
}

static void
apply_probe_dead(void *arg, const SiftProbeDeadHit *hits_in, int nhits)
{
	ProbeApplyCtx *ctx = arg;
	Relation	rel = ctx->rel;
	/* check-memory: allow bounded by maint_mem / 8 */
	SiftProbeDeadHit *hits = palloc((Size) nhits * sizeof(SiftProbeDeadHit));
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift probe apply");

	memcpy(hits, hits_in, (Size) nhits * sizeof(SiftProbeDeadHit));
	sort_probe_hits(hits, (size_t) nhits);
	for (int s0 = 0, s1; s0 < nhits; s0 = s1)
	{
		uint16		pslot = hits[s0].part_slot;
		const ProbeSlotInfo *slot;
		uint64		part_id;
		const uint8 *key_lo;
		SiftPartitionEntry entry;
		SiftPartDesc *parts;
		int			np;
		SiftPartGenIndex by_gen;
		SiftPartDesc *updated;
		SiftExtent *rel_ext;
		int			nupdated = 0,
					nrel = 0,
					ndirect = 0,
					nfallback = 0;
		SiftPendDelRec *fallback = NULL;
		uint64		dv_gen = 0;

		for (s1 = s0 + 1; s1 < nhits && hits[s1].part_slot == pslot; s1++)
			;
		SIFT_INVARIANT(pslot < ctx->nslots, "sift: probe part_slot %u out of range %d", pslot, ctx->nslots);
		slot = &ctx->slots[pslot];
		part_id = slot->entry.part_id;
		key_lo = slot->entry.key_lo;
		for (int k = s0; k < s1; k++)
		{
			if (hits[k].p_idx < (uint16) slot->nparts && hits[k].gran_row != SIFT_PROBE_NO_LOC)
				ndirect++;
			else
				nfallback++;
		}
		if (nfallback > 0)
			/* check-memory: allow bounded by maint_mem / 8 */
			fallback = palloc((Size) nfallback * sizeof(SiftPendDelRec));
		nfallback = 0;
		if (ndirect > 0)
		{
			int			ngroups = 0;

			for (int k = s0; k < s1; k++)
				if (k == s0 || hits[k].p_idx != hits[k - 1].p_idx)
					ngroups++;
			sift_manifest_lock_part(rel, &part_id, &key_lo, &entry);
			parts = sift_manifest_read_parts(rel, &entry, &np);
			sift_part_gen_idx_init(&by_gen, parts, np);
			updated = palloc((Size) ngroups * sizeof(SiftPartDesc));
			rel_ext = palloc((Size) ngroups * sizeof(SiftExtent));
			dv_gen = sift_manifest_new_gen(rel, (uint32) ngroups);
			for (int p0 = s0, p1; p0 < s1; p0 = p1)
			{
				uint16		p_idx = hits[p0].p_idx;
				const SiftPartDesc *d = NULL;

				for (p1 = p0 + 1; p1 < s1 && hits[p1].p_idx == p_idx; p1++)
					;
				if (p_idx < (uint16) slot->nparts)
					d = sift_part_gen_idx_find(&by_gen, slot->part_gens[p_idx]);
				if (d == NULL || hits[p0].gran_row == SIFT_PROBE_NO_LOC)
				{
					for (int k = p0; k < p1; k++)
						fallback[nfallback++] = hits[k].rec;
					continue;
				}
				{
					int			m = p0;

					while (m < p1 && hits[m].gran_row != SIFT_PROBE_NO_LOC)
						m++;
					if (m > p0)
						apply_probe_part(rel, part_id, d, hits + p0, m - p0, scratch, &dv_gen,
										 updated, &nupdated, rel_ext, &nrel, ctx->stats);
					for (int k = m; k < p1; k++)
						fallback[nfallback++] = hits[k].rec;
				}
			}
			if (nupdated > 0 || nrel > 0)
			{
				SiftManifestEdit e = {.part_id = part_id,.key_lo = key_lo,.update_parts = updated,.nupdate = nupdated,.release = rel_ext,.nrelease = nrel};

				sift_manifest_commit(rel, &e);
			}
			UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
			sift_part_gen_idx_free(&by_gen);
			pfree(parts);
			pfree(updated);
			pfree(rel_ext);
		}
		else
		{
			for (int k = s0; k < s1; k++)
				fallback[nfallback++] = hits[k].rec;
		}
		if (nfallback > 0)
		{
			int			resolved = sift_del_bulk(rel, part_id, key_lo, fallback, nfallback, false, ctx->spec);

			ctx->stats->tuples_removed += resolved;
			ctx->stats->num_index_tuples -= resolved;
		}
		if (fallback != NULL)
			pfree(fallback);
	}
	MemoryContextDelete(scratch);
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
	SiftHeapProbe *probe;		/* the validation of a concurrent build: the rows the heap has no live version for are dead too, whatever the callback says */
	ProbeApplyCtx *probe_ctx;
	uint16		part_slot;
	uint64	   *scanned;
	const uint64 *sparse_tids;
	int			sparse_ntids;
	bool		use_sparse;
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
	const SiftDv *dv;
	uint64		gen;
	uint64		live;
	uint16		part_slot;
	uint16		p_idx;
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
	const SiftDvGran *dg = offer->dv != NULL ? sift_dv_granule(offer->dv, g) : NULL;
	const int	live = nrows - (dg != NULL ? dg->ndead : 0);
	const bool	can_loc = offer->probe_part && offer->p_idx < PG_UINT16_MAX && g < SIFT_PROBE_GRAN_CAP;

	CHECK_FOR_INTERRUPTS();
	if (dg == NULL && dead->rm == NULL)
	{
		for (int r = 0; r < nrows; r++)
		{
			ItemPointerData ip;
			uint64		tid = tids[r];

			sift_f2_tid_set(&ip, tid);
			if (offer->callback(&ip, offer->state))
				record_dead(dead, (SiftPendDelRec) {.tid = tid,.xmax = InvalidTransactionId});
			else if (offer->probe_part)
				sift_heap_probe_add(dead->probe, tid, offer->part_slot, offer->p_idx,
									can_loc ? ((g << SIFT_PROBE_ROW_BITS) | ((uint32) r & SIFT_PROBE_ROW_MASK)) : SIFT_PROBE_NO_LOC,
									apply_probe_dead, dead->probe_ctx);
		}
	}
	else
	{
		SiftDvCursor dc;
		SiftCdRemapCursor moves;

		sift_dv_cursor_init(&dc, dg);
		sift_cd_remap_cursor_init(&moves, dead->rm, offer->gen, g);
		for (int r = 0; r < nrows; r++)
		{
			uint64		tid;
			ItemPointerData ip;

			if (sift_dv_cursor_find(&dc, (uint16) r) != NULL)
				continue;
			tid = offered_tid(&moves, r, tids[r]);
			sift_f2_tid_set(&ip, tid);
			if (offer->callback(&ip, offer->state))
				record_dead(dead, (SiftPendDelRec) {.tid = tid,.xmax = InvalidTransactionId});
			else if (offer->probe_part)
				sift_heap_probe_add(dead->probe, tid, offer->part_slot, offer->p_idx,
									can_loc ? ((g << SIFT_PROBE_ROW_BITS) | ((uint32) r & SIFT_PROBE_ROW_MASK)) : SIFT_PROBE_NO_LOC,
									apply_probe_dead, dead->probe_ctx);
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
offer_part(Relation rel, const SiftPartitionEntry *e, const SiftPartDesc *d, uint16 p_idx,
		   IndexBulkDeleteCallback cb, void *state, DeadList *dead, uint32 batch_granules)
{
	SiftPart   *part;
	SiftGranuleDesc *dir;
	const SiftTidIndexEntry *tix;
	uint64		len;
	int			c0 = 0,
				c1 = 0;
	const bool	probe_part = dead->probe != NULL && d->level > 0 &&
		((d->flags & SIFT_PART_FLAG_BUILT) != 0 || d->level >= SIFT_MAX_PART_LEVEL);
	SiftIoMode	visit_mode = dead->probe != NULL ? SIFT_IOS_FULL_SEQ : SIFT_IOS_MAINT_SEQ;
	PartOffer	offer = {
		.callback = cb,
		.state = state,
		.dead = dead,
		.gen = d->part_gen,
		.part_slot = dead->part_slot,
		.p_idx = p_idx,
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
	offer.dv = d->dv_blk != InvalidBlockNumber ? sift_dv_read(rel, d, (uint32) e->part_id, granule_rows(dir, part->hdr.ngranules)) : NULL;
	if (dead->use_sparse && part->remote == NULL && d->tid_max != 0 && sift_part_section(part, SEC_TID_HASH) != NULL)
	{
#ifdef SIFT_TESTING
		uint64	   *probes = &vac_stats.sparse_hash_probes;

		vac_stats.parts_sparse_probed++;
#else
		uint64	   *probes = NULL;
#endif
		sift_vac_sparse_probe_hash(rel, part, d, dir, offer.dv, dead->rm, dead->sparse_tids + c0, c1 - c0, record_dead, dead, probes);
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
			const SiftDvGran *dg = offer.dv != NULL ? sift_dv_granule(offer.dv, g0) : NULL;

			offer.live += dir[g0].nrows - (dg != NULL ? dg->ndead : 0);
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
offer_slab(Relation rel, const SiftPartitionEntry *e, const SiftPartSpec *spec, IndexBulkDeleteCallback cb, void *state, DeadList *dead)
{
	SiftRowBuf *rb;
	uint64		live;

	if (sift_l0_slab_is_href(rel, e->part_id, e->l0_slab_blk))
	{
		uint32		n;
		SiftL0HeapRef *refs = sift_l0_href_refs(rel, e->part_id, e->l0_slab_blk, &n);

		for (uint32 i = 0; i < n; i++)
		{
			ItemPointerData ip = refs[i].ctid;
			uint64		tid = sift_f2_tid(&ip);

			if (cb(&ip, state))
				record_dead(dead, (SiftPendDelRec) {.tid = tid,.xmax = InvalidTransactionId});
		}
		pfree(refs);
#ifdef SIFT_TESTING
		vac_stats.slab_rows_offered += n;
#endif
		return n;
	}
	rb = sift_rowbuf_new(spec);
	sift_l0_slab_read(rel, e->part_id, e->l0_slab_blk, rb, spec, NULL, NULL, NULL);
	for (int r = 0; r < rb->n; r++)
	{
		ItemPointerData ip;

		sift_f2_tid_set(&ip, rb->tid[r]);
		if (cb(&ip, state))
			record_dead(dead, (SiftPendDelRec) {.tid = rb->tid[r],.xmax = InvalidTransactionId});
	}
	live = rb->n;
#ifdef SIFT_TESTING
	vac_stats.slab_rows_offered += live;
#endif
	sift_rowbuf_free(rb);
	return live;
}

/* Emit a proactive WARNING if any backend holds an older snapshot long enough to stall WaitForOlderSnapshots. */
static void
warn_older_snapshots(const char *phase)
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
		int			pid = 0;
		TimestampTz xact_start = 0;
		char		app[NAMEDATALEN];

		app[0] = '\0';
		if (vxids[i].procNumber != INVALID_PROC_NUMBER && MyBEEntry != NULL)
		{
			const PgBackendStatus *s = &MyBEEntry[vxids[i].procNumber - MyProcNumber];
			int			before,
						after;

			do
			{
				pgstat_begin_read_activity(s, before);
				pid = s->st_procpid;
				xact_start = s->st_xact_start_timestamp;
				if (s->st_appname != NULL)
					strlcpy(app, s->st_appname, sizeof(app));
				pgstat_end_read_activity(s, after);
				CHECK_FOR_INTERRUPTS();
			} while (!pgstat_read_activity_complete(before, after));
		}
		if (pid > 0 && xact_start != 0 && TimestampDifferenceExceeds(xact_start, now, CIC_SNAPSHOT_WARN_MS))
		{
			long		age_s = (long) ((now - xact_start) / USECS_PER_SEC);

			ereport(WARNING, (errmsg("CIC %s WaitForOlderSnapshots may block on PID %d (vxid %d/%u, app=%s, age=%lds)",
									 phase, pid, vxids[i].procNumber, vxids[i].localTransactionId,
									 app[0] ? app : "-", age_s)));
		}
	}
	pfree(vxids);
}

/* The validation pass of a concurrent build (the only caller of ambulkdelete that asks for progress reports): the journals of the relations of the pairs are filled, and the summaries are built over the parts of the first pass, after the rows the heap ended since are deleted from them */
static void
scope_validated(Relation rel)
{
	Relation	heap = table_open(rel->rd_index->indrelid, AccessShareLock);

	warn_older_snapshots("scope journal validation");
	sift_scope_journals_validate();
	SIFT_F2_GATE(SIFT_COL_GATE_FILL);
	sift_f2_progress_scopes(heap, rel);
	sift_f2_scope_build(heap, rel);
	sift_f2_progress_scopes_done(heap, rel);
	table_close(heap, NoLock);
}

IndexBulkDeleteResult *
sift_f2_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteCallback callback, void *callback_state)
{
	Relation	rel = info->index;
	SiftF2Rel  *f = sift_f2_rel(rel);
	SiftManifestRead mr;
	SiftErrCtx	ctx;
	SiftF2Trace tr;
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
	ProbeApplyCtx probe_ctx = {.rel = rel,.spec = &f->spec};

	if (stats == NULL)
		stats = palloc0(sizeof(IndexBulkDeleteResult));
	probe_ctx.stats = stats;
	sift_f2_trace_begin(&tr, rel, SIFT_JOB_VACUUM, false);
	sift_errctx_push(&ctx, RelationGetRelid(rel));
	sift_horizon_vacuum_read_begin(rel);
	sift_stage_flush(rel);
	sift_f2_trace_phase(&tr, "bulkdelete");
	if (info->report_progress)
	{
		pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, 0);
		sift_heap_probe_begin(&probe, info->heaprel);
		probe_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 bulkdelete probe");
	}
	mr = sift_manifest_read_range(rel, NULL, NULL);
	if (info->report_progress && mr.n > 0)
	{
		MemoryContext p_old = MemoryContextSwitchTo(probe_cx);

		probe_ctx.cap = Min(mr.n, (int) PG_UINT16_MAX);
		/* check-memory: allow bounded by Min(mr.n, PG_UINT16_MAX) partitions per batch */
		probe_ctx.slots = palloc((Size) probe_ctx.cap * sizeof(ProbeSlotInfo));
		MemoryContextSwitchTo(p_old);
	}
	sift_vm_dirty_build(&vm, info->heaprel, info->report_progress);
	if (!info->report_progress)
		use_sparse = sift_vac_sparse_collect(&vm, callback, callback_state, &sparse_tids, &sparse_ntids);
	for (int i = 0; i < mr.n; i++)
	{
		const SiftPartitionEntry *e = &mr.entries[i];
		MemoryContext old = MemoryContextSwitchTo(partition_cx);
		SiftPartDesc *parts;
		SiftCdRemapMap *rm = sift_cdi_remap_load(rel, e);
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
			.probe = info->report_progress ? &probe : NULL,
			.probe_ctx = info->report_progress ? &probe_ctx : NULL,
			.scanned = info->report_progress ? &scanned : NULL,
			.sparse_tids = sparse_tids,
			.sparse_ntids = sparse_ntids,
			.use_sparse = use_sparse,
		};

		sift_vacuum_delay_point();
		if (e->l0_slab_blk != InvalidBlockNumber)
		{
			uint64		n = offer_slab(rel, e, &f->spec, callback, callback_state, &dead);

			stats->num_index_tuples += n;
			validation_progress(&dead, n);
		}
		parts = sift_manifest_read_parts(rel, e, &np);
		if (info->report_progress)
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
				probe_ctx.slots = palloc((Size) probe_ctx.cap * sizeof(ProbeSlotInfo));
				probe_ctx.nslots = 0;
				MemoryContextSwitchTo(partition_cx);
			}
			p_old = MemoryContextSwitchTo(probe_cx);
			part_slot = (uint16) probe_ctx.nslots++;
			probe_ctx.slots[part_slot] = (ProbeSlotInfo) {.entry = *e,.nparts = np};
			if (np > 0)
			{
				/* check-memory: allow bounded by parts of one partition */
				probe_ctx.slots[part_slot].part_gens = palloc((Size) np * sizeof(uint64));
				for (int p = 0; p < np; p++)
					probe_ctx.slots[part_slot].part_gens[p] = parts[p].part_gen;
			}
			MemoryContextSwitchTo(p_old);
			dead.part_slot = part_slot;
		}
		for (int p = 0; p < np; p++)
		{
			sift_vacuum_delay_point();
			MemoryContextSwitchTo(part_cx);
			stats->num_index_tuples += offer_part(rel, e, &parts[p],
												  p < PG_UINT16_MAX ? (uint16) p : PG_UINT16_MAX,
												  callback, callback_state, &dead, batch_granules);
			MemoryContextSwitchTo(partition_cx);
			MemoryContextReset(part_cx);
		}
		flush_dead(&dead);
		if (!dead.folded && dead.probe == NULL && e->pend_del_blk != InvalidBlockNumber)
			(void) sift_del_bulk(rel, e->part_id, e->key_lo, NULL, 0, true, &f->spec);
		MemoryContextSwitchTo(old);
		MemoryContextReset(partition_cx);
		sift_f2_trace_step(1, 0);
	}
	if (info->report_progress)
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
	if (info->report_progress)
	{
		SIFT_TEST_GATE(sift_test_build_gate, 20);
		if (sift_f2_scoped(rel))
			scope_validated(rel);
		warn_older_snapshots("validation");
	}
	sift_horizon_vacuum_read_end(rel);
	sift_errctx_pop(&ctx);
	sift_f2_trace_end(&tr);
	return stats;
}

IndexBulkDeleteResult *
sift_f2_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats)
{
	return sift_f2_vacuum_run(info, stats, SIFT_F2_VACUUM_CLEANUP);
}
