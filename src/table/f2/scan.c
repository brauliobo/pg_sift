#include "postgres.h"
#include "core/bounds.h"

#include "access/htup_details.h"
#include "access/tsmapi.h"
#include "access/xact.h"
#include "catalog/pg_type.h"
#include "executor/executor.h"
#include "nodes/execnodes.h"
#include "optimizer/cost.h"
#include "pgstat.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "storage/procarray.h"
#include "storage/read_stream.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/timestamp.h"

#include "col/f2/slab_view.h"
#include "col/f2/store/schema.h"
#include "col/f2/tier/prefetch.h"
#include "core/cmp.h"
#include "core/dispatch.h"
#include "core/shm/dsmreg.h"
#include "core/maint/pacer.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/gcache.h"
#include "table/f2/scan_int.h"
#include "table/f2/scan_prune.h"
#include "table/f2/slot.h"
#include "table/f2/tbl.h"
#include "core/memtrack.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/source.h"
#include "table/f2/scan_window.h"

#ifdef SIFT_TESTING
SiftScanWork sift_last_scan_work;
#endif

typedef struct ParImage
{
	Oid			relid;
	SubTransactionId subid;
	const SiftPlanSnapshot *view;
	MemoryContext cx;
	Size		bytes;
} ParImage;

static List *par_images = NIL;
static bool par_hooked;

static void par_xact_end(XactEvent ev pg_attribute_unused(), void *a pg_attribute_unused()) { par_images = NIL; }

static void
par_subxact_end(SubXactEvent ev, SubTransactionId sub, SubTransactionId parent, void *a pg_attribute_unused())
{
	foreach_ptr(ParImage, im, par_images)
		if (im->subid == sub && ev == SUBXACT_EVENT_COMMIT_SUB) im->subid = parent;
		else if (im->subid == sub && ev == SUBXACT_EVENT_ABORT_SUB) { par_images = foreach_delete_current(par_images, im); MemoryContextDelete(im->cx); }
}

Size
sift_tbl_f2_parallelscan_estimate(Relation rel)
{
	MemoryContext cx = sift_mem_allocset_exact_create(TopTransactionContext, "sift table parallel scan units"), old;
	ParImage   *im;
	SiftF2Store *store;

	sift_stage_flush_with_deletes(rel);
	old = MemoryContextSwitchTo(cx);
	store = sift_f2_store_open(rel);
	im = palloc0(sizeof(*im));
	im->relid = RelationGetRelid(rel);
	im->subid = GetCurrentSubTransactionId();
	im->cx = cx;
	im->bytes = offsetof(SiftTblF2Parallel, frozen);
	if (sift_scan_freeze_required(rel, store))
	{
		im->view = sift_f2_parallel_view(rel, store, cx);
		for (int i = 0; i < im->view->npartitions; i++)
		{
			im->bytes = add_size(im->bytes, mul_size(im->view->partlists[i].nparts, sizeof(ScanPartRef)));
			im->bytes = add_size(im->bytes, mul_size(im->view->tails[i].ncd_entries, sizeof(SiftColDeltaDirEntry)));
		}
	}
	MemoryContextSwitchTo(TopTransactionContext);
	sift_xact_touch();
	if (!par_hooked) { sift_xact_callback(par_xact_end, NULL); sift_subxact_callback(par_subxact_end, NULL); par_hooked = true; }
	par_images = lappend(par_images, im);
	MemoryContextSwitchTo(old);
	return im->bytes;
}

Size
sift_tbl_f2_parallelscan_initialize(Relation rel, ParallelTableScanDesc pscan)
{
	SiftTblF2Parallel *par = (SiftTblF2Parallel *) pscan;
	ParImage   *im = NULL;
	ListCell   *lc;
	Size		len;

	foreach(lc, par_images)
		if (((ParImage *) lfirst(lc))->relid == RelationGetRelid(rel)) { im = lfirst(lc); par_images = foreach_delete_current(par_images, lc); break; }
	SIFT_INVARIANT(im != NULL, "sift_table: parallel scan was not sized");
	sift_set_phs_rel(pscan, rel);
	par->base.phs_syncscan = false;
	LWLockInitialize(&par->lock, sift_tranche_shared("sift table scan"));
	par->nfrozen = 0;
	par->work = (SiftScanWork) {0};
	if (im->view != NULL)
		sift_scan_freeze_parts(par, im->view, im->bytes);
	else
	{
		SIFT_INVARIANT(sift_struct_epoch_hold(rel, CurrentMemoryContext), "parallel scan lost its structural reader");
		par->root = sift_tbl_f2_read_root(rel);
	}
	sift_tbl_f2_parallelscan_reinitialize(rel, pscan);
	len = im->bytes;
	MemoryContextDelete(im->cx);
	return len;
}

