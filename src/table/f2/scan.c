/*
 * table/f2/scan.c - reading a sift_table: the granules of its parts as virtual tuples.
 *
 * The parts of the table, and the partitions' pending deletes, are what a scan reads; the rows of a granule that the snapshot sees are one bitmap (f2_mvcc.c), and the rows come out
 * of it in the order of the granule (or backwards). A parallel scan lists units of up to SIFT_TBL_SCAN_UNIT_GRANULES granules of one part, once, in the leader, so that the workers read one
 * and the same set of parts, and hands the granules of the units to its workers as the guided morsels of the queue of shared memory that follows them (core/par/morsel.h): a table of a few units is shared by all of them. Part pins and decoded granules are those of the shared cache types.
 * A granule of a partition that has column deltas (table/f2/col_delta/col_delta.h) takes the patches its snapshot sees as its columns are decoded.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/parallel.h"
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
#include "core/cmp.h"
#include "core/dispatch.h"
#include "core/maint/pacer.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/gcache.h"
#include "table/f2/scan_int.h"
#include "table/f2/scan_prune.h"
#include "table/f2/slot.h"
#include "table/f2/tbl.h"
#include "core/memtrack.h"
#include "core/par/morsel.h"

#define SIFT_TBL_PAR_MAX_UNITS	65536

typedef struct ScanPartRef { SiftPartitionEntry entry; SiftPartDesc desc; SiftColDeltaAnchor col_delta; BlockNumber l0_head, pd_head; uint64 manifest_ver; bool has_col_delta; } ScanPartRef;
typedef struct ScanUnit { uint32 part_idx, first, n; } ScanUnit;
StaticAssertDecl(sizeof(ScanUnit) == 12, "ScanUnit must be 12 bytes");

typedef struct SiftTblF2Parallel
{
	ParallelTableScanDescData base;
	uint64		nparts, nunits, parts_off, queue_off;
	ScanUnit	units[FLEXIBLE_ARRAY_MEMBER];
} SiftTblF2Parallel;

static inline ScanPartRef *par_parts(SiftTblF2Parallel *p) { return (ScanPartRef *) ((char *) p + p->parts_off); }
static inline SiftMorselQueue *par_queue(SiftTblF2Parallel *p) { return (SiftMorselQueue *) ((char *) p + p->queue_off); }

static void
par_queue_init(SiftTblF2Parallel *par)
{
	/* check-memory: allow the units are those the leader listed in shared memory, one 4-byte count each */
	uint32	   *granules = MemoryContextAllocHuge(CurrentMemoryContext, Max(par->nunits, 1) * sizeof(uint32));
	for (uint64 i = 0; i < par->nunits; i++)
		granules[i] = par->units[i].n;
	sift_morsel_init(par_queue(par), (uint32) par->nunits, granules, max_parallel_workers_per_gather + 1);
	pfree(granules);
}

typedef struct UnitCursor { const SiftPlanSnapshot *view; int part, next; } UnitCursor;
typedef struct UnitList { ScanPartRef *parts; uint64 nparts, parts_cap; ScanUnit *units; uint64 n, cap; } UnitList;

