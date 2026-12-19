/*
 * col/f1/reader.c - the unit reader of a sift_col index (col/f1/reader.h): the units of its segments and write buffers, a match set's rows of them, the rows
 * that are live and visible, and the leaves decoded into the vectors of col/f1/src_exec.h.
 */
#include "postgres.h"

#include "utils/rel.h"

#include "col/f1/am.h"
#include "col/col.h"
#include "col/f1/pagg.h"
#include "col/f1/src_zone.h"
#include "col/f1/reader_int.h"
#include "core/memtrack.h"
#include "core/tidbridge.h"

static void
sift_f1_idx_init(SiftF1Idx *r, Relation heap, Relation index, Snapshot snapshot, MemoryContext mcxt, uint32 flags, const void *view, const SiftKeyRange *keys)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);

	r->cxt = mcxt;
	r->heap = heap;
	r->index = index;
	r->snapshot = snapshot;
	r->cs = sift_col_open(heap, index, snapshot, mcxt, flags, view, keys);
	sift_col_scan_note(index, r->cs);
	r->lay = sift_f1_idx_layout(index);
	r->dict = palloc0(sizeof(SiftSrcDict) * r->lay->nleaves);
	r->buf = palloc0(sizeof(SiftSrcLeafBuf) * r->lay->nleaves);
	r->raw = palloc0(sizeof(bool) * r->lay->nleaves);
	r->wide = palloc0(sizeof(SiftSrcWide) * r->lay->nleaves);
	r->wgen = palloc0(sizeof(uint64) * r->lay->nleaves);
	r->ugen = 1;
	sift_srcsel_init(&r->sel, mcxt, RelationGetRelid(heap));
	MemoryContextSwitchTo(old);
}

void *
sift_f1_idx_open_keys(Relation heap, Relation index, Snapshot snapshot, MemoryContext mcxt, const void *view, const SiftKeyRange *keys)
{
	SiftF1Idx  *r = MemoryContextAllocZero(mcxt, sizeof(SiftF1Idx));

	sift_f1_idx_init(r, heap, index, snapshot, mcxt, SIFT_COLO_NOACL | SIFT_COLO_POINTS | SIFT_COLO_POINT_ROWS, view, keys);
	return r;
}

static void *
idx_open(Relation heap, Relation index, Snapshot snapshot, MemoryContext mcxt, const void *view)
{
	return sift_f1_idx_open_keys(heap, index, snapshot, mcxt, view, NULL);
}

SiftColSource *
sift_f1_idx_colsource(void *impl)
{
	return ((SiftF1Idx *) impl)->cs;
}

static Size
idx_view_size(void *impl)
{
	return sift_col_view_size(((SiftF1Idx *) impl)->cs);
}

static void
idx_view_export(void *impl, void *buf)
{
	sift_col_view_export(((SiftF1Idx *) impl)->cs, buf);
}

/* As the end of an index scan: the reads of the scan are written to the metapage and the backend looks at the maintenance of the index (col/f1/maint/tick.c) */
static void
sift_f1_idx_close(void *impl)
{
	SiftF1Idx  *r = impl;
	int64		dirty_rows = sift_col_counters(r->cs)->dirty_rows;

	sift_col_close(r->cs);
	sift_col_maint_tick(RelationGetRelid(r->index), dirty_rows);
}

void
sift_f1_units_pruned(const SiftColSource *src, SiftAggGranCounts *out)
{
	const SiftColCounters *c = sift_col_counters(src);

	out->pruned_zone += c->units_pruned - c->units_set;
	out->pruned_skip += c->units_set;
	out->point_rows += c->point_rows;
	out->vetted += c->rows_vetted - c->rows_log;
	out->log_vetted += c->rows_log;
}

static void
idx_pruned(void *impl, SiftAggGranCounts *out)
{
	const SiftF1Idx *r = impl;

	sift_f1_units_pruned(r->cs, out);
	out->pruned_zone += r->sel.units_skipped;
}