typedef struct ValidatePart { const SiftPartDesc *desc; int partition; } ValidatePart;
typedef struct ValidateParts
{
	uint64		count, begin, end, next;
	ValidatePart parts[FLEXIBLE_ARRAY_MEMBER];
} ValidateParts;

typedef struct SiftTblF2Scan
{
	TableScanDescData base;
	const SiftTableFormatOps *ops;
	SiftF2Store *store;
	MemoryContext cx;
	MemoryContext rowcx;
	MemoryContext slabs;

	SiftScanWork work;
	bool		parallel_read;
	ScanWindow *window;
	UnitCursor *cursor;
	ScanRoot	root;
	const SiftPlanSnapshot *view;
	int			unit;
	int64		total;
	bool		counted;
	ValidateParts *validate_parts;
	SiftTblF2Parallel *par;

	int64		span_lo;
	int64		span_hi;
	int64		G;
	int			r;
	bool		started;
	bool		loaded;

	SiftF2GranuleBuf *gb;
	uint64		pin_part_id;
	bool		saw_col_delta;	/* a part of a partition with column deltas was read */
	SiftF2PartPin *pin;			/* the part of gb, kept from one of its granules to the next: opening it again asks the delete vector of the part for its length */
	SiftTierPrefetch *remote_pf; uint32 pf_next_g; bool pf_cb_armed;
	uint64		sel[SIFT_DV_MASK_WORDS];
	SiftTblVis	vis;
	SiftColDeltaScan *delta;
	SiftPendDelIndex *pdel;
	uint64		pdel_part;
	bool		pdel_valid;
	Snapshot	alive_snap;		/* set: the rows of gb this snapshot sees are in alive (sift_tbl_f2_scan_row_alive), by alive_vis and the pending deletes of alive_pdel */
	SiftTblVis	alive_vis;
	SiftPendDelIndex *alive_pdel;
	uint64		alive[SIFT_DV_MASK_WORDS];

	bool		has_range;
	uint64		mintid;
	uint64		maxtid;
	const SiftTblF2Prune *prune;	/* the predicates whose zones leave a granule out, NULL: every granule is read */

	SiftTblF2Page *page;

	uint64		an_next;		/* ANALYZE: the next granule of the block of the sample, and the end of them */
	uint64		an_end;
	uint16		deleted;		/* the rows of the granule made current whose insert and delete the snapshot both sees: the dead rows ANALYZE counts */

	bool		fg_sampled;		/* the pacer of the maintenance workers times this scan: it ends with the scan */
	TimestampTz fg_t0;
} SiftTblF2Scan;

StaticAssertDecl(offsetof(SiftTblF2Scan, ops) == offsetof(SiftTblScanHeader, ops), "a scan starts with SiftTblScanHeader");

static void
capture_root(SiftTblF2Scan *s)
{
	Relation rel = s->base.rs_rd;

	if (sift_struct_epoch_hold(rel, s->cx))
		s->root = sift_tbl_f2_read_root(rel);
	else
	{
		s->view = sift_col_delta_scan_set_view(s->delta, sift_f2_view(rel, s->store, s->cx));
		s->root = (ScanRoot) {InvalidBlockNumber, 0, s->view->manifest_version};
	}
}

static bool
next_source(SiftTblF2Scan *s, UnitCursor *c, ScanPartRef *part)
{
	sift_phase_visit(sift_resource_id(table_scan_schedule, next_source_visits, count));
	Relation rel = s->base.rs_rd;
	SiftScanWork *work = s->par ? &s->par->work : &s->work;

	while (c->open || sift_scan_next_partition(rel, s->root, c, work))
	{
		SiftPartitionEntry *e = &c->entries[c->next[0] - 1];

		if (c->index == c->page.n)
		{
			uint64 before = c->source.reads;
			bool more = sift_source_next(rel, e, &c->source, &c->page);

			work->source_pages += c->source.reads - before;
			work->peak = Max(work->peak, c->source.peak);
			c->index = 0;
			if (!more)
			{
				c->open = false;
				c->page.n = 0;
				if (c->tail.l0_head == InvalidBlockNumber || sift_tbl_f2_prune_slab(s->prune, &c->tail))
					continue;
				SiftPartDesc desc;

				if (s->slabs == NULL)
					s->slabs = sift_mem_allocset_create(s->cx, "sift scan slab rows");
				if (!sift_f2_slab_desc_read(rel, s->store, e, c->tail.l0_head, &desc, s->slabs))
					continue;
				*part = (ScanPartRef) {*e, desc, c->tail, s->root.version};
				return true;
			}
		}
		*part = (ScanPartRef) {*e, c->page.parts[c->index++], c->tail, s->root.version};
		return true;
	}
	return false;
}

