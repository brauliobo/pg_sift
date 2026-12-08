#include "core/host.h"

#include "access/transam.h"
#include "commands/vacuum.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"

#include "col/f2/compact/adopt.h"
#include "col/f2/compact/dead.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/compact/merge.h"
#include "col/f2/compact/par.h"
#include "col/f2/compact/reorder.h"
#include "col/f2/compact/wide.h"
#include "col/f2/part/idx.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "col/f2/del/delete.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/dv_join.h"
#include "col/f2/key_sig.h"
#include "col/f2/kll/kll.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/proj/proj.h"
#include "col/f2/store/store.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/crash_point.h"
#include "core/f2/col_delta_anchor.h"
#include "core/f2/gate.h"
#include "core/maint/pace.h"
#include "core/page_io.h"
#include "core/visibility/visibility.h"
#include "core/wal_conflict.h"
#include "core/xid_cache.h"

const SiftCompactFold *sift_compact_fold = NULL;

/* The rows of the inputs are written as a part when the compaction holds this share of its budget (a half), and the merged dictionaries of the string columns take at most this share of it (an eighth) */
#define SIFT_COMPACT_FLUSH_SHARE	2
#define SIFT_COMPACT_PROBE_ROWS	1024	/* the rows a row of the inputs is first measured on */
#define SIFT_COMPACT_DICT_SHARE		8

typedef enum Inserter
{
	INS_KEEP,
	INS_FREEZE,
	INS_DROP
} Inserter;

static Inserter
inserter_of(uint32 xmin, SiftXidHorizonCache *hc, FullTransactionId *stripped)
{
	if (!TransactionIdIsNormal(xmin))
		return INS_FREEZE;
	switch (sift_xid_horizon_status(hc, xmin))
	{
		case SIFT_H_COMMITTED_OLD:
			*stripped = sift_fxid_max(*stripped, sift_xid_fxid_at(hc->next, xmin));
			return INS_FREEZE;
		case SIFT_H_ABORTED:
			return INS_DROP;
		default:
			return INS_KEEP;
	}
}

typedef struct Sink
{
	Relation	rel;
	uint32		part_id;
	uint16		level;
	uint16		out_level;
	const SiftPartSpec *spec;
	const SiftDictMerge *dm;
	const SiftPartDicts *adopt;
	SiftMemTracker *mem;
	Size		flush_bytes;
	bool		cut_deferred;
	Size		row_bytes;		/* the bytes a row of the inputs takes in a row buffer, as the last slice (or measure_row) measured it; 0 before the first */
	bool		split;
	const SiftCompactCut *cut;
	bool		bounds_hold;
	FullTransactionId horizon;
	bool		folding;		/* the compaction folds column-delta records: its outputs stay as written, joining them left the chain unfolded */
	bool		keep_dead;
	SiftEpochSink es;
	SiftPartDesc *out, **out_track;
	int			nout, cap, *nout_track;
	SiftCompactResult *res;
	SiftCompactReorder *reorder;
	MemoryContext cx;
} Sink;

static SiftRowBuf *
sink_new_rb(void *ctx, const SiftPartSpec *spec)
{
	Sink	   *s = ctx;
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	SiftRowBuf *rb = sift_rowbuf_new(spec);

	MemoryContextSwitchTo(old);
	return rb;
}

static SiftRowBuf *
sink_slot_rb(Sink *s, int b)
{
	SiftEpochSinkSlot *sl = &s->es.items[b];

	if (sl->rb == NULL)
		sl->rb = sink_new_rb(s, s->spec);
	return sl->rb;
}

#ifdef SIFT_TESTING
int			sift_test_compact_delete = 0;
#endif

static SiftPartDesc write_side(Relation rel, uint32 part_id, uint16 level, SiftRowBuf *rb, const SiftPartSpec *spec, const SiftDictMerge *dm, uint32 tier, const SiftPartDicts *adopt, SiftPreaggShare *preagg, SiftCompactResult *res);

static void
join_open(Sink *s, int b)
{
	SiftEpochSinkSlot *sl = &s->es.items[b];
	int			first = sl->join_count > 1 ? sl->join_slots[1] : -1;

	if (sl->join_count > 1)
		sift_compact_join_outputs(s->rel, s->part_id, s->out, sl->join_slots, sl->join_count, s->spec, s->cut, s->bounds_hold, s->horizon, s->res);
	sl->join_count = 0;
	sl->join_bytes = 0;
	if (first >= 0 && s->out[first].nrows == 0)
		sift_compact_drop_dead_outputs(s->out, &s->nout, first, &s->es);
	*s->nout_track = s->nout;
}

static void
sink_output(Sink *s, int b, SiftPartDesc d)
{
	SiftEpochSinkSlot *sl = &s->es.items[b];

	if (sl->join_count == SIFT_EPOCH_JOIN_MAX || sl->join_bytes + d.nbytes >= SIFT_COMPACT_FLOOR_BYTES)
		join_open(s, b);
	if (s->nout == s->cap)
	{
		s->cap = Max(8, s->cap * 2);
		*s->out_track = s->out = s->out != NULL ? repalloc(s->out, s->cap * sizeof(SiftPartDesc)) : MemoryContextAlloc(s->cx, s->cap * sizeof(SiftPartDesc));
	}
	if (!s->folding && d.nbytes < SIFT_COMPACT_FLOOR_BYTES)
	{
		sl->join_slots[sl->join_count++] = s->nout;
		sl->join_bytes += d.nbytes;
	}
	s->out[s->nout++] = d;
	*s->nout_track = s->nout;
}