static const SiftSrcLayout *
sift_f1_idx_source_layout(const void *impl)
{
	return ((const SiftF1Idx *) impl)->lay;
}

static uint32
sift_f1_idx_nsb(void *impl)
{
	return sift_col_heap_sbs(((SiftF1Idx *) impl)->cs);
}

static void
sift_f1_idx_select(void *impl, const SiftFilter *keep)
{
	((SiftF1Idx *) impl)->sel.keep = keep;
}

static void
idx_begin(void *impl, uint32 sb_lo, uint32 sb_hi, const SiftSrcPrune *prune, int nprune)
{
	SiftF1Idx  *r = impl;
	SiftColPred preds[SIFT_SRCZONE_MAX];
	int			n = sift_srczone_preds(&r->zones, r->cxt, NULL, NULL, prune, nprune, preds);

	if (r->elems == NULL)
	{
		sift_col_begin_zones(r->cs, preds, n, r->zones.zone, r->zones.nzone, sb_lo, sb_hi);
		return;
	}
	if (r->zones.nzone + 1 > r->nzbuf)
	{
		r->nzbuf = r->zones.nzone + 1;
		r->zbuf = r->zbuf == NULL ? MemoryContextAlloc(r->cxt, r->nzbuf * sizeof(SiftColPrune)) : repalloc(r->zbuf, r->nzbuf * sizeof(SiftColPrune));
	}
	memcpy(r->zbuf, r->zones.zone, r->zones.nzone * sizeof(SiftColPrune));
	r->zbuf[r->zones.nzone] = *r->elems;
	sift_col_begin_zones(r->cs, preds, n, r->zbuf, r->zones.nzone + 1, sb_lo, sb_hi);
}

static void
idx_elems(void *impl, const SiftColPrune *z)
{
	((SiftF1Idx *) impl)->elems = z;
}

static bool
sift_f1_idx_next(void *impl, SiftSrcUnit *unit)
{
	SiftF1Idx  *r = impl;
	uint32		nrow;

	r->sel.compact = false;
	do
	{
		if (!sift_col_next(r->cs, &r->unit))
			return false;
		r->ugen++;
		nrow = r->unit.nrows;
	} while (r->sel.keep && !sift_srcsel_unit(&r->sel, &r->unit, &nrow));
	unit->sb = r->unit.sb;
	unit->nrow = nrow;
	unit->nsu = r->unit.nsu;
	unit->priv = r;
	return true;
}

static void
sift_f1_idx_live(void *impl, const SiftSrcUnit *unit, uint64 *bits)
{
	SiftF1Idx  *r = impl;

	sift_srcsel_live(&r->sel, &r->unit, bits);
}

static void
sift_f1_idx_vet(void *impl, const SiftSrcUnit *unit, uint64 *bits)
{
	SiftF1Idx  *r = impl;

	sift_srcsel_vet(&r->sel, r->cs, &r->unit, bits);
}

static bool
sift_f1_idx_vet_needed(void *impl, const SiftSrcUnit *unit)
{
	return sift_srcsel_vet_needed(&((SiftF1Idx *) impl)->unit);
}

/* rows ascend in the numbering the executor sees; those of a compacted unit are the idx-th rows of the unit as stored */
static void
sift_f1_idx_tids(void *impl, const SiftSrcUnit *unit, const uint32 *rows, int n, ItemPointerData *tids)
{
	SiftF1Idx  *r = impl;

	if (r->sel.compact)
	{
		uint32	   *ords = palloc(Max(n, 1) * sizeof(uint32));

		for (int i = 0; i < n; i++)
			ords[i] = r->sel.idx[rows[i]];
		sift_col_row_tids(&r->unit, ords, n, tids);
		pfree(ords);
	}
	else
		sift_col_row_tids(&r->unit, rows, n, tids);
}

/* ---- the reads ---- */