static bool
cursor_take(SiftTblF2Scan *s, UnitCursor *c, ScanPartRef *part)
{
	const SiftPlanSnapshot *v = s->view;
	ValidateParts *valid = s->validate_parts;
	const SiftPartDesc *d;
	int p;

	if (v == NULL)
	{
		if (s->root.block != InvalidBlockNumber)
			return next_source(s, c, part);
		if (c->frozen == s->par->nfrozen)
			return false;
		*part = s->par->frozen[c->frozen++];
		return true;
	}
	if (valid != NULL)
	{
		if (valid->next == valid->end)
			return false;
		const ValidatePart *vp = &valid->parts[valid->next++];

		p = vp->partition;
		d = vp->desc;
	}
	else
	{
		while (c->frozen < v->npartitions && c->index == v->partlists[c->frozen].nparts)
		{
			c->frozen++;
			c->index = 0;
		}
		if (c->frozen == v->npartitions)
			return false;
		p = c->frozen;
		d = &v->partlists[p].parts[c->index++];
	}
	*part = (ScanPartRef) {v->partitions[p], *d, v->tails[p], v->manifest_version};
	return true;
}

static bool
list_units(SiftTblF2Scan *s, UnitCursor *c, ScanWindow *w, int64 base)
{
	sift_phase_visit(sift_resource_id(table_scan_schedule, list_units_visits, count));
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	ScanPartRef part;
	SiftScanWork *work = s->par ? &s->par->work : &s->work;

	if (c->granule || c->span)
		part = w->parts[w->nparts - 1];
	else if (s->slabs != NULL)
		MemoryContextReset(s->slabs);
	w->nparts = w->n = 0;
	w->prefix[0] = base;
	while (!c->done && w->nparts < lengthof(w->parts) && w->n < lengthof(w->units))
	{
		SiftF2Spans spans;
		int n;

		CHECK_FOR_INTERRUPTS();
		if (!c->granule && !c->span && !cursor_take(s, c, &part))
		{
			c->done = true;
			break;
		}
		if ((s->has_range && sift_part_tid_excludes(&part.desc, s->mintid, s->maxtid)) ||
			sift_tbl_f2_prune_part(s->prune, part.tail.has_col_delta, &part.desc))
		{
			work->skipped++;
			continue;
		}
		n = sift_tbl_f2_prune_spans(s->prune, s->base.rs_rd, s->store, &part.entry, part.tail.has_col_delta, &part.desc, &spans);
		if (n > 0)
			w->parts[w->nparts++] = part;
		while (c->span < n && w->n < lengthof(w->units))
		{
			uint32 first = Max(c->granule, spans.items[c->span][0]);
			uint32 end = spans.items[c->span][1];
			uint32 len = Min(end - first, SIFT_TBL_SCAN_UNIT_GRANULES);

			w->units[w->n] = (ScanUnit) {w->nparts - 1, first, len};
			w->prefix[w->n + 1] = w->prefix[w->n] + len;
			w->n++;
			c->granule = first + len;
			if (c->granule == end)
			{
				c->span++;
				c->granule = 0;
			}
		}
		if (c->span == n)
			c->span = 0;
		sift_f2_spans_release(&spans);
	}
	MemoryContextSwitchTo(old);
	work->windows += w->n != 0;
	work->parts = Max(work->parts, w->nparts);
	work->units = Max(work->units, w->n);
	return w->n != 0;
}

static void
scan_units_restart(SiftTblF2Scan *s)
{
	sift_source_close(&s->cursor->source);
	memset(s->cursor, 0, sizeof(*s->cursor));
	s->span_lo = s->span_hi = 0;
	if (s->validate_parts)
		s->validate_parts->next = s->validate_parts->begin;
}

static bool
seek_window(SiftTblF2Scan *s, int64 g)
{
	sift_phase_visit(sift_resource_id(table_scan_schedule, seek_window_visits, count));
	if (g < s->span_lo)
	{
		s->work.rewinds++;
		scan_units_restart(s);
	}
	while (g >= s->span_hi)
	{
		if (!list_units(s, s->cursor, s->window, s->span_hi))
		{
			s->span_lo = s->span_hi;
			return false;
		}
		s->span_lo = s->span_hi;
		s->span_hi = s->window->prefix[s->window->n];
	}
	return true;
}

static void
scan_complete_units(SiftTblF2Scan *s)
{
	if (!s->counted)
	{
		(void) seek_window(s, PG_INT64_MAX);
		s->total = s->span_hi;
		s->counted = true;
		scan_units_restart(s);
	}
}