/* At the last level, a budget cut is consolidated even if it compresses to a small part. */
static void
sink_flush(Sink *s, int b, bool whole)
{
	SiftEpochSinkSlot *sl = &s->es.items[b];
	MemoryContext scratch = sift_mem_allocset_create(s->cx, "sift compact output");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	uint32		flags = (s->split ? sift_epoch_part_flag(s->cut, sl->epoch_id) : 0) |
		(whole && s->out_level >= SIFT_MAX_PART_LEVEL ? SIFT_PART_FLAG_BUILT : 0);
	SiftPartDesc d = write_side(s->rel, s->part_id, s->out_level, sl->rb, s->spec, s->dm, flags, s->adopt, &sl->preagg, s->res);
	Size		freed = MemoryContextMemAllocated(sl->rb->cx, true) + MemoryContextMemAllocated(scratch, true);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	s->res->rows_out += sl->rb->n;
	sift_rowbuf_free(sl->rb);
	sl->rb = NULL;
	sift_mem_release_os(freed);
	sift_f2_pace_pay();
	sink_output(s, b, d);
}

static bool
side_at_cap(const SiftRowBuf *rb, int extra_rows)
{
	return rb != NULL && rb->n > 0 && sift_rowbuf_at_cap(rb, extra_rows);
}

static bool
sink_any_at_cap(const Sink *s, int extra_rows)
{
	for (int b = 0; b < s->es.nbuckets; b++)
		if (side_at_cap(s->es.items[b].rb, extra_rows))
			return true;
	return false;
}

static bool
row_fits_elems(const SiftRowBuf *dst, const SiftRowBuf *src, int r, uint32 max_elems)
{
	for (int gi = 0; gi < dst->ngroups; gi++)
	{
		int			g = dst->groups[gi];
		if ((uint64) dst->nelem[g] + (src->estart[g][r + 1] - src->estart[g][r]) > max_elems)
			return false;
	}
	return true;
}

/*
 * An overlapping cut can wait between granules, where the merge can switch inputs.
 * Before decoding a granule, leave room in the full budget for its rows and their copy into the output buffer,
 * and flush before any side exceeds the row buffer's row or element cap.
 */
static void
sink_flush_due(Sink *s, Size least_held, const SiftCompactMerge *merge, Size incoming, int incoming_rows)
{
	s->cut_deferred = false;
	if (s->reorder != NULL)
		return;
	for (int b = 0; b < s->es.nbuckets; b++)
		if (side_at_cap(s->es.items[b].rb, incoming_rows))
			sink_flush(s, b, true);
	for (Size used; ((used = sift_mem_used(s->mem)) >= s->flush_bytes ||
					 used + 2 * incoming >= s->mem->budget) && sift_epoch_sink_held(&s->es) >= least_held;)
	{
		int			b = sift_epoch_sink_largest(&s->es);

		if (b < 0)
			return;
		s->cut_deferred = merge != NULL && used < s->mem->budget && sift_compact_merge_under(merge, s->es.items[b].rb);
		if (s->cut_deferred)
			return;
		sink_flush(s, b, true);
	}
}

typedef struct GranuleRows
{
	DeadBits	dead;
	uint64	   *settled;
	uint32		granule;
	uint32		row0;			/* the row of the granule the first row of the slice is */
	SiftXidHorizonCache *hc;
	SiftCompactResult *res;
	Relation	rel;
	SiftExtVec	wide;			/* the extents of the wide values of the rows dropped */
	bool		keep_dead;
} GranuleRows;

static bool
row_goes(SiftRowBuf *one, int r, void *arg)
{
	GranuleRows *gr = arg;
	Inserter	ins = inserter_of(one->xmin[r], gr->hc, &gr->res->stripped);

	gr->res->rows_in++;
	if (!gr->keep_dead && sift_compact_bits_dead(gr->dead, gr->granule, (uint16) (gr->row0 + r)))
		gr->res->dead_dropped++;
	else if (!gr->keep_dead && ins == INS_DROP)
		gr->res->aborted_dropped++;
	else
	{
		if (ins == INS_DROP)
			gr->settled[(gr->row0 + r) >> 6] |= UINT64CONST(1) << ((gr->row0 + r) & 63);
		if (ins != INS_KEEP)
		{
			gr->res->frozen += TransactionIdIsNormal(one->xmin[r]);
			one->xmin[r] = FrozenTransactionId;
			one->cmin[r] = 0;
		}
		one->subxid[r] = 0;
		return false;
	}
	sift_compact_drop_row_wide(gr->rel, one, r, &gr->wide);
	return true;
}

static void
sink_take(Sink *sink, SiftRowBuf *one)
{
	if (sink->reorder != NULL)
		sift_compact_reorder_add(sink->reorder, one);
	else if (!sink->split && one->n > 0 && sink_slot_rb(sink, 0)->n == 0)
	{
		sift_rowbuf_free(sink->es.items[0].rb);
		sink->es.items[0].rb = one;
		return;
	}
	else
	{
		int			max_rows = sift_rowbuf_row_cap();
		uint32		max_elems = sift_rowbuf_elem_cap();

		for (int r = 0; r < one->n; r++)
		{
			int64		ep = sink->split ? sift_epoch_of_row(sink->cut, sink->spec, one, r) : 0;
			int			b = sift_epoch_sink_ensure(&sink->es, ep);
			SiftRowBuf *dst = sink_slot_rb(sink, b);

			if (dst->n > 0 && (dst->n >= max_rows || !row_fits_elems(dst, one, r, max_elems)))
			{
				sink_flush(sink, b, true);
				dst = sink_slot_rb(sink, b);
			}
			sift_rowbuf_copy_row(dst, one, r, one->xmin[r], one->cmin[r], 0);
		}
	}
	sift_rowbuf_free(one);
}

/* A granule whose rows take no more than the flush share (as the last slice measured a row) is read whole, so that the parts are written in whole granules of the inputs; a larger one is */
static bool
granule_sliced(const Sink *s, int nrows)
{
	return (Size) nrows * s->row_bytes > s->flush_bytes;
}

static Size
buffer_row_bytes(const SiftRowBuf *rb)
{
	return rb->row_slot_bytes + (rb->mem_bytes - (Size) rb->max * rb->row_slot_bytes) / Max(rb->n, 1);
}