/* the dictionary of the wide leaf's rows (n of them) that a read returns: the entries of its distinct values */
static void
sift_f1_idx_wide_dict(SiftF1Idx *r, int leaf, SiftSrcWide *w, const SiftColVec *v, uint32 n)
{
	w->cxt = r->cxt;
	sift_srcwide_build(w, sift_col_def(r->cs, leaf), v, n);
	r->dict[leaf] = (SiftSrcDict) {(const void *) (uintptr_t) (UINT64CONST(0x7000000000000000) + ++r->wseq), w->nd, w->off, w->bytes};
}

/*
 * A wide leaf of the unit as a dictionary, made from its lanes by the first read of the leaf in the unit (the rows the executor
 * sees: those of a unit restricted to a match set are the kept ones) and shared by the reads after it, so that the executor's maps of the
 * dictionary are made once. A dictionary has an id of its own: the executor keeps what it derives by the id.
 */
static const SiftSrcWide *
wide_unit(SiftF1Idx *r, int leaf)
{
	SiftSrcWide *w = &r->wide[leaf];

	if (r->wgen[leaf] != r->ugen)
	{
		const SiftColDef *def = sift_col_def(r->cs, leaf);
		SiftColVec	v[SIFT_COL_MAX_LANES];

		for (int k = 0; k < sift_col_def_value_lanes(def); k++)
			sift_srcsel_read(&r->sel, &r->unit, leaf + k, &v[k]);
		sift_f1_idx_wide_dict(r, leaf, w, v, v[0].n);
		r->wgen[leaf] = r->ugen;
	}
	return w;
}

/* the codes of the rows `rows` (n of them; NULL: all the unit's) of a wide leaf, in the caller's storage */
static void
wide_fill(SiftF1Idx *r, int leaf, const uint32 *rows, int n, const SiftSrcBuf *buf, SiftSrcVec *vec)
{
	const SiftSrcWide *w = wide_unit(r, leaf);
	uint32	   *codes = buf->data;
	int			m = rows ? n : (int) w->n;

	for (int i = 0; i < m; i++)
	{
		uint32		row = rows ? rows[i] : (uint32) i;

		codes[i] = w->codes[row];
		buf->isnull[i] = w->isnull[row];
	}
	memset(codes + m, 0, SIFT_SRC_PAD * sizeof(uint32));
	*vec = (SiftSrcVec) {.data = codes,.isnull = w->has_null ? buf->isnull : NULL,.dict = &r->dict[leaf],.n = m};
}

/* A compacted unit of a match set (col/f1/src_sel.h): the kept rows only, which the engine reads by their positions, not by lane */
static void
read_selected(SiftF1Idx *r, int leaf, const SiftSrcBuf *buf, SiftSrcVec *vec)
{
	SiftColVec	v;

	sift_col_unit_lazy_dict(&r->unit, true);
	sift_srcsel_read(&r->sel, &r->unit, leaf, &v);
	sift_col_unit_lazy_dict(&r->unit, false);
	sift_srcsel_fill(&r->sel, &r->lay->leaf[leaf], &v, buf, &r->dict[leaf], vec);
}

/* the leaf decoded by the engine into the caller's storage, in the lane of the leaf's vector type */
static void
sift_f1_idx_read_into(void *impl, const SiftSrcUnit *unit, int leaf, const SiftSrcBuf *buf, SiftSrcVec *vec)
{
	SiftF1Idx  *r = impl;

	if (sift_f1_idx_wide(r, leaf))
		wide_fill(r, leaf, NULL, 0, buf, vec);
	else if (r->sel.compact)
		read_selected(r, leaf, buf, vec);
	else
		sift_srcsel_read_lane(&r->sel, &r->unit, leaf, &r->lay->leaf[leaf], buf, &r->dict[leaf], vec);
}

/* read_into over the reader's own buffers of the leaf: valid until the next read of the leaf or the next unit */
static void
sift_f1_idx_read(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcVec *vec)
{
	SiftF1Idx  *r = impl;
	SiftSrcLeafBuf *b = &r->buf[leaf];

	sift_srcsel_leaf_buf(r->cxt, b, sift_col_lane_n(&r->unit, leaf));
	sift_f1_idx_read_into(impl, unit, leaf, &(SiftSrcBuf) {b->data, b->isnull, b->ovf}, vec);
}