TableScanDesc
sift_tbl_f2_scan_begin(Relation rel, Snapshot snapshot, int nkeys, struct ScanKeyData *key, ParallelTableScanDesc pscan, uint32 flags)
{
	sift_phase_visit(sift_resource_id(table_scan_schedule, tbl_f2_scan_begin_visits, count));
	SiftTblF2Scan *s = palloc0(sizeof(SiftTblF2Scan));
	bool		by_ordinal = (flags & (SO_TYPE_SEQSCAN | SO_TYPE_TIDRANGESCAN | SO_TYPE_ANALYZE)) != 0;

	SIFT_INVARIANT(nkeys == 0, "sift_table: a scan with keys");
	if ((flags & SO_TYPE_ANALYZE) != 0)
		snapshot = GetActiveSnapshot();
	RelationIncrementReferenceCount(rel);
	if ((flags & SO_TYPE_SEQSCAN) != 0)
		pgstat_count_heap_scan(rel);
	s->base.rs_rd = rel;
	s->base.rs_snapshot = snapshot;
	s->base.rs_nkeys = nkeys;
	s->base.rs_key = key;
	s->base.rs_flags = flags;
	s->base.rs_parallel = pscan;
	s->ops = &sift_tbl_v2_ops;
	s->store = sift_f2_store_open(rel);
	/* MEM[MEM-TBL-10]: query-scoped f2 scan ctx (256 KB max) + rowcx (1 KB small; reset/row) */
	s->cx = sift_mem_allocset_exact_create(CurrentMemoryContext, "sift f2 scan");
	s->rowcx = AllocSetContextCreate(s->cx, "sift f2 scan row", ALLOCSET_SMALL_SIZES);
	s->pdel_part = 0;
	sift_stage_flush(rel);
	sift_tbl_f2_vis_begin(&s->vis, rel, snapshot);
	s->delta = sift_col_delta_scan_begin(rel, &s->vis, s->cx, false);
	sift_tbl_f2_predicate_scan(rel, snapshot);
	s->fg_sampled = (flags & SO_TYPE_ANALYZE) == 0 && sift_pacer_fg_sample_begin(&s->fg_t0);
	if (by_ordinal || pscan != NULL)
		s->window = MemoryContextAllocZero(s->cx, sizeof(ScanWindow));
	if (pscan != NULL)
	{
		s->par = (SiftTblF2Parallel *) pscan;
		s->root = s->par->root;
	}
	else if (by_ordinal)
	{
		s->cursor = MemoryContextAllocZero(s->cx, sizeof(UnitCursor));
		capture_root(s);
	}
	return &s->base;
}

void
sift_tbl_f2_scan_set_snapshot(TableScanDesc scan, Snapshot snapshot)
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

	s->base.rs_snapshot = snapshot;
	sift_tbl_f2_vis_begin(&s->vis, s->base.rs_rd, snapshot);
	sift_tbl_f2_predicate_scan(s->base.rs_rd, snapshot);
}

void sift_tbl_f2_scan_judge_alive(TableScanDesc scan, Snapshot snapshot) { ((SiftTblF2Scan *) scan)->alive_snap = snapshot; sift_tbl_f2_vis_begin(&((SiftTblF2Scan *) scan)->alive_vis, scan->rs_rd, snapshot); }
bool sift_tbl_f2_scan_row_alive(TableScanDesc scan) { const SiftTblF2Scan *s = (const SiftTblF2Scan *) scan; return (s->alive[s->r / 64] >> (s->r % 64)) & 1; }
bool sift_tbl_f2_scan_saw_col_delta(TableScanDesc scan) { return ((SiftTblF2Scan *) scan)->saw_col_delta; }
void sift_tbl_f2_scan_set_prune(TableScanDesc scan, const SiftTblF2Prune *prune) { ((SiftTblF2Scan *) scan)->prune = prune; }

static bool pf_wanted(void *arg, uint32 g) { SiftTblF2Scan *s = arg; return !sift_tbl_f2_prune_granule(s->prune, s->base.rs_rd, s->store, s->pin, g, NULL); }

static void
drop_pin(SiftTblF2Scan *s)
{
	if (s->remote_pf != NULL) { sift_tier_pf_close(s->remote_pf); s->remote_pf = NULL; }
	s->pf_next_g = 0;
	if (s->pin != NULL) sift_f2_pin_unhold(s->pin);
	s->pin = NULL;
}

static SiftF2PartPin *
part_pin(SiftTblF2Scan *s, const ScanUnit *u)
{
	const ScanPartRef *p = &s->window->parts[u->part_idx];

	if (s->pin == NULL || s->pin_part_id != p->entry.part_id || s->pin->desc.part_gen != p->desc.part_gen || s->pin->desc.header_blk != p->desc.header_blk)
	{
		drop_pin(s);
		s->saw_col_delta |= p->tail.has_col_delta;
		s->pin_part_id = p->entry.part_id;
		SiftPartTailView tv = p->tail;

		if (p->cd_off)
			tv.cd_entries = (SiftColDeltaDirEntry *) ((char *) s->par + p->cd_off);
		sift_col_delta_scan_set_tail(s->delta, &p->entry, &tv, p->manifest_ver);
		s->pin = sift_f2_pin_hold(sift_f2_pin_open(s->base.rs_rd, s->store, &p->desc, (uint32) p->entry.part_id));
	}
	return s->pin;
}