static void
measure_row(Sink *s, const SiftGranuleView *v, const SiftRowVer *vers, const SiftCodeMap *code_map, const SiftColRemap *remap)
{
	SiftRowBuf *probe = sift_rowbuf_new(s->spec);

	sift_rowbuf_add_granule_mapped(probe, v, vers, s->spec, code_map, remap, 0, Min(v->hdr->nrows, SIFT_COMPACT_PROBE_ROWS));
	s->row_bytes = buffer_row_bytes(probe);
	sift_rowbuf_free(probe);
}

/* A deferred slice can occupy both its decoded buffer and the merge buffer. */
static int
slice_rows(Sink *s, int nrows, int left)
{
	Size		held = sift_epoch_sink_held(&s->es);
	int			row_cap = sift_rowbuf_row_cap();

	if (!s->cut_deferred && !granule_sliced(s, nrows))
		return Min(left, row_cap);
	Size		used = sift_mem_used(s->mem);
	Size		limit = s->cut_deferred ? s->mem->budget : s->flush_bytes;
	Size		room = used < limit ? limit - used : 0;

	if (s->cut_deferred)
		room /= 2;
	else if (held < s->flush_bytes / 2)
	{
		Size		need = s->flush_bytes / 2 - held + s->row_bytes;
		Size		cap = Max(need, used < s->mem->budget ? (s->mem->budget - used) / 2 : 0);
		uint64		seen = s->res->rows_in,
					drop = s->res->dead_dropped + s->res->aborted_dropped,
					live = seen > drop ? seen - drop : 0;

		/* Scale by the live ratio so dropped dead rows do not shrink slices geometrically. */
		if (drop > 0 && seen > 0)
			need = (live == 0 || (double) need * seen >= (double) cap * live) ? cap : Min(cap, (Size) ((double) need * seen / live) + s->row_bytes);
		room = Max(room, need);
	}
	return Min(row_cap, (int) Min((Size) left, Max(room / s->row_bytes, 1)));
}

static void
add_slice(Sink *sink, const SiftGranuleView *v, const SiftRowVer *vers, int r0, int r1, const SiftCodeMap *code_map, const SiftColRemap *remap, uint64 part_gen, void *fold,
		  GranuleRows *gr, SiftCompactMerge *merge, int input, SiftExtent **rel_ext, int *nrel)
{
	MemoryContext old = MemoryContextSwitchTo(sink->cx);
	SiftRowBuf *one = sift_rowbuf_new(sink->spec);

	MemoryContextSwitchTo(old);
	sift_rowbuf_add_granule_mapped(one, v, vers, sink->spec, code_map, remap, r0, r1);
	if (remap != NULL)
		sift_compact_drop_cols_wide(gr->rel, v, remap, r0, r1, rel_ext, nrel);
	if (fold != NULL)
		sift_compact_fold->apply(fold, part_gen, gr->granule, (uint32) r0, one, rel_ext, nrel);
	sink->row_bytes = buffer_row_bytes(one);
	gr->row0 = (uint32) r0;
	(void) sift_rowbuf_drop_if(one, row_goes, gr);
	sift_ext_vec_drain(&gr->wide, rel_ext, nrel);
	sift_compact_merge_read(merge, input, one);
	sink_take(sink, one);
}

typedef struct CompactIn
{
	SiftPartDesc d;
	SiftPart   *part;
	MemoryContext cx;
	SiftGranuleDesc *dir;
	uint32		ngranules;
	uint32		g_lo;			/* the granules [g_lo, g_hi) are the ones this compaction reads of the part: all, but for a slice of a compaction of several participants */
	uint32		g_hi;
	uint16	   *grows;
	SiftCompactDead dead;
	const SiftColRemap *remap;
	bool		share;			/* a share of a parallel compaction: the leader releases the blocks of the part */
} CompactIn;

static bool
add_part_rows(Relation rel, CompactIn *in, Sink *sink, const SiftCodeMap *code_map, SiftXidHorizonCache *hc, void *fold,
			  SiftCompactMerge *merge, int input, SiftExtent **rel_ext, int *nrel, MemoryContext granule_cx)
{
	SiftPart   *part = in->part;

	for (uint32 g = in->g_lo; g < in->g_hi && sift_compact_merge_next(merge) == input; in->g_lo = ++g)
	{
		const SiftGranuleDesc *gd = &in->dir[g];
		const Size incoming = (Size) gd->nrows * sink->row_bytes;
		GranuleRows gr = {.dead = in->dead.settled,.granule = g,.hc = hc,.res = sink->res,.rel = rel,.keep_dead = sink->keep_dead};
		if (sink->keep_dead && (in->d.flags & SIFT_PART_FLAG_UNFROZEN) != 0)
			gr.settled = sift_compact_settled_gran(&in->dead, in->ngranules, g, gd->nrows);
		MemoryContext old = MemoryContextSwitchTo(granule_cx);
		Size		least_held = 0;

		sift_vacuum_delay_point();
		sift_f2_pace_pay();
		if ((incoming > 0 && incoming <= sink->flush_bytes) || sink_any_at_cap(sink, gd->nrows))
			sink_flush_due(sink, 1, merge, incoming, gd->nrows);
		char	   *rec = palloc_extended(gd->data_len, MCXT_ALLOC_HUGE);

		sift_part_read_granule_into(rel, part, g, NULL, gd, rec);
		SiftGranuleView v = sift_granule_open_part(rel, part, rec, gd->data_len, gd);
		SiftRowVer *vers = sift_part_read_vers(rel, part, in->dir, g);

		for (int r0 = 0, r1; r0 < v.hdr->nrows; r0 = r1)
		{
			if (sink->row_bytes == 0)
				measure_row(sink, &v, vers, code_map, in->remap);
			r1 = r0 + slice_rows(sink, v.hdr->nrows, v.hdr->nrows - r0);
			add_slice(sink, &v, vers, r0, r1, code_map, in->remap, in->d.part_gen, fold, &gr, merge, input, rel_ext, nrel);
			least_held = granule_sliced(sink, v.hdr->nrows) ? sink->flush_bytes / 2 : 0;
			if (r1 < v.hdr->nrows)
				sink_flush_due(sink, least_held, NULL, 0, 0);
		}
		MemoryContextSwitchTo(old);
		Size freed = granule_cx->mem_allocated - SIFT_MEM_INIT_BLOCK;

		MemoryContextReset(granule_cx);
		sift_mem_release_os(freed);
		merge->done[input] = g + 1 == in->g_hi;
		sink_flush_due(sink, least_held, merge, 0, 0);
	}
	merge->done[input] = in->g_lo == in->g_hi;
	if (merge->done[input] && !in->share)
		sift_compact_release_part(part, rel_ext, nrel);
	return merge->done[input];
}