static uint32
par_unit_granules(const SiftPlanSnapshot *v, const SiftTblF2Prune *prune)
{
	uint64		gran_rows = (uint64) Max(sift_f2_granule_rows(), 1), est = 0;
	for (int p = 0; p < v->npartitions; p++)
	{
		bool		has_cd = v->tails != NULL ? v->tails[p].has_col_delta : (v->partitions[p].flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
		for (int i = 0; i < v->partlists[p].nparts; i++)
		{
			const SiftPartDesc *d = &v->partlists[p].parts[i];

			if (!sift_tbl_f2_prune_part(prune, has_cd, d))
				est += Max((d->nrows + gran_rows - 1) / gran_rows, 1);
		}
	}
	if (est <= (uint64) SIFT_TBL_PAR_MAX_UNITS * SIFT_TBL_SCAN_UNIT_GRANULES)
		return SIFT_TBL_SCAN_UNIT_GRANULES;
	return (uint32) Min(Max((est + SIFT_TBL_PAR_MAX_UNITS - 1) / SIFT_TBL_PAR_MAX_UNITS, SIFT_TBL_SCAN_UNIT_GRANULES), PG_UINT32_MAX);
}

/* Appends the units of the next part the range does not leave out (none with a part its address envelope excludes: that part is not even opened); false when the view has no part left */
static bool
cursor_take(Relation rel, SiftF2Store *store, UnitCursor *c, UnitList *out, const uint64 *tid_range, const SiftTblF2Prune *prune, uint32 unit_gran)
{
	const SiftPlanSnapshot *v = c->view;
	SiftF2Spans spans;
	const SiftPartitionEntry *e;
	const SiftPartDesc *d;
	const SiftPartTailView *tv;
	bool		has_cd;
	int			nspans;

	while (c->part < v->npartitions && c->next >= v->partlists[c->part].nparts) { c->part++; c->next = 0; }
	if (c->part >= v->npartitions)
		return false;
	e = &v->partitions[c->part];
	tv = v->tails != NULL ? &v->tails[c->part] : NULL;
	has_cd = tv != NULL ? tv->has_col_delta : sift_part_has_col_delta(rel, e);
	d = &v->partlists[c->part].parts[c->next++];
	if ((tid_range != NULL && sift_part_tid_excludes(d, tid_range[0], tid_range[1])) || sift_tbl_f2_prune_part(prune, has_cd, d))
		return true;
	nspans = sift_tbl_f2_prune_spans(prune, rel, store, e, has_cd, d, &spans);
	if (nspans > 0)
	{
		uint32		part_idx = (uint32) out->nparts;

		if (out->nparts == out->parts_cap)
			/* check-memory: allow deduplicated part descriptors for the scan */
			out->parts = repalloc_huge(out->parts, sizeof(ScanPartRef) * (Size) (out->parts_cap *= 2));
		out->parts[out->nparts++] = (ScanPartRef) {*e, *d, tv != NULL ? tv->col_delta : sift_col_delta_anchor_none(),
			tv != NULL ? tv->l0_head : e->l0_slab_blk, tv != NULL ? tv->pd_head : e->pend_del_blk, v->manifest_version, has_cd};
		for (int i = 0; i < nspans; i++)
			for (uint32 g = spans.items[i][0]; g < spans.items[i][1]; g += unit_gran)
			{
				if (out->n == out->cap)
					/* check-memory: allow 12-byte scan units for the scan */
					out->units = repalloc_huge(out->units, sizeof(ScanUnit) * (Size) (out->cap *= 2));
				out->units[out->n++] = (ScanUnit) {part_idx, g, Min(unit_gran, spans.items[i][1] - g)};
			}
	}
	sift_f2_spans_release(&spans);
	return true;
}

static UnitList
list_units(Relation rel, SiftF2Store *store, const SiftTblF2Prune *prune)
{
	UnitCursor	c = {.view = sift_f2_parallel_view(rel, store, CurrentMemoryContext)};
	UnitList	l = {.parts = palloc(sizeof(ScanPartRef) * 16),.parts_cap = 16,.units = palloc(sizeof(ScanUnit) * 16),.cap = 16};
	uint32		unit_gran = par_unit_granules(c.view, prune);

	while (cursor_take(rel, store, &c, &l, NULL, prune, unit_gran))
		;
	return l;
}

typedef struct ParImage { Oid relid; SubTransactionId subid; UnitList list; MemoryContext cx; } ParImage;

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
	MemoryContext cx = sift_mem_allocset_create(TopTransactionContext, "sift table parallel scan units"), old;
	ParImage   *im;

	sift_stage_flush_with_deletes(rel);
	old = MemoryContextSwitchTo(cx);
	im = palloc(sizeof(ParImage));
	im->relid = RelationGetRelid(rel);
	im->subid = GetCurrentSubTransactionId();
	im->cx = cx;
	im->list = list_units(rel, sift_f2_store_open(rel), sift_tbl_f2_prune_take_parallel(RelationGetRelid(rel)));
	MemoryContextSwitchTo(TopTransactionContext);
	sift_xact_touch();
	if (!par_hooked) { sift_xact_callback(par_xact_end, NULL); sift_subxact_callback(par_subxact_end, NULL); par_hooked = true; }
	par_images = lappend(par_images, im);
	MemoryContextSwitchTo(old);
	return offsetof(SiftTblF2Parallel, units) + (Size) im->list.n * sizeof(ScanUnit) + MAXIMUM_ALIGNOF +
		(Size) im->list.nparts * sizeof(ScanPartRef) + SIFT_PAR_SHM_ALIGN + sift_morsel_size((uint32) im->list.n);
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
	SIFT_INVARIANT(im != NULL, "sift_table: a parallel scan is initialized without the units its size was taken from");
	sift_set_phs_rel(pscan, rel);
	par->base.phs_syncscan = false;
	par->nparts = im->list.nparts;
	par->nunits = im->list.n;
	if (im->list.n > 0)
		memcpy(par->units, im->list.units, (Size) im->list.n * sizeof(ScanUnit));
	par->parts_off = (uint64) (TYPEALIGN(MAXIMUM_ALIGNOF, (uintptr_t) (par->units + im->list.n)) - (uintptr_t) par);
	if (im->list.nparts > 0)
		memcpy(par_parts(par), im->list.parts, (Size) im->list.nparts * sizeof(ScanPartRef));
	par->queue_off = (uint64) (TYPEALIGN(SIFT_PAR_SHM_ALIGN, (uintptr_t) par + par->parts_off + (Size) im->list.nparts * sizeof(ScanPartRef)) - (uintptr_t) par);
	par_queue_init(par);
	len = (Size) par->queue_off + sift_morsel_size((uint32) im->list.n);
	MemoryContextDelete(im->cx);
	return len;
}