static void
drop_granule(SiftTblF2Scan *s)
{
	if (s->gb != NULL)
		sift_f2_gbuf_unhold(s->gb);
	s->gb = NULL;
	s->loaded = false;
}

static void
scan_release(SiftTblF2Scan *s)
{
	drop_granule(s);
	drop_pin(s);
	if (s->page != NULL)
		sift_tbl_f2_page_end(s->page);
	s->page = NULL;
}

void
sift_tbl_f2_scan_end(TableScanDesc scan)
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

#ifdef SIFT_TESTING
	if (s->window != NULL)
		sift_last_scan_work = s->work;
#endif
	if (s->fg_sampled)
		sift_pacer_record_foreground(GetCurrentTimestamp() - s->fg_t0);
	scan_release(s);
	sift_end_bitmap_scan(scan);
	if ((scan->rs_flags & SO_TEMP_SNAPSHOT) != 0)
		UnregisterSnapshot(scan->rs_snapshot);
	MemoryContextDelete(s->cx);
	RelationDecrementReferenceCount(scan->rs_rd);
}

static void
rescan_after_flush(SiftTblF2Scan *s)
{
	sift_col_delta_scan_reset(s->delta);
	s->pdel_valid = false;
	if (s->cursor == NULL)
		return;
	s->counted = false;
	if (s->view == NULL)
		s->root = sift_tbl_f2_read_root(s->base.rs_rd);
	else
		capture_root(s);
	scan_units_restart(s);
}

void
sift_tbl_f2_scan_rescan(TableScanDesc scan, struct ScanKeyData *key pg_attribute_unused(), bool set_params pg_attribute_unused(), bool allow_strat pg_attribute_unused(),
						bool allow_sync pg_attribute_unused(), bool allow_pagemode pg_attribute_unused())
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

	scan_release(s);
	s->work.rescans++;
	if (sift_tbl_f2_flush_host_pending(scan->rs_rd))
		rescan_after_flush(s);
	s->started = false;
	if (s->cursor != NULL)
		scan_units_restart(s);
	sift_end_bitmap_scan(scan);
}

static int64
unit_of(const SiftTblF2Scan *s, int64 G)
{
	int64		lo = 0, hi = (int64) s->window->n - 1;

	SIFT_BISECT(int64, m, lo, hi, (int64) s->window->prefix[m + 1] <= G);
	return lo;
}

static void
select_pending(SiftTblF2Scan *s, uint64 part_id, BlockNumber pd_head)
{
	if (s->pdel_valid && s->pdel_part == part_id)
		return;
	sift_pdel_idx_free(s->pdel);
	s->pdel = sift_tbl_f2_pending_index_head(s->base.rs_rd, part_id, pd_head, s->base.rs_snapshot);
	if (s->alive_snap != NULL)
	{
		sift_pdel_idx_free(s->alive_pdel);
		s->alive_pdel = sift_tbl_f2_pending_index_head(s->base.rs_rd, part_id, pd_head, s->alive_snap);
	}
	s->pdel_part = part_id;
	s->pdel_valid = true;
}

static void
clip_to_tid_range(SiftTblF2Scan *s)
{
	const uint64 *tids = sift_f2_gbuf_tids(s->gb);

	for (uint16 r = 0; r < s->gb->nrows; r++)
		if (tids[r] < s->mintid || tids[r] > s->maxtid)
			s->sel[r / 64] &= ~(UINT64CONST(1) << (r % 64));
}