static uint32
part_granules(Relation rel, const SiftPartDesc *d, uint32 part_id)
{
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift compact written part");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	uint32		n = sift_part_open(rel, d->header_blk, d->part_gen, part_id)->hdr.ngranules;

	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return n;
}

/* MEM[MEM-COL-10]: f2 compact write_side scratch (avoid leaking SiftPart in caller ctx) */
static SiftPartDesc
write_side(Relation rel, uint32 part_id, uint16 out_level, SiftRowBuf *rb, const SiftPartSpec *spec, const SiftDictMerge *dm, uint32 tier, const SiftPartDicts *adopt, SiftPreaggShare *preagg, SiftCompactResult *res)
{
	SiftColIn  *cols = palloc(Max(spec->ncols, 1) * sizeof(SiftColIn));
	SiftRows	r;
	SiftPartDesc d;
	uint64		gen = sift_manifest_new_gen(rel, 1);

	SiftCompressTier out_tier = out_level >= SIFT_MAX_PART_LEVEL ? SIFT_TIER_COLD_L2 : SIFT_TIER_WARM_L1;

	sift_rowbuf_sort(rb, spec);
	sift_rowbuf_cluster(rb, spec, out_tier);
	r = sift_rowbuf_rows(rb, cols, spec);
	sift_dict_merge_finish(dm, rb, cols, res);
	r.part_flags = tier;
	r.adopt_dicts = adopt;
	r.preagg_share = preagg;
	r.bulk_tail = true;
	d = sift_part_write_rows(rel, part_id, gen, out_level, out_tier, &r);
	res->new_gen = res->new_gen == 0 ? gen : res->new_gen;
	res->granules_written += part_granules(rel, &d, part_id);
	res->bytes_out += d.nbytes;
	return d;
}

static CompactIn *
read_inputs(Relation rel, uint64 part_id, const SiftPartDesc *parts, int nparts, const uint64 *gens, int ngens, SiftXidHorizonCache *hc)
{
	CompactIn  *in = palloc0(Max(ngens, 1) * sizeof(CompactIn));
	const SiftF2Store *store = sift_f2_store_open(rel);
	SiftPartGenIndex by_gen;

	sift_part_gen_idx_init(&by_gen, parts, nparts);
	for (int i = 0; i < ngens; i++)
	{
		const SiftPartDesc *found = sift_part_gen_idx_find(&by_gen, gens[i]);
		MemoryContext icx;
		SiftPart   *part;
		SiftGranuleDesc *dir;

		if (found == NULL)
			ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift: partition %llu has no part of generation %llu", (unsigned long long) part_id, (unsigned long long) gens[i])));
		part = sift_compact_open_input(rel, found, (uint32) part_id, &icx);
		dir = sift_part_granule_dir(rel, part);
		in[i].d = *found;
		in[i].ngranules = in[i].g_hi = part->hdr.ngranules;
		in[i].grows = palloc(Max(in[i].ngranules, 1) * sizeof(uint16));
		for (uint32 g = 0; g < in[i].ngranules; g++)
			in[i].grows[g] = dir[g].nrows;
		pfree(dir);
		if (store->host->build_col_remap != NULL)
			in[i].remap = store->host->build_col_remap(store, rel, part, CurrentMemoryContext);
		MemoryContextDelete(icx);
		in[i].dead = sift_compact_bits_of(rel, found, in[i].ngranules, in[i].grows, hc);
	}
	sift_part_gen_idx_free(&by_gen);
	return in;
}

static bool
folds_any(void *fold, const SiftPartDesc **at, int n)
{
	for (int i = 0; fold != NULL && i < n; i++)
		if (sift_compact_fold->folds_part(fold, at[i]->part_gen))
			return true;
	return false;
}

/* The rows read and the outputs written by the participants of a VACUUM (PARALLEL n), each a share of the granules of the inputs (compact/par.c); the blocks of the inputs are given back as those of a serial compaction are */
static SiftCompactParResult
par_written(Relation rel, uint64 part_id, const CompactIn *in, const int *order, int ngens, const SiftCompactCut *cut, bool bounds_hold, SiftXidHorizonCache *hc, SiftCompactResult *res, SiftExtent **rel_ext, int *nrel,
			SiftPartDesc **out, int *nout)
{
	SiftPartDesc *descs = palloc(Max(ngens, 1) * sizeof(SiftPartDesc));
	uint32	   *granules = palloc(Max(ngens, 1) * sizeof(uint32));
	SiftCompactParResult par;

	for (int i = 0; i < ngens; i++)
	{
		descs[i] = in[order[i]].d;
		granules[i] = in[order[i]].ngranules;
	}
	par = sift_compact_par_write(rel, part_id, descs, granules, ngens, cut, bounds_hold, hc->horizon, res, rel_ext, nrel, out, nout);
	if (par == SIFT_COMPACT_PAR_UNSETTLED)
	{
		sift_compact_release_outputs(rel, part_id, *out, *nout);
		*out = NULL;
		*nout = 0;
	}
	for (int i = 0; par == SIFT_COMPACT_PAR_DONE && i < ngens; i++)
	{
		MemoryContext icx;

		sift_compact_release_part(sift_compact_open_input(rel, &in[i].d, (uint32) part_id, &icx), rel_ext, nrel);
		MemoryContextDelete(icx);
	}
	pfree(descs);
	pfree(granules);
	return par;
}