void
sift_tbl_f2_parallelscan_reinitialize(Relation rel pg_attribute_unused(), ParallelTableScanDesc pscan)
{
	par_queue_init((SiftTblF2Parallel *) pscan);
}

typedef struct SiftTblF2Page SiftTblF2Page;
static void page_drop(SiftTblF2Page *pg, bool end);

/* MEM[MEM-TBL-04]: struct SiftTblF2Scan (1816 B packed; per-scan ctx + rowcx) */
typedef struct SiftTblF2Scan
{
	TableScanDescData base;
	const SiftTableFormatOps *ops;
	SiftF2Store *store;
	MemoryContext cx;
	MemoryContext rowcx;

	ScanPartRef *parts;
	uint64		nparts;
	uint64		parts_cap;
	ScanUnit   *units;
	int64		unit;
	uint64		nunits;
	uint64		units_cap;
	uint64	   *prefix;
	int64		total;
	UnitCursor	cursor;
	bool		units_complete;	/* the cursor has no part left: nunits and total are the scan's */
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
scan_set_units(SiftTblF2Scan *s, ScanPartRef *parts, uint64 nparts, ScanUnit *units, uint64 n)
{
	s->parts = parts;
	s->nparts = s->parts_cap = nparts;
	s->units = units;
	s->nunits = n;
	s->units_cap = n;
	/* check-memory: allow one uint64 prefix offset per unit */
	s->prefix = MemoryContextAllocHuge(s->cx, sizeof(uint64) * (Size) (n + 1));
	s->prefix[0] = 0;
	for (uint64 i = 0; i < n; i++)
		s->prefix[i + 1] = s->prefix[i] + units[i].n;
	s->total = (int64) s->prefix[n];
	s->units_complete = true;
}

/* The units of an ordinal scan start with none: a part is opened when the scan reaches it */
static void
scan_units_restart(SiftTblF2Scan *s)
{
	s->nparts = s->nunits = s->total = s->prefix[0] = 0;
	s->units_complete = false;
	s->cursor.part = s->cursor.next = 0;
}

/* The units of the next part that has any */
static void
scan_open_next_part(SiftTblF2Scan *s)
{
	uint64		range[2] = {s->mintid, s->maxtid};
	UnitList	l = {s->parts, s->nparts, s->parts_cap, s->units, s->nunits, s->units_cap};
	uint64		before = s->nunits;

	while (!s->units_complete && l.n == before)
		if (!cursor_take(s->base.rs_rd, s->store, &s->cursor, &l, s->has_range ? range : NULL, s->prune, SIFT_TBL_SCAN_UNIT_GRANULES))
			s->units_complete = true;
	s->parts = l.parts;
	s->nparts = l.nparts;
	s->parts_cap = l.parts_cap;
	s->units = l.units;
	s->nunits = l.n;
	if (l.cap > s->units_cap)
	{
		s->units_cap = l.cap;
		/* check-memory: allow one uint64 prefix offset per unit */
		s->prefix = repalloc_huge(s->prefix, sizeof(uint64) * (Size) (l.cap + 1));
	}
	for (uint64 i = before; i < l.n; i++)
		s->prefix[i + 1] = s->prefix[i] + s->units[i].n;
	s->total = (int64) s->prefix[l.n];
}

static void
scan_complete_units(SiftTblF2Scan *s)
{
	while (!s->units_complete)
		scan_open_next_part(s);
}

TableScanDesc
sift_tbl_f2_scan_begin(Relation rel, Snapshot snapshot, int nkeys, struct ScanKeyData *key, ParallelTableScanDesc pscan, uint32 flags)
{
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
	s->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 scan");
	s->rowcx = AllocSetContextCreate(s->cx, "sift f2 scan row", ALLOCSET_SMALL_SIZES);
	s->pdel_part = 0;
	sift_stage_flush(rel);
	sift_tbl_f2_vis_begin(&s->vis, rel, snapshot);
	s->delta = sift_col_delta_scan_begin(rel, &s->vis, s->cx, false);
	sift_tbl_f2_predicate_scan(rel, snapshot);
	s->fg_sampled = (flags & SO_TYPE_ANALYZE) == 0 && sift_pacer_fg_sample_begin(&s->fg_t0);
	if (pscan != NULL)
	{
		s->par = (SiftTblF2Parallel *) pscan;
		scan_set_units(s, par_parts(s->par), s->par->nparts, s->par->units, s->par->nunits);
	}
	else if (by_ordinal)
	{
		s->cursor.view = sift_col_delta_scan_set_view(s->delta, sift_f2_view(rel, s->store, s->cx));
		s->parts_cap = 16;
		s->parts = MemoryContextAlloc(s->cx, sizeof(ScanPartRef) * s->parts_cap);
		s->units_cap = 16;
		s->units = MemoryContextAlloc(s->cx, sizeof(ScanUnit) * s->units_cap);
		s->prefix = MemoryContextAlloc(s->cx, sizeof(uint64) * (s->units_cap + 1));
		scan_units_restart(s);
	}
	s->span_lo = 0;
	s->span_hi = s->total;
	return &s->base;
}

/* The snapshot the rows of a scan that has not read a row yet are seen by */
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

static void
drop_pin(SiftTblF2Scan *s)
{
	if (s->pin != NULL)
		sift_f2_pin_unhold(s->pin);
	s->pin = NULL;
}

static SiftF2PartPin *
part_pin(SiftTblF2Scan *s, const ScanUnit *u)
{
	const ScanPartRef *p = &s->parts[u->part_idx];

	if (s->pin == NULL || s->pin_part_id != p->entry.part_id || s->pin->desc.part_gen != p->desc.part_gen || s->pin->desc.header_blk != p->desc.header_blk)
	{
		drop_pin(s);
		s->saw_col_delta |= p->has_col_delta;
		s->pin_part_id = p->entry.part_id;
		if (s->par != NULL)
			sift_col_delta_scan_set_tail(s->delta, &p->entry, &(SiftPartTailView) {.tail_blk = sift_partentry_disk_tail_blk(&p->entry),.l0_head = p->l0_head,.pd_head = p->pd_head,.col_delta = p->col_delta,.tail_backed = sift_partentry_is_tail_backed(&p->entry),.has_col_delta = p->has_col_delta}, p->manifest_ver);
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
		page_drop(s->page, true);
	s->page = NULL;
}

void
sift_tbl_f2_scan_end(TableScanDesc scan)
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

	if (s->fg_sampled)
		sift_pacer_record_foreground(GetCurrentTimestamp() - s->fg_t0);
	scan_release(s);
	sift_end_bitmap_scan(scan);
	if ((scan->rs_flags & SO_TEMP_SNAPSHOT) != 0)
		UnregisterSnapshot(scan->rs_snapshot);
	RelationDecrementReferenceCount(scan->rs_rd);
	MemoryContextDelete(s->cx);
}

/* The stage wrote column deltas, which may have moved rows to new addresses (a chain at its cap): the patches, the pending deletes and the parts of an ordinal scan are read again */
static void
rescan_after_flush(SiftTblF2Scan *s)
{
	sift_col_delta_scan_reset(s->delta);
	s->pdel_valid = false;
	if (s->par != NULL || s->cursor.view == NULL)
		return;
	s->cursor.view = sift_col_delta_scan_set_view(s->delta, sift_f2_view(s->base.rs_rd, s->store, s->cx));
	scan_units_restart(s);
}

void
sift_tbl_f2_scan_rescan(TableScanDesc scan, struct ScanKeyData *key pg_attribute_unused(), bool set_params pg_attribute_unused(), bool allow_strat pg_attribute_unused(),
						bool allow_sync pg_attribute_unused(), bool allow_pagemode pg_attribute_unused())
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

	scan_release(s);
	if (sift_tbl_f2_flush_host_pending(scan->rs_rd))
		rescan_after_flush(s);
	s->started = false;
	s->span_lo = 0;
	s->span_hi = s->total;
	sift_end_bitmap_scan(scan);
}