static bool
load_granule(SiftTblF2Scan *s, int64 G)
{
	int64		i = unit_of(s, G);
	const ScanUnit *u = &s->window->units[i];
	const ScanPartRef *p = &s->window->parts[u->part_idx];
	uint32		g = u->first + (uint32) (G - (int64) s->window->prefix[i]);
	SiftF2PartPin *pin;
	uint16		inserted, n;

	drop_granule(s);
	s->deleted = 0;
	pin = part_pin(s, u);
	if (s->has_range && (pin->gdir[g].tid_max < s->mintid || pin->gdir[g].tid_min > s->maxtid))
		return false;
	if (s->prune != NULL && sift_tbl_f2_prune_granule(s->prune, s->base.rs_rd, s->store, pin, g, sift_col_delta_scan_granule(s->delta, &p->entry, pin, g)))
		return false;
	s->unit = i;
	if (s->par == NULL)
		s->work.reads++;
	else
		s->parallel_read = true;
	if (pin->part->remote != NULL)
		sift_tier_pf_table_step(s->base.rs_rd, pin, g, s->cx, &s->remote_pf, &s->pf_next_g, &s->pf_cb_armed, s->prune != NULL ? pf_wanted : NULL, s);
	s->gb = (s->base.rs_flags & SO_TYPE_ANALYZE) != 0
		? sift_f2_gbuf_load_maint(s->base.rs_rd, sift_f2_gbuf_hold(sift_f2_gbuf_open_sliced(s->base.rs_rd, s->store, pin, g, s->cx)))
		: sift_f2_gbuf_hold(sift_f2_gbuf_load(s->base.rs_rd, s->store, pin, g));
	sift_col_delta_scan_attach(s->delta, &p->entry, s->gb);
	select_pending(s, p->entry.part_id, p->tail.pd_head);
	inserted = sift_tbl_f2_vis_inserts(&s->vis, s->gb, s->sel);
	s->deleted = (s->base.rs_flags & SO_TYPE_ANALYZE) != 0 && inserted < s->gb->nrows ? sift_tbl_f2_vis_failed_inserts(s->gb, s->sel) : 0;
	n = inserted == 0 ? 0 : sift_tbl_f2_vis_deletes(&s->vis, s->gb, s->pdel, s->sel);
	s->deleted += inserted - n;
	if (s->alive_snap != NULL)
		(void) sift_tbl_f2_vis_granule(&s->alive_vis, s->gb, s->alive_pdel, s->alive);
	if (n > 0 && s->has_range)
		clip_to_tid_range(s);
	if (n > 0 && s->prune != NULL)
		n = sift_tbl_f2_prune_rows(s->prune, s->gb, s->sel);
	if (n == 0)
	{
		drop_granule(s);
		return false;
	}
	s->loaded = true;
	return true;
}

static int
next_selected(const SiftTblF2Scan *s, int step)
{
	int			n = s->gb->nrows,
				p = s->r + step;

	if (step > 0)
	{
		while (p < n)
		{
			uint64		w = s->sel[p / 64] >> (p % 64);

			if (w != 0)
				return p + pg_rightmost_one_pos64(w);
			p = (p / 64 + 1) * 64;
		}
		return -1;
	}
	for (p = Min(p, n - 1); p >= 0;)
	{
		uint64		w = s->sel[p / 64] & (p % 64 == 63 ? ~UINT64CONST(0) : (UINT64CONST(1) << (p % 64 + 1)) - 1);

		if (w != 0)
			return (p / 64) * 64 + pg_leftmost_one_pos64(w);
		p = (p / 64) * 64 - 1;
	}
	return -1;
}

static bool
claim_span(SiftTblF2Scan *s)
{
	sift_phase_visit(sift_resource_id(table_scan_schedule, claim_span_visits, count));
	SiftTblF2Parallel *par = s->par;
	ScanWindow *w = &par->window;
	UnitCursor *c = &par->cursor;
	ScanUnit u;

	LWLockAcquire(&par->lock, LW_EXCLUSIVE);
	par->work.reads += s->parallel_read;
	s->parallel_read = false;
	if (par->next == w->n)
	{
		c->source.chain.what = "the list of a partition";
		/* source_edit() can close c->source.image while c->source.offset > 0; only restore a saved image */
		if (par->has_image)
			c->source.image = memcpy(MemoryContextAlloc(s->cx, BLCKSZ), par->image.data, BLCKSZ);
		bool more = list_units(s, c, w, 0);

		c->source.chain.what = NULL;
		c->source.chain.rel = NULL;

		par->has_image = c->source.image != NULL;
		if (par->has_image)
		{
			memcpy(par->image.data, c->source.image, BLCKSZ);
			pfree(c->source.image);
			c->source.image = NULL;
		}
		par->next = 0;
		if (!more)
		{
			s->work = par->work;
			LWLockRelease(&par->lock);
			return false;
		}
	}
	par->work.claims++;
	u = w->units[par->next];
	s->window->parts[0] = w->parts[u.part_idx];
	s->window->units[0] = (ScanUnit) {0, u.first + par->taken, 1};
	if (++par->taken == u.n)
	{
		par->taken = 0;
		par->next++;
	}
	LWLockRelease(&par->lock);
	s->window->n = s->window->prefix[1] = 1;
	s->G = -1;
	s->span_hi = 1;
	return true;
}