static bool
write_outputs(Relation rel, uint64 part_id, CompactIn *in, int ngens, const SiftPartSpec *spec, const SiftCompactCut *cut, bool bounds_hold, bool join_only, bool slice, bool keep_level,
			  bool keep_dead, SiftXidHorizonCache *hc, void *fold, uint64 slack, SiftCompactResult *res, SiftExtent **rel_ext, int *nrel, SiftMemTracker *mem, SiftPartDesc **out, int *nout,
			  bool *did_join)
{
	const SiftPartDesc **at = palloc(Max(ngens, 1) * sizeof(SiftPartDesc *));
	SiftDictMerge *dm;
	SiftPartSpec mspec;
	Sink		sink;
	SiftPartDesc joined;
	bool		split = sift_epoch_cut_splits(cut, spec);
	uint16		level = 0, out_level;
	uint64		total_rows = 0;
	const SiftPartDicts *adopt = NULL;
	MemoryContext granule_cx;
	int			dominant = -1, live = 0;
	const SiftColRemap **remap = palloc0(Max(ngens, 1) * sizeof(SiftColRemap *));
	SiftPart  **opened;
	SiftCompactDead *deads;
	bool		reorder,
				mapped = false;
	SiftCompactParResult par;
	SiftCompactMerge *merge;

	if (did_join != NULL)
		*did_join = false;
	for (int i = 0; i < ngens; i++)
	{
		at[i] = &in[i].d;
		remap[i] = in[i].remap;
		level = Max(level, at[i]->level);
		mapped |= remap[i] != NULL;
	}
	out_level = keep_level ? level : Min(level + 1, SIFT_MAX_PART_LEVEL);
	res->nparts_in = ngens;
	reorder = !slice && !join_only && sift_compact_should_reorder(at, ngens);
	if (!sift_list_lookup_option(rel) && !reorder && !slice && !mapped && !folds_any(fold, at, ngens) &&
		sift_compact_join_parts_at_level(rel, part_id, at, ngens, spec, cut, bounds_hold, hc->horizon, keep_level, rel_ext, nrel, res, &joined))
	{
		*out = memcpy(palloc(sizeof(SiftPartDesc)), &joined, sizeof(SiftPartDesc));
		*nout = 1;
		if (did_join != NULL)
			*did_join = true;
		return true;
	}
	if (join_only)
	{
		*nout = 0;
		return true;
	}
	for (int i = 0; i < ngens; i++)
		if (in[i].dead.unsettled)
			return false;
	if (!sift_list_lookup_option(rel) && !keep_dead && !reorder && !slice && !mapped && !folds_any(fold, at, ngens) && out_level >= SIFT_MAX_PART_LEVEL &&
		(spec->nsort == 0 || sift_compact_hybrid_parts_disjoint(at, ngens)) &&
		(par = par_written(rel, part_id, in, sift_compact_key_order(at, ngens), ngens, cut, bounds_hold, hc, res, rel_ext, nrel, out, nout)) != SIFT_COMPACT_PAR_OFF)
		return par == SIFT_COMPACT_PAR_DONE;
	opened = palloc0(Max(ngens, 1) * sizeof(SiftPart *));
	deads = palloc(Max(ngens, 1) * sizeof(SiftCompactDead));
	for (int i = 0; i < ngens; i++)
		deads[i] = in[i].dead;
	if (!sift_list_lookup_option(rel) && !keep_dead && !slice && !mapped && !folds_any(fold, at, ngens) && out_level >= SIFT_MAX_PART_LEVEL &&
		sift_compact_hybrid_write(rel, part_id, at, opened, remap, deads, ngens, spec, cut, bounds_hold, hc, slack, mem, res, rel_ext, nrel, out, nout))
		return true;
	for (int i = 0; i < ngens; i++)
	{
		res->stripped = sift_fxid_max(res->stripped, in[i].dead.stripped);
		total_rows += at[i]->nrows;
	}
	for (int i = 0; i < ngens; i++)
		if (remap[i] == NULL && at[i]->nrows * 10 >= total_rows * 6)
			dominant = i;
	if (dominant >= 0)
		adopt = sift_part_codec_dicts(rel, opened[dominant] = in[dominant].part = sift_compact_open_input(rel, at[dominant], (uint32) part_id, &in[dominant].cx));
	dm = sift_dict_merge_plan_from(rel, (uint32) part_id, at, opened, ngens, spec, fold != NULL ? sift_compact_fold->folded_leaves(fold) : NULL, remap, mem->budget / SIFT_COMPACT_DICT_SHARE);
	mspec = sift_dict_merge_spec(dm, spec);
	for (int i = 0; i < ngens; i++)
		if (remap[i] != NULL && remap[i]->incomplete)
			mspec.col_ids = sift_f2_unnamed_path_ids(sift_f2_store_open(rel));
	sink = (Sink) {.rel = rel,.part_id = (uint32) part_id,.level = level,.out_level = out_level,.spec = &mspec,.dm = dm,.adopt = adopt,.mem = mem,.flush_bytes = mem->budget / SIFT_COMPACT_FLUSH_SHARE,.split = split,.cut = cut,.bounds_hold = bounds_hold,.horizon = hc->horizon,.folding = folds_any(fold, at, ngens),.keep_dead = keep_dead,
		.out_track = out,.nout_track = nout,.res = res,.cx = CurrentMemoryContext};
	sift_epoch_sink_init(&sink.es, sink.cx, slack);
	if (!split)
		(void) sink_slot_rb(&sink, sift_epoch_sink_ensure(&sink.es, 0));
	if (reorder)
		sink.reorder = sift_compact_reorder_begin(&mspec, mem->budget / 4);
	merge = sift_compact_merge_begin(at, ngens, reorder);
	granule_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compact granule");
	for (int i; (i = sift_compact_merge_next(merge)) >= 0;)
	{
		CompactIn  *c = &in[i];

		if (c->dir == NULL)
		{
			if (c->part == NULL)
				c->part = sift_compact_open_input(rel, at[i], (uint32) part_id, &c->cx);
			MemoryContext old = MemoryContextSwitchTo(c->cx);

			c->dir = sift_part_granule_dir(rel, c->part);
			MemoryContextSwitchTo(old);
		}
		if (add_part_rows(rel, c, &sink, &dm->map[i * dm->ncols], hc, fold, merge, i, rel_ext, nrel, granule_cx) && i != dominant)
			MemoryContextDelete(c->cx);
	}
	MemoryContextDelete(granule_cx);
	if (reorder)
	{
		sift_compact_reorder_sort(sink.reorder);
		while (sift_compact_reorder_next(sink.reorder, &sink.es, cut, sink_new_rb, &sink))
		{
			if (sift_epoch_sink_held(&sink.es) >= sink.flush_bytes)
			{
				int			b = sift_epoch_sink_largest(&sink.es);

				if (b >= 0)
					sink_flush(&sink, b, true);
			}
			for (int b = 0; b < sink.es.nbuckets; b++)
				if (side_at_cap(sink.es.items[b].rb, 0))
					sink_flush(&sink, b, true);
		}
		sift_compact_reorder_end(sink.reorder);
	}
	for (int b = 0; b < sink.es.nbuckets; b++)
	{
		if (sink.es.items[b].rb != NULL && sink.es.items[b].rb->n > 0)
			sink_flush(&sink, b, true);
		join_open(&sink, b);
		if (sink.es.items[b].rb != NULL)
			sift_rowbuf_free(sink.es.items[b].rb);
	}
	if (dominant >= 0)
		MemoryContextDelete(in[dominant].cx);
	for (int i = 0; i < sink.nout; i++)
		if (sink.out[i].nrows > 0)
			sink.out[live++] = sink.out[i];
	*out = sink.out;
	*nout = live;
	return true;
}