static bool
idx_dict_match(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *lut)
{
	return sift_col_unit_dict_match(&((SiftF1Idx *) impl)->unit, leaf, op, c, lut);
}

static bool
idx_filter_text(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, bool negate, uint64 *bits, bool *left)
{
	SiftF1Idx  *r = impl;

	if (r->sel.compact || !sift_col_unit_filter_inline_text(&r->unit, leaf, op, c, negate, bits))
		return false;
	*left = sift_srcsel_rows_left(bits, unit->nrow);
	return true;
}

static bool
idx_filter_types(void *impl, const SiftSrcUnit *unit, int leaf, uint32 types, uint64 *bits, bool *known)
{
	SiftF1Idx  *r = impl;
	const SiftSrcLeaf *l = &r->lay->leaf[leaf];

	*known = sift_srcsel_filter_types(&r->sel, r->cs, &r->unit, leaf, l->typid, l->astext, types, bits);
	return sift_srcsel_rows_left(bits, unit->nrow);
}

static int
idx_unit_rows(void *impl, const SiftSrcUnit *unit)
{
	SiftF1Idx  *r = impl;

	return r->sel.compact ? -1 : sift_f1_unit_rows(&r->unit);
}

static void
idx_zone(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcZone *z)
{
	const SiftF1Idx *r = impl;
	SiftColZone cz;

	sift_col_zone(&r->unit, leaf, &cz);
	*z = (SiftSrcZone) {.min = cz.min,.max = cz.max,.nvals = cz.nvals,.nnull = cz.nnull,.inexact = cz.has_ovf || cz.inline_vals || r->unit.in_wbuf};
}

static bool
idx_unit_head(void *impl, const SiftSrcUnit *unit, int leaf, bool desc, uint32 want, SiftCHeadEnt *out)
{
	SiftF1Idx  *r = impl;

	return !r->sel.compact && sift_f1_unit_head(&r->unit, leaf, desc, want, out);
}

static bool
idx_unit_agg(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcUnitAgg *agg)
{
	SiftF1Idx  *r = impl;

	return sift_f1_unit_agg(&r->unit, leaf, sift_col_def(r->cs, leaf), agg);
}

/* the memory of the last histogram or key presence of a unit, emptied for the next */
static MemoryContext
unit_cx(SiftF1Idx *r)
{
	if (r->hcx == NULL)
		r->hcx = sift_mem_allocset_create(r->cxt, "sift f1 histogram");
	MemoryContextReset(r->hcx);
	return r->hcx;
}

static bool
idx_unit_hist(void *impl, const SiftSrcUnit *unit, int dim, const SiftSrcRollupNeed *need, SiftSrcHist *h)
{
	SiftF1Idx  *r = impl;

	return sift_f1_unit_hist(&r->unit, dim, sift_col_def(r->cs, dim % SIFT_SRC_CAL), unit_cx(r), NULL, NULL, need, &r->hdict, h);
}

static bool
idx_unit_rollup(void *impl, const SiftSrcUnit *unit, int list, const SiftSrcRollupNeed *need, SiftSrcRollup *out)
{
	SiftF1Idx  *r = impl;

	return sift_f1_unit_rollup(&r->unit, list, unit_cx(r), NULL, NULL, need, r->rdict, out);
}

static void
idx_super(void *impl, bool on)
{
	sift_col_super(((SiftF1Idx *) impl)->cs, on);
}

static void
idx_split(void *impl, const SiftSrcUnit *unit)
{
	SiftF1Idx  *r = impl;

	sift_col_unit_split(r->cs, &r->unit);
}

static bool
idx_unit_except(void *impl, const SiftSrcUnit *unit, int leaf)
{
	return sift_col_unit_except(&((SiftF1Idx *) impl)->unit, leaf);
}