static int64
unit_of(const SiftTblF2Scan *s, int64 G)
{
	int64		lo = 0, hi = (int64) s->nunits - 1;

	SIFT_BISECT(int64, m, lo, hi, (int64) s->prefix[m + 1] <= G);
	return lo;
}

static void
select_pending(SiftTblF2Scan *s, const SiftPartitionEntry *entry, BlockNumber pd_head, bool have_pd)
{
	if (s->pdel_valid && s->pdel_part == entry->part_id)
		return;
	sift_pdel_idx_free(s->pdel);
	s->pdel = have_pd ? sift_tbl_f2_pending_index_head(s->base.rs_rd, entry->part_id, pd_head, s->base.rs_snapshot)
		: sift_tbl_f2_pending_index(s->base.rs_rd, entry, s->base.rs_snapshot);
	if (s->alive_snap != NULL)
	{
		sift_pdel_idx_free(s->alive_pdel);
		s->alive_pdel = have_pd ? sift_tbl_f2_pending_index_head(s->base.rs_rd, entry->part_id, pd_head, s->alive_snap)
			: sift_tbl_f2_pending_index(s->base.rs_rd, entry, s->alive_snap);
	}
	s->pdel_part = entry->part_id;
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
	const ScanUnit *u = &s->units[i];
	const ScanPartRef *p = &s->parts[u->part_idx];
	uint32		g = u->first + (uint32) (G - (int64) s->prefix[i]);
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
	s->gb = (s->base.rs_flags & SO_TYPE_ANALYZE) != 0
		? sift_f2_gbuf_load_maint(s->base.rs_rd, sift_f2_gbuf_hold(sift_f2_gbuf_open_sliced(s->base.rs_rd, s->store, pin, g, s->cx)))
		: sift_f2_gbuf_hold(sift_f2_gbuf_load(s->base.rs_rd, s->store, pin, g));
	sift_col_delta_scan_attach(s->delta, &p->entry, s->gb);
	select_pending(s, &p->entry, p->pd_head, true);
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
	SiftMorsel	m;

	if (s->par == NULL || !sift_morsel_claim(par_queue(s->par), ParallelWorkerNumber + 1, &m))
		return false;
	s->span_lo = (int64) s->prefix[m.part] + m.first;
	s->span_hi = s->span_lo + m.n;
	s->G = s->span_lo - 1;
	return true;
}