/* A share publishes only when all of its outputs fit in its slot. */
SiftCompactParResult
sift_compact_write_slice(Relation rel, uint64 part_id, const SiftPartSpec *spec, const SiftPartDesc *in, int nin, const uint32 *lo, const uint32 *hi, const SiftCompactCut *cut, bool bounds_hold,
						 FullTransactionId horizon, int nparticipants, SiftCompactResult *res, SiftExtVec *wide, SiftPartDesc *out, int out_cap, int *nout)
{
	SiftMemTracker mem;
	MemoryContext old;
	SiftXidHorizonCache hc;
	SiftExtent *rel_ext;
	SiftPartDesc *written = NULL;
	uint64	   *gens = palloc(nin * sizeof(uint64));
	CompactIn  *ci;
	int			nrel = 0;
	SiftCompactParResult result;

	for (int i = 0; i < nin; i++)
		gens[i] = in[i].part_gen;
	sift_host_pin_heap();
	sift_mem_init_sub(&mem, "f2_compact", sift_mem_allocset_create(CurrentMemoryContext, "f2_compact"), true, sift_maint_worker_budget_bytes(2 * nparticipants, 1));
	old = MemoryContextSwitchTo(mem.root_cx);
	memset(res, 0, sizeof(*res));
	sift_xid_horizon_init(&hc, horizon);
	rel_ext = palloc(sizeof(SiftExtent));
	ci = read_inputs(rel, part_id, in, nin, gens, nin, &hc);
	for (int i = 0; i < nin; i++)
		ci[i] = (CompactIn) {.d = ci[i].d,.part = ci[i].part,.dir = ci[i].dir,.ngranules = ci[i].ngranules,.dead = ci[i].dead,.cx = ci[i].cx,.g_lo = lo[i],.g_hi = hi[i],.share = true};
	result = write_outputs(rel, part_id, ci, nin, spec, cut, bounds_hold, false, true, false, false, &hc, NULL, SIFT_PAG_BUDGET_SLACK, res, &rel_ext, &nrel, &mem, &written, nout, NULL) ? SIFT_COMPACT_PAR_DONE : SIFT_COMPACT_PAR_UNSETTLED;
	if (*nout > out_cap)
	{
		sift_compact_release_outputs(rel, part_id, written, *nout);
		*nout = 0;
		result = SIFT_COMPACT_PAR_OFF;
	}
	if (*nout > 0)
		memcpy(out, written, *nout * sizeof(SiftPartDesc));
	MemoryContextSwitchTo(old);
	for (int i = 0; result == SIFT_COMPACT_PAR_DONE && i < nrel; i++)
		sift_ext_vec_add(wide, &rel_ext[i]);
	sift_mem_end(&mem);
	pfree(gens);
	return result;
}

/* A row an input holds dead now that the outputs hold alive: its deleter had not committed when the compaction read the input (a join carries the committed ones), nor aborted */
static bool
dead_meanwhile(const CompactIn *in, const SiftDvGran *dg, int k, SiftXidHorizonCache *hc)
{
	TransactionId x = dg->xmax ? dg->xmax[k].xmax : InvalidTransactionId;

	CHECK_FOR_INTERRUPTS();
	return !sift_compact_bits_dead(in->dead.committed, dg->granule_id, dg->rows[k]) &&
		!(TransactionIdIsNormal(x) && sift_xid_horizon_status(hc, x) == SIFT_H_ABORTED);
}