static bool
next_granule(SiftTblF2Scan *s, int step)
{
	sift_phase_visit(sift_resource_id(table_scan_schedule, next_granule_visits, count));
	for (;;)
	{
		s->G += step;
		if (s->par == NULL && (s->G < 0 || !seek_window(s, s->G)))
		{
			drop_granule(s);
			s->G = step > 0 ? s->span_hi : -1;
			return false;
		}
		if (s->par != NULL && (s->G < 0 || s->G >= s->span_hi))
		{
			drop_granule(s);
			if (step < 0 || !claim_span(s))
				return false;
			continue;
		}
		CHECK_FOR_INTERRUPTS();
		if (s->par == NULL)
			s->work.claims++;
		if (load_granule(s, s->G))
		{
			s->r = step > 0 ? -1 : s->gb->nrows;
			return true;
		}
	}
}

static bool
scan_next(SiftTblF2Scan *s, ScanDirection dir, TupleTableSlot *slot)
{
	int			step = ScanDirectionIsBackward(dir) ? -1 : 1;

	ExecClearTuple(slot);
	MemoryContextReset(s->rowcx);
	if (!s->started)
	{
		s->started = true;
		if (s->par == NULL && step < 0)
		{
			scan_complete_units(s);
			s->G = s->total;
		}
		else
			s->G = -1;
		if (s->par != NULL)
			s->span_hi = s->span_lo = 0;
	}
	for (;;)
	{
		SiftF2Loc	loc;
		bool		relocated = false;
		SiftF2GranuleBuf *gb;
		uint16		row;
		const SiftColDeltaGranMap *gm = NULL;

		while (!s->loaded || (s->r = next_selected(s, step)) < 0)
			if (!next_granule(s, step))
				return false;
		if (s->base.rs_snapshot->snapshot_type == SNAPSHOT_DIRTY &&
			!sift_tbl_f2_vis_scan_dirty_row(&s->vis, &s->store, s->gb, (uint16) s->r, &s->window->parts[s->window->units[s->unit].part_idx].entry,
											s->root.version, &loc, &relocated))
			continue;
		gb = relocated ? loc.gb : s->gb;
		row = relocated ? loc.row : (uint16) s->r;
		gm = relocated ? sift_col_delta_scan_map(s->delta, &loc.entry, gb) : NULL;
		sift_f2_slot_store(slot, s->base.rs_rd, s->store, gb, row, relocated ? sift_col_delta_scan_part_map(s->delta) : NULL, gm, s->rowcx, NULL);
		TupleDesc	desc = slot->tts_tupleDescriptor;
		const SiftF2ColMap *map = gb->pin != NULL ? gb->pin->col_map : NULL;

		/* ALTER TABLE can clear catalog defaults before it reads the old rows into a slot with the old descriptor. */
		if (desc != RelationGetDescr(s->base.rs_rd) && map != NULL && map->has_missing)
			for (int a = 1; a <= Min(desc->natts, s->store->natts); a++)
			{
				int			leaf = s->store->att_first[a];

				if (leaf >= 0 && map->phys_col[leaf] < 0 && TupleDescAttr(desc, a - 1)->atthasmissing &&
					sift_col_delta_find_row(gm != NULL ? gm : gb->patch_arg, a, row) == NULL)
				{
					bool		isnull;

					(void) sift_f2_slot_getattr_single(slot, a, &isnull);
					slot->tts_values[a - 1] = getmissingattr(desc, a, &slot->tts_isnull[a - 1]);
				}
			}
		if (relocated)
			sift_f2_gbuf_unref(gb);
		sift_epq_ack_on_mvcc_fetch(s->base.rs_rd, s->base.rs_snapshot, sift_tbl_tid_pack(&slot->tts_tid));
		return true;
	}
}
SiftF2Loc
sift_tbl_f2_scan_location(TableScanDesc scan)
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

	return (SiftF2Loc) {.entry = s->window->parts[s->window->units[s->unit].part_idx].entry,.gb = s->gb,.row = s->r};
}

bool
sift_tbl_f2_scan_getnextslot(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot)
{
	return scan_next((SiftTblF2Scan *) scan, direction, slot);
}

void
sift_tbl_f2_scan_set_tidrange(TableScanDesc scan, ItemPointer mintid, ItemPointer maxtid)
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

	s->has_range = true;
	s->counted = false;
	s->mintid = sift_tbl_tid_bound_pack(mintid);
	s->maxtid = sift_tbl_tid_bound_pack(maxtid);
	if (s->par == NULL)
	{
		drop_granule(s);
		scan_units_restart(s);
		s->started = false;
		s->span_hi = 0;
	}
}

static uint64
validate_part_start(const ValidatePart *p)
{
	return p->desc->tid_max == 0 ? 0 : p->desc->tid_min;
}

static int
validate_part_cmp(const void *a, const void *b)
{
	return SIFT_CMP3(validate_part_start(a), validate_part_start(b));
}