static bool
next_granule(SiftTblF2Scan *s, int step)
{
	for (;;)
	{
		s->G += step;
		while (step > 0 && s->par == NULL && s->G >= s->span_hi && !s->units_complete)
		{
			scan_open_next_part(s);
			s->span_hi = s->total;
		}
		if (s->G < s->span_lo || s->G >= s->span_hi)
		{
			drop_granule(s);
			if (step < 0 || !claim_span(s))
			{
				s->G = step > 0 ? s->span_hi : s->span_lo - 1;
				return false;
			}
			continue;
		}
		CHECK_FOR_INTERRUPTS();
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
			s->span_hi = s->total;
		}
		s->G = step > 0 ? s->span_lo - 1 : s->span_hi;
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
			!sift_tbl_f2_vis_scan_dirty_row(&s->vis, &s->store, s->gb, (uint16) s->r, &s->parts[s->units[s->unit].part_idx].entry,
											s->cursor.view != NULL ? s->cursor.view->manifest_version : 0, &loc, &relocated))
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

	return (SiftF2Loc) {.entry = s->parts[s->units[s->unit].part_idx].entry,.gb = s->gb,.row = s->r};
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

typedef struct SiftTblF2PageRow
{
	OffsetNumber off;
	uint16		row;
	SiftF2GranuleBuf *gb;
	SiftColDeltaPartMap *pm;
	const SiftColDeltaGranMap *gm;
} SiftTblF2PageRow;