static bool
idx_unit_keeps_except(void *impl, const SiftSrcUnit *unit, int leaf)
{
	return sift_col_unit_keeps_except(&((SiftF1Idx *) impl)->unit, leaf);
}

static bool
idx_unit_presence(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcPresence *p)
{
	SiftF1Idx  *r = impl;

	return sift_f1_unit_presence(&r->unit, leaf, unit_cx(r), p);
}

static bool
idx_unit_hll(void *impl, const SiftSrcUnit *unit, int leaf, const uint8 **blob)
{
	return sift_col_unit_hll(&((SiftF1Idx *) impl)->unit, leaf, blob);
}

static bool
idx_unit_bridge(void *impl, const SiftSrcUnit *unit, const SiftTidBridge *bridge)
{
	return sift_col_unit_bridge_may(&((SiftF1Idx *) impl)->unit, bridge);
}

static const void *
idx_unit_seg(void *impl, const SiftSrcUnit *unit)
{
	SiftColSegment *seg;
	uint32		u;

	return sift_col_unit_stored(&((SiftF1Idx *) impl)->unit, &seg, &u) ? seg : NULL;
}

static bool
idx_seg_count(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *rows)
{
	SiftF1Idx  *r = impl;

	return !r->sel.compact && sift_col_unit_seg_count(&r->unit, leaf, op, c, rows);
}

static bool
idx_seg_elem_count(void *impl, const SiftSrcUnit *unit, const SiftColPred *p, uint64 *rows)
{
	SiftF1Idx  *r = impl;

	return !r->sel.compact && sift_col_unit_seg_elems(&r->unit, p, rows);
}

static bool
idx_seg_range_count(void *impl, const SiftSrcUnit *unit, int leaf, const SiftColRange *range, MemoryContext cx, uint64 *rows, Bitmapset **read)
{
	SiftF1Idx  *r = impl;

	return !r->sel.compact && sift_col_unit_seg_range(&r->unit, leaf, range, cx, rows, read);
}

static bool
idx_seg_hist(void *impl, const SiftSrcUnit *unit, int dim, SiftSrcHist *h)
{
	SiftF1Idx  *r = impl;

	return !r->sel.compact && sift_f1_seg_hist(&r->unit, dim, NULL, h);
}

const SiftF1ReaderOps sift_f1_idx_reader = {
	.layout = sift_f1_idx_layout,
	.stats = sift_f1_idx_stats,
	.preagg = sift_f1_idx_preagg,
	.key_leaf = sift_f1_idx_key_leaf,
	.open = idx_open,
	.view_size = idx_view_size,
	.view_export = idx_view_export,
	.close = sift_f1_idx_close,
	.pruned = idx_pruned,
	.source_layout = sift_f1_idx_source_layout,
	.nsb = sift_f1_idx_nsb,
	.select = sift_f1_idx_select,
	.begin = idx_begin,
	.elems = idx_elems,
	.next = sift_f1_idx_next,
	.zone = idx_zone,
	.live = sift_f1_idx_live,
	.vet_needed = sift_f1_idx_vet_needed,
	.vet = sift_f1_idx_vet,
	.filter_types = idx_filter_types,
	.read = sift_f1_idx_read,
	.dict_match = idx_dict_match,
	.filter_text = idx_filter_text,
	.tids = sift_f1_idx_tids,
	.unit_head = idx_unit_head,
	.unit_rows = idx_unit_rows,
	.unit_agg = idx_unit_agg,
	.unit_hist = idx_unit_hist,
	.unit_rollup = idx_unit_rollup,
	.unit_presence = idx_unit_presence,
	.unit_seg = idx_unit_seg,
	.seg_count = idx_seg_count,
	.seg_elem_count = idx_seg_elem_count,
	.seg_range_count = idx_seg_range_count,
	.super = idx_super,
	.split = idx_split,
	.unit_except = idx_unit_except,
	.unit_keeps_except = idx_unit_keeps_except,
	.seg_hist = idx_seg_hist,
	.unit_hll = idx_unit_hll,
	.unit_bridge = idx_unit_bridge
};