static ValidateParts *
validate_parts(SiftTblF2Scan *s)
{
	const SiftPlanSnapshot *view = s->view;
	uint64		count = 0;
	ValidateParts *v;

	for (int p = 0; p < view->npartitions; p++)
		count += view->partlists[p].nparts;
	/* check-memory: allow one reference to each address envelope in the scan's manifest */
	v = MemoryContextAllocHuge(s->cx, offsetof(ValidateParts, parts) + count * sizeof(ValidatePart));
	*v = (ValidateParts) {.count = count};
	count = 0;
	for (int p = 0; p < view->npartitions; p++)
		for (int i = 0; i < view->partlists[p].nparts; i++)
		{
			Assert(count < v->count);
			v->parts[count++] = (ValidatePart) {&view->partlists[p].parts[i], p};
		}
	qsort(v->parts, v->count, sizeof(ValidatePart), validate_part_cmp);
	return v;
}

void
sift_tbl_f2_validate_window(TableScanDesc scan, ItemPointer lo, ItemPointer hi)
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

	sift_tbl_f2_scan_set_tidrange(scan, lo, hi);
	if (s->validate_parts == NULL)
	{
		if (s->view == NULL)
			s->view = sift_f2_view(scan->rs_rd, s->store, s->cx);
		s->validate_parts = validate_parts(s);
	}
	ValidateParts *v = s->validate_parts;
	uint64		keep = v->end;

	/* Pack still-overlapping parts against the next unopened envelope. */
	for (uint64 i = v->end; i > v->begin;)
	{
		ValidatePart p = v->parts[--i];

		if (!sift_part_tid_excludes(p.desc, s->mintid, s->maxtid))
			v->parts[--keep] = p;
	}
	v->begin = v->next = keep;
	while (v->end < v->count && validate_part_start(&v->parts[v->end]) <= s->maxtid)
		v->end++;
}

bool
sift_tbl_f2_scan_getnextslot_tidrange(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot)
{
	return scan_next((SiftTblF2Scan *) scan, direction, slot);
}

/* The granules of the table are shared out over its blocks in order, each block the granules whose place falls in its share (none when the blocks outnumber the granules) */
static bool
scan_analyze_granules(TableScanDesc scan, BlockNumber blk, BlockNumber nblocks)
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

	scan_complete_units(s);
	s->an_next = ((uint64) s->total * blk + nblocks - 1) / nblocks;
	s->an_end = ((uint64) s->total * ((uint64) blk + 1) + nblocks - 1) / nblocks;
	return s->an_next < s->an_end;
}

static bool
scan_analyze_next(TableScanDesc scan, TupleTableSlot *slot, double *deadrows)
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;
	int			r;

	for (;;)
	{
		MemoryContextReset(s->rowcx);
		if (s->loaded && (r = next_selected(s, 1)) >= 0)
		{
			s->r = r;
			sift_f2_slot_store(slot, s->base.rs_rd, s->store, s->gb, (uint16) r, NULL, NULL, s->rowcx, NULL);
			return true;
		}
		if (s->an_next >= s->an_end)
			return false;
		CHECK_FOR_INTERRUPTS();
		s->G = (int64) s->an_next++;
		SIFT_INVARIANT(seek_window(s, s->G), "ANALYZE granule outside the scan");
		(void) load_granule(s, s->G);
		*deadrows += s->deleted;
		s->r = -1;
	}
}

bool
sift_tbl_f2_scan_analyze_next_block(TableScanDesc scan, ReadStream *stream)
{
	const BlockNumber nblocks = Max(RelationGetNumberOfBlocks(scan->rs_rd), 1);

	for (;;)
	{
		const BlockNumber blk = sift_read_stream_next_block(stream);

		if (blk == InvalidBlockNumber)
			return false;
		if (scan_analyze_granules(scan, blk, nblocks))
			return true;
	}
}

bool
sift_tbl_f2_scan_analyze_next_tuple(TableScanDesc scan, SIFT_TAM_ANALYZE_XMIN double *liverows, double *deadrows, TupleTableSlot *slot)
{
	if (!scan_analyze_next(scan, slot, deadrows))
		return false;
	(*liverows)++;
	return true;
}

SiftTblF2Page *
sift_tbl_f2_scan_page(TableScanDesc scan, bool create)
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

	if (s->page == NULL && create)
		s->page = sift_tbl_f2_page_open(scan, s->store, &s->vis, s->delta, s->cx, s->rowcx);
	return s->page;
}

bool
sift_tbl_f2_tuple_tid_valid(TableScanDesc scan, ItemPointer tid)
{
	return ItemPointerGetBlockNumberNoCheck(tid) < sift_tbl_f2_nvblocks_clamped(scan->rs_rd) &&
		ItemPointerGetOffsetNumberNoCheck(tid) >= 1 && ItemPointerGetOffsetNumberNoCheck(tid) <= SIFT_TBL_ROWS_PER_VBLOCK;
}