/* MEM[MEM-TBL-05]: struct SiftTblF2Page (lazy on bitmap/sample scan, its rows grown in owner + scan and patches contexts) */
struct SiftTblF2Page
{
	uint32		n;
	uint32		pos;
	uint32		cap;
	MemoryContext owner;
	SiftF2TidScan *scan;
	MemoryContext cx;			/* holds a reference of each part map the rows of the page read their patches of column deltas from, as the snapshot sees them */
	SiftTblF2Sample *sample;	/* the blocks of TABLESAMPLE, of the view of scan: they go with it */
	SiftTblF2PageRow *rows;		/* the versions the snapshot sees at the block, by offset, in the order met (more than one at an offset where versions of a row overlap) */
};

typedef struct PageLoad
{
	SiftTblF2Scan *s;
	BlockNumber vblock;
	bool		want[SIFT_TBL_ROWS_PER_VBLOCK + 1];
	bool		all;
} PageLoad;

static void
page_drop(SiftTblF2Page *pg, bool end)
{
	for (uint32 i = 0; i < pg->n; i++)
		sift_f2_gbuf_unhold(pg->rows[i].gb);
	pg->n = pg->pos = 0;
	if (end)
		MemoryContextDelete(pg->owner);
	else
		MemoryContextReset(pg->cx);
}