/* The rows dead_meanwhile: the addresses they have in the outputs and their deleters */
static void
dv_delta(Relation rel, uint32 part_id, const CompactIn *in, const SiftDv *now, void *fold, SiftCompactDeletes *del)
{
	MemoryContext icx = NULL;
	SiftPart   *part = NULL;
	SiftGranuleDesc *dir = NULL;
	SiftXidHorizonCache hc;
	int64		n = 0;

	sift_xid_horizon_init(&hc, InvalidFullTransactionId);
	for (int i = 0; i < now->ndirty; i++)
		for (int k = 0; k < now->gran[i].ndead; k++)
			n += dead_meanwhile(in, &now->gran[i], k, &hc);
	sift_compact_deletes_reserve(del, n);
	for (int i = 0; i < now->ndirty; i++)
	{
		const SiftDvGran *dg = &now->gran[i];
		uint64	   *tids = NULL;

		for (int k = 0; k < dg->ndead; k++)
		{
			if (!dead_meanwhile(in, dg, k, &hc))
				continue;
			if (part == NULL)
			{
				part = sift_compact_open_input(rel, &in->d, part_id, &icx);
				dir = sift_part_granule_dir(rel, part);
			}
			if (tids == NULL)
			{
				tids = sift_part_read_tids(rel, part, dir, dg->granule_id);
				if (fold != NULL)
					sift_compact_fold->row_tids(fold, in->d.part_gen, dg->granule_id, tids, dir[dg->granule_id].nrows);
			}
			del->recs[del->n++] = (SiftPendDelRec) {.tid = tids[dg->rows[k]],.xmax = dg->xmax ? dg->xmax[k].xmax : InvalidTransactionId,.cmax = dg->xmax ? dg->xmax[k].cmax : 0};
		}
		if (tids != NULL)
			pfree(tids);
	}
	if (icx != NULL)
		MemoryContextDelete(icx);
}

/* A packed page is shared by the slots of parts of other partitions: whether a page is still referenced is decided, and its release committed, under the relation-wide lock of the splits */
static bool
any_packed_slot(const CompactIn *in, int ngens)
{
	for (int i = 0; i < ngens; i++)
		if (in[i].d.flags & SIFT_PART_FLAG_PACKED_SLOT)
			return true;
	return false;
}

/*
 * Compacts the parts of one partition in three steps. The rows are read and the output written with no lock held (readers and writers go on, new parts and deletes included), under
 * the compaction lock of the partition that only another compaction of it waits on; then, under the partition lock for the length of one commit, the manifest is read again: the
 * inputs must still be there, and the deletes that reached them meanwhile are put into the vectors of the outputs. One change of the manifest swaps the parts. Returns false, with
 * nothing changed, for an input that is gone, a deleter that is not settled or a compaction of the partition that is under way.
 */
static bool
compact_online(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec, const SiftCompactCut *cut, FullTransactionId horizon,
			   bool join_only, bool keep_level, bool keep_dead, SiftCompactResult *res, SiftMemTracker *mem, SiftPartDesc **out_uncommitted, int *nout_uncommitted, volatile bool *committed)
{
	SiftPartitionEntry entry;
	SiftPartDesc *parts;
	CompactIn  *in;
	int			nparts, nrel = 0, nout = 0;
	SiftExtent *rel_ext = palloc(sizeof(SiftExtent)), *packed_rel;
	SiftManifestEdit e = {.part_id = part_id,.key_lo = key_lo,.drop_gens = gens,.ndrop = ngens,.key_sig = sift_f2_spec_key_sig(spec)};
	SiftPartDesc *out = NULL;
	SiftCompactDeletes delta = {0};
	SiftXidHorizonCache hc;
	SiftPartGenIndex by_gen = {0};
	void	   *fold;
	bool		packed, bounds_hold, did_join = false;

	memset(res, 0, sizeof(*res));
	sift_xid_horizon_init(&hc, horizon);
	if (!ConditionalLockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock))
		return false;
	sift_fsm_meta_pool_drain(rel);
	if (!sift_manifest_find_entry(rel, part_id, key_lo, &entry))
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift: partition %llu is not in the manifest", (unsigned long long) part_id)));
	bounds_hold = (entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 || sift_epoch_bounds_hold(cut, sift_manifest_read_col_delta(rel, &entry).flags);
	parts = sift_manifest_read_parts(rel, &entry, &nparts);
	in = read_inputs(rel, part_id, parts, nparts, gens, ngens, &hc);
	fold = sift_compact_fold != NULL ? sift_compact_fold->open(rel, &entry, parts, nparts, gens, ngens, horizon) : NULL;
	if (!write_outputs(rel, part_id, in, ngens, spec, cut, bounds_hold, join_only, false, keep_level, keep_dead, &hc, fold, sift_compact_preagg_slack(parts, nparts, gens, ngens), res, &rel_ext, &nrel, mem, (SiftPartDesc **) out_uncommitted, (int *) nout_uncommitted, &did_join))
	{
		UnlockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock);
		return false;
	}
	out = *out_uncommitted;
	nout = *nout_uncommitted;
	if (join_only && nout == 0)
	{
		UnlockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock);
		return true;
	}
	if (fold != NULL)
		sift_compact_fold->prepare(fold, part_id, key_lo, out, nout);
	SIFT_F2_GATE(SIFT_F2_GATE_COMPACT);
#ifdef SIFT_TESTING
	if (sift_test_compact_delete > 0)
		sift_compact_test_delete_meanwhile(rel, part_id, key_lo, &in[0].d, spec);
#endif
	packed = any_packed_slot(in, ngens);
	SIFT_TEST_GATE(sift_test_release_gate, 6);
	if (packed && !ConditionalLockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock))
	{
		*nout_uncommitted = 0;
		if (fold != NULL)
			sift_compact_fold->forget(fold);
		sift_compact_release_outputs(rel, part_id, out, nout);
		UnlockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock);
		return false;
	}
	LockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	parts = sift_manifest_find_entry(rel, part_id, key_lo, &entry) ? sift_manifest_read_parts(rel, &entry, &nparts) : NULL;
	if (parts != NULL)
		sift_part_gen_idx_init(&by_gen, parts, nparts);
	for (int i = 0; i < ngens && parts != NULL; i++)
	{
		const SiftPartDesc *now_d = sift_part_gen_idx_find(&by_gen, gens[i]);

		if (now_d == NULL || now_d->header_blk != in[i].d.header_blk)
			parts = NULL;
		else if (now_d->dv_gen != in[i].d.dv_gen || now_d->dv_blk != in[i].d.dv_blk ||
				 (now_d->dv_blk != InvalidBlockNumber && sift_dv_stream_len(rel, now_d->dv_blk) != in[i].dead.stream_len))
		{
			MemoryContext vector_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compact vector");
			MemoryContext keep = MemoryContextSwitchTo(vector_cx);
			SiftDv	   *now = sift_dv_read(rel, now_d, (uint32) part_id, in[i].grows);

			MemoryContextSwitchTo(keep);
			dv_delta(rel, (uint32) part_id, &in[i], now, fold, &delta);
			MemoryContextDelete(vector_cx);
			in[i].d = *now_d;
		}
		else
			in[i].d = *now_d;
	}
	sift_part_gen_idx_free(&by_gen);
	if (keep_dead && !did_join && parts != NULL && nout > 0)
		for (int i = 0; i < ngens; i++)
			sift_compact_collect_settled_dead(rel, part_id, &in[i].d, in[i].ngranules, in[i].grows, in[i].dead.settled,
											  fold != NULL ? sift_compact_fold->row_tids : NULL, fold, &delta);
	if (parts == NULL || (delta.n > 0 && !sift_compact_adopt_deletes(rel, part_id, &delta, out, nout)))
	{
		*nout_uncommitted = 0;
		return sift_compact_abandon(rel, part_id, out, nout, packed, fold);
	}
	res->promoted = nout > 0;
	packed_rel = palloc(Max(ngens, 1) * sizeof(SiftExtent));
	sift_ext_append(&rel_ext, &nrel, packed_rel, sift_compact_release_packed_pages(rel, part_id, (const char *) &in[0].d, sizeof(in[0]), ngens, packed_rel));
	pfree(packed_rel);
	for (int i = 0; i < ngens; i++)
	{
		res->promoted = res->promoted && out[0].level > in[i].d.level;
		res->locked_in_dv_sig ^= sift_compact_part_dv_sig(&in[i].d, in[i].d.dv_blk != InvalidBlockNumber ? sift_dv_stream_len(rel, in[i].d.dv_blk) : 0);
		sift_dv_extents_push(rel, &in[i].d, &rel_ext, &nrel);
	}
	if (fold != NULL && !sift_compact_fold->commit(fold, &entry, parts, nparts, out, nout, &e, &rel_ext, &nrel, &res->stripped))
	{
		*nout_uncommitted = 0;
		return sift_compact_abandon(rel, part_id, out, nout, packed, fold);
	}
	e.nadd = nout; e.add_parts = out; e.release = rel_ext; e.nrelease = nrel; e.committed = committed;
	sift_compact_record_outputs(rel, res, out, nout, delta.n > 0);
	(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, res->stripped);
	sift_manifest_commit(rel, &e);
	*nout_uncommitted = 0;
	SIFT_CRASH_POINT_IF(fold != NULL, f2_col_delta_fold_post_p2);
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	if (packed)
		UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
	UnlockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock);
	(void) sift_mem_used(mem);
	return true;
}

/*
 * The whole compaction runs in a context of its own, held to the maintenance budget (the half of it: the other half is what the part writer and the commit need), and what it
 * read and wrote is given back, to the system too, when it is done. The outputs of one that fails before its commit (a hybrid write after its first epoch too) are named by no
 * manifest: the orphan sweep is told to look for them.
 */
bool
sift_partition_compact_opts(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec,
							SiftCompactCut cut, FullTransactionId horizon, bool join_only, bool keep_level, bool keep_dead, SiftCompactResult *res)
{
	SiftMemTracker mem;
	MemoryContext old;
	SiftPartDesc *volatile out_uncommitted = NULL;
	int volatile nout_uncommitted = 0;
	volatile bool committed = false;
	bool		done;

	sift_host_pin_heap();
	sift_mem_init_sub(&mem, "f2_compact", sift_mem_allocset_create(CurrentMemoryContext, "f2_compact"), true, sift_maint_worker_budget_bytes(2, 1));
	old = MemoryContextSwitchTo(mem.root_cx);
	PG_TRY();
	{
		done = compact_online(rel, part_id, key_lo, gens, ngens, spec, &cut, horizon, join_only, keep_level, keep_dead, res, &mem,
							  (SiftPartDesc **) &out_uncommitted, (int *) &nout_uncommitted, &committed);
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(old);
		ErrorData *edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (!committed)
		{
			sift_compact_release_outputs_quiet(rel, part_id, out_uncommitted, nout_uncommitted);
			if (nout_uncommitted == 0)
				sift_fsm_note_orphans(&rel->rd_locator);
		}
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	SIFT_COMPACT_NOTE(res, join_only, done);
	MemoryContextSwitchTo(old);
	sift_mem_end(&mem);
	if (done && res->nparts_out > 0 && sift_proj_relation_has(rel))
		sift_proj_refresh_agg_inline(rel, part_id, key_lo, false);
	return done;
}

bool sift_partition_compact_online(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec, int64 hot_cut, FullTransactionId horizon, SiftCompactResult *res)
{ return sift_partition_compact_opts(rel, part_id, key_lo, gens, ngens, spec, SIFT_COMPACT_HOT_CUT(hot_cut), horizon, false, false, false, res); }
bool sift_partition_cut_online(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec, SiftCompactCut cut, FullTransactionId horizon, SiftCompactResult *res)
{ return sift_partition_compact_opts(rel, part_id, key_lo, gens, ngens, spec, cut, horizon, false, false, false, res); }
bool sift_partition_cut_at_level(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec, SiftCompactCut cut, FullTransactionId horizon, bool keep_level, SiftCompactResult *res)
{ return sift_partition_compact_opts(rel, part_id, key_lo, gens, ngens, spec, cut, horizon, false, keep_level, false, res); }
bool sift_partition_join_cut_online(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec, SiftCompactCut cut, FullTransactionId horizon, SiftCompactResult *res)
{ return sift_partition_compact_opts(rel, part_id, key_lo, gens, ngens, spec, cut, horizon, true, false, false, res); }
bool sift_partition_join_cut_at_level(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec, SiftCompactCut cut, FullTransactionId horizon, bool keep_level, SiftCompactResult *res)
{ return sift_partition_compact_opts(rel, part_id, key_lo, gens, ngens, spec, cut, horizon, true, keep_level, false, res); }