/* The first row of the granule whose address is at least addr: the addresses of a lazy granule ascend */
static uint16
first_row_from(const SiftF2GranuleBuf *gb, uint64 addr)
{
	uint16		lo = 0,
				hi = gb->nrows;

	if (!gb->tids_sorted)
		return 0;
	while (lo < hi)
	{
		uint16		mid = (lo + hi) / 2;

		if (gb->tids[mid] < addr)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

static bool
page_cb(SiftF2GranuleBuf *gb, const SiftPartitionEntry *entry, const SiftPartTailView *tail pg_attribute_unused(), void *arg)
{
	PageLoad   *pl = arg;
	SiftTblF2Page *pg = pl->s->page;
	const uint64 *tids = sift_f2_gbuf_tids(gb);
	const SiftColDeltaGranMap *gm = sift_col_delta_scan_map(pl->s->delta, entry, gb);
	SiftColDeltaPartMap *pm = sift_col_delta_scan_part_map(pl->s->delta);

	select_pending(pl->s, entry, InvalidBlockNumber, false);
	if (gm != NULL)
		sift_col_delta_part_map_hold_in(pg->cx, pm);
	for (uint16 r = first_row_from(gb, (uint64) pl->vblock << 16); r < gb->nrows; r++)
	{
		OffsetNumber off = tids[r] & 0xFFFF;

		if ((tids[r] >> 16) != pl->vblock || off == 0 || off > SIFT_TBL_ROWS_PER_VBLOCK || (!pl->all && !pl->want[off]))
		{
			if (gb->tids_sorted && (tids[r] >> 16) > pl->vblock)
				break;
			continue;
		}
		if (!sift_tbl_f2_vis_row(&pl->s->vis, gb, r, pl->s->pdel))
			continue;
		if (pg->n == pg->cap)
		{
			pg->cap = Max(64, pg->cap * 2);
			/* check-memory: allow the versions the snapshot sees at one virtual block, a few for each of its offsets */
			pg->rows = pg->rows != NULL ? repalloc(pg->rows, pg->cap * sizeof(SiftTblF2PageRow)) : MemoryContextAlloc(pg->owner, pg->cap * sizeof(SiftTblF2PageRow));
		}
		pg->rows[pg->n] = (SiftTblF2PageRow) {.off = off,.row = r,.gb = sift_f2_gbuf_hold_ref(gb),.pm = pm,.gm = gm};
		pg->n++;
	}
	return false;
}

static void
page_sort(SiftTblF2Page *pg)
{
	for (uint32 i = 1; i < pg->n; i++)
	{
		SiftTblF2PageRow r = pg->rows[i];
		uint32		j = i;

		for (; j > 0 && pg->rows[j - 1].off > r.off; j--)
			pg->rows[j] = pg->rows[j - 1];
		pg->rows[j] = r;
	}
}

static void
page_ensure(SiftTblF2Scan *s)
{
	if (s->page == NULL)
	{
		MemoryContext owner = sift_mem_allocset_create(s->cx, "sift f2 tid scan");
		SiftTblF2Page *pg = MemoryContextAllocZero(owner, sizeof(*pg));

		pg->owner = owner;
		pg->scan  = sift_f2_tid_scan_open(s->base.rs_rd, s->store, owner);
		pg->cx    = AllocSetContextCreate(owner, "sift f2 page patches", ALLOCSET_SMALL_SIZES);
		s->page   = pg;
	}
}

static void
page_load(SiftTblF2Scan *s, BlockNumber vblock, const OffsetNumber *offsets, int noffsets)
{
	PageLoad	pl = {.s = s,.vblock = vblock,.all = offsets == NULL};

	page_ensure(s);
	page_drop(s->page, false);
	for (int i = 0; i < noffsets; i++)
		if (offsets[i] > 0 && offsets[i] <= SIFT_TBL_ROWS_PER_VBLOCK)
			pl.want[offsets[i]] = true;
	sift_tbl_f2_predicate_point(s->base.rs_rd, (uint64) vblock << 16, s->base.rs_snapshot);
	sift_f2_tid_scan_visit(s->page->scan, (uint64) vblock << 16, ((uint64) vblock << 16) | 0xFFFF, sift_f2_gcache_get, page_cb, &pl);
	page_sort(s->page);
}

static bool
page_emit(SiftTblF2Scan *s, TupleTableSlot *slot)
{
	SiftTblF2Page *pg = s->page;

	ExecClearTuple(slot);
	if (pg == NULL || pg->pos >= pg->n)
		return false;
	MemoryContextReset(s->rowcx);
	sift_f2_slot_store(slot, s->base.rs_rd, s->store, pg->rows[pg->pos].gb, pg->rows[pg->pos].row, pg->rows[pg->pos].pm, pg->rows[pg->pos].gm, s->rowcx, NULL);
	pg->pos++;
	return true;
}

uint64 sift_tbl_f2_nvblocks(Relation rel) { return sift_col_meta_read(rel).next_vblock; }
BlockNumber sift_tbl_f2_nvblocks_clamped(Relation rel) { return (BlockNumber) Min(sift_tbl_f2_nvblocks(rel), (uint64) MaxBlockNumber); }

const struct SiftPlanSnapshot *
sift_tbl_f2_scan_page_view(TableScanDesc scan, MemoryContext *owner)
{
	SiftTblF2Scan *s = (SiftTblF2Scan *) scan;

	page_ensure(s);
	*owner = s->page->owner;
	return sift_f2_tid_scan_view(s->page->scan);
}

void sift_tbl_f2_scan_page_load(TableScanDesc scan, BlockNumber vblock, const OffsetNumber *offsets, int noffsets) { page_load((SiftTblF2Scan *) scan, vblock, offsets, noffsets); }
bool sift_tbl_f2_scan_page_emit(TableScanDesc scan, TupleTableSlot *slot) { return page_emit((SiftTblF2Scan *) scan, slot); }

OffsetNumber sift_tbl_f2_scan_page_max_off(TableScanDesc scan)
{
	SiftTblF2Page *pg = ((SiftTblF2Scan *) scan)->page;
	return pg->n > 0 ? pg->rows[pg->n - 1].off : InvalidOffsetNumber;
}

bool sift_tbl_f2_scan_page_seek(TableScanDesc scan, OffsetNumber off)
{
	SiftTblF2Page *pg = ((SiftTblF2Scan *) scan)->page;
	while (pg->pos < pg->n && pg->rows[pg->pos].off < off) pg->pos++;
	return pg->pos < pg->n && pg->rows[pg->pos].off == off;
}

SiftTblF2Sample **sift_tbl_f2_scan_sample_slot(TableScanDesc scan) { page_ensure((SiftTblF2Scan *) scan); return &((SiftTblF2Scan *) scan)->page->sample; }

bool
sift_tbl_f2_tuple_tid_valid(TableScanDesc scan, ItemPointer tid)
{
	return ItemPointerGetBlockNumberNoCheck(tid) < sift_tbl_f2_nvblocks_clamped(scan->rs_rd) &&
		ItemPointerGetOffsetNumberNoCheck(tid) >= 1 && ItemPointerGetOffsetNumberNoCheck(tid) <= SIFT_TBL_ROWS_PER_VBLOCK;
}
