#include "core/host.h"
#include "core/bounds.h"
#include "core/f2/manifest/owners.h"

#include "access/transam.h"
#include "commands/vacuum.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"
#include "col/f2/compact/adopt.h"
#include "col/f2/compact/batch.h"
#include "col/f2/compact/corr_row.h"
#include "col/f2/compact/dead.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/compact/merge.h"
#include "col/f2/compact/par.h"
#include "col/f2/compact/reorder.h"
#include "col/f2/compact/wide.h"
#include "col/f2/part/idx.h"
#include "core/maint/sched.h"
#include "core/derived.h"
#include "core/memtrack.h"
#include "col/f2/del/delete.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/dv_join.h"
#include "col/f2/key_sig.h"
#include "col/f2/kll/kll.h"
#include "col/f2/lookup/build.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/store/store.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/crash_point.h"
#include "core/f2/col_delta_anchor.h"
#include "core/f2/gate.h"
#include "core/maint/pace.h"
#include "core/page_io.h"
#include "core/tempfile.h"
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
	INS_KEEP, INS_FREEZE, INS_DROP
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
	uint16		level, out_level;
	SiftDerivedListBuildView *derived;
	const SiftPartSpec *spec, *orig_spec;
	const SiftDictMerge *dm;
	const SiftPartDicts *adopt;
	SiftMemTracker *mem;
	Size		flush_bytes, row_bytes;
	bool		defer_preagg, cut_deferred, split, single_out, bounds_hold, folding, keep_dead, reordered, mapped, any_unsettled;
	const SiftCompactCut *cut;
	FullTransactionId horizon;
	void	   *fold;
	const SiftPartDesc *const *src_descs;
	uint32	   *src_ngranules;
	SiftEpochSink es;
	SiftPartDesc *out, **out_track;
	int			nout, cap, *nout_track, nsources, src_ngens;
	SiftCompactResult *res;
	SiftGranuleSource *sources;
	uint64      source_rows;
	SiftCompactReorder *reorder;
	SiftLineageFoldBuf *fold_buf;
	SiftCorrRowBuf *corr_buf;
	bool		granules_preserved;
	MemoryContext cx, adopt_cx;
	SiftTransformDraft *draft;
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

static SiftPartDesc write_side(Sink *s, SiftEpochSinkSlot *slot, uint32 flags);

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
		if (s->adopt == NULL && s->adopt_cx == NULL && !s->single_out && d.nrows > 0 && s->out_level >= SIFT_MAX_PART_LEVEL)
			s->adopt = sift_compact_adopt_part_dicts(s->rel, &d, s->part_id, s->cx, &s->adopt_cx);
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
	SiftPartDesc d = write_side(s, sl, flags);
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

static bool side_at_cap(const SiftRowBuf *rb, int extra_rows) { return rb != NULL && rb->n > 0 && sift_rowbuf_at_cap(rb, extra_rows); }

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
	uint64		part_gen;
	uint32		granule;
	uint32		row0;
	SiftXidHorizonCache *hc;
	SiftCompactResult *res;
	Relation	rel;
	SiftExtVec	wide;
	SiftLineageFoldBuf *fold_buf;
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
	sift_f2s_lineage_fold_add(gr->fold_buf, gr->part_gen, one->tid[r], gr->granule, (uint16) (gr->row0 + r), SIFT_LINEAGE_ROW_DEL);
	sift_compact_drop_row_wide(gr->rel, one, r, &gr->wide);
	return true;
}

static void
sink_take(Sink *sink, SiftRowBuf *one)
{
	int			max_rows = sift_compact_output_row_cap(sink->mem);

	if (sink->reorder != NULL)
		sift_compact_reorder_add(sink->reorder, one);
	else if (!sink->split && one->n > 0 && one->n <= max_rows && sink_slot_rb(sink, 0)->n == 0)
	{
		sift_rowbuf_free(sink->es.items[0].rb);
		sink->es.items[0].rb = one;
		return;
	}
	else
	{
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

static bool granule_sliced(const Sink *s, int nrows) { return (Size) nrows * s->row_bytes > s->flush_bytes; }

static Size buffer_row_bytes(const SiftRowBuf *rb) { return rb->row_slot_bytes + (rb->mem_bytes - (Size) rb->max * rb->row_slot_bytes) / Max(rb->n, 1); }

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
slice_rows(Sink *s, int nrows, int left, bool force_slice)
{
	Size		held = sift_epoch_sink_held(&s->es);
	int			row_cap = sift_compact_output_row_cap(s->mem);

	if (!s->cut_deferred && !force_slice && !granule_sliced(s, nrows))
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
	if (!gr->keep_dead) sift_corr_row_capture_dead(sink->corr_buf, one, part_gen, gr->granule, (uint32) r0, gr->dead);
	SiftCorrSnap *csnap = sift_corr_row_snapshot_before_fold(sink->corr_buf, one, part_gen, gr->granule, fold);
	if (fold != NULL)
		sift_compact_fold->apply(fold, part_gen, gr->granule, (uint32) r0, one, rel_ext, nrel);
	sift_corr_row_diff_after_fold(sink->corr_buf, csnap, one, part_gen, gr->granule, (uint32) r0, gr->keep_dead ? NULL : gr->dead);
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
	const SiftGranuleDesc *dir;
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

	if (in->g_lo == 0)
		sink->sources[sink->nsources++] = (SiftGranuleSource) {in->d.part_gen, in->ngranules, in->grows};
	else
		sink->reordered = true;
	for (uint32 g = in->g_lo; g < in->g_hi && sift_compact_merge_next(merge) == input; in->g_lo = ++g)
	{
		const SiftGranuleDesc *gd = &in->dir[g];
		const Size incoming = (Size) gd->nrows * sink->row_bytes;
		GranuleRows gr = {.dead = in->dead.settled,.part_gen = in->d.part_gen,.granule = g,.hc = hc,.res = sink->res,.rel = rel,.fold_buf = sink->fold_buf,.keep_dead = sink->keep_dead};
		if (sink->keep_dead && (in->d.flags & SIFT_PART_FLAG_UNFROZEN) != 0)
			gr.settled = sift_compact_settled_gran(&in->dead, in->ngranules, g, gd->nrows);
		MemoryContext old = MemoryContextSwitchTo(granule_cx);
		Size		least_held = 0;

		sift_vacuum_delay_point();
		sift_f2_pace_pay();
		const bool	slice_g = granule_sliced(sink, gd->nrows) || (incoming > 0 && sift_mem_used(sink->mem) + 2 * incoming >= sink->mem->budget && sift_epoch_sink_held(&sink->es) < sink->flush_bytes);
		if ((!slice_g && incoming > 0) || sink_any_at_cap(sink, gd->nrows))
			sink_flush_due(sink, 1, merge, slice_g ? 0 : incoming, gd->nrows);
		char	   *rec = palloc_extended(gd->data_len, MCXT_ALLOC_HUGE);

		sift_part_read_granule_into(rel, part, g, NULL, gd, rec);
		SiftGranuleView v = sift_granule_open_part(rel, part, rec, gd->data_len, gd);
		SiftRowVer *vers = sift_part_read_vers(rel, part, in->dir, g);

		for (int r0 = 0, r1; r0 < v.hdr->nrows; r0 = r1)
		{
			if (sink->row_bytes == 0)
				measure_row(sink, &v, vers, code_map, in->remap);
			bool		sliced = slice_g || granule_sliced(sink, v.hdr->nrows);
			r1 = r0 + slice_rows(sink, v.hdr->nrows, v.hdr->nrows - r0, sliced);
			add_slice(sink, &v, vers, r0, r1, code_map, in->remap, in->d.part_gen, fold, &gr, merge, input, rel_ext, nrel);
			least_held = sliced ? sink->flush_bytes / 2 : 0;
			if (r1 < v.hdr->nrows)
				sink_flush_due(sink, least_held, NULL, 0, 0);
		}
		MemoryContextSwitchTo(old);
		Size freed = granule_cx->mem_allocated - SIFT_MEM_INIT_BLOCK;

		if (g + 1 == in->g_hi)
			SIFT_F2_GATE(SIFT_F2_GATE_COMPACT_ROWS);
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

static SiftPartDesc
write_side(Sink *s, SiftEpochSinkSlot *slot, uint32 flags)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, write_side_visits, count));
	SiftRowBuf *rb = slot->rb;
	SiftColIn  *cols = palloc_array(SiftColIn, Max(s->spec->ncols, 1));
	SiftCompressTier out_tier = s->out_level >= SIFT_MAX_PART_LEVEL ? SIFT_TIER_COLD_L2 : SIFT_TIER_WARM_L1;
	uint64		gen = sift_manifest_new_gen(s->rel, 1);
	SiftPartDesc d;
	SiftRows	r;
	bool		moved = sift_rowbuf_sort(rb, s->spec);
	moved |= sift_rowbuf_cluster_compact(rb, s->spec, out_tier, s->orig_spec ? s->orig_spec->kinds : NULL, NULL);
	r = sift_rowbuf_rows(rb, cols, s->spec);
	sift_dict_merge_finish(s->dm, rb, cols, s->res);
	r.part_flags = flags;
	r.adopt_dicts = s->adopt;
	r.adopt_str_dicts = !s->single_out;
	r.preagg_share = s->spec->preagg ? sift_epoch_sink_preagg(&s->es, slot) : NULL;
	r.derived = s->derived;
	r.defer_preagg = s->defer_preagg;
	r.bulk_tail = true;
	if ((uint64) rb->n == s->source_rows)
	{ r.sources = s->sources; r.nsource_gens = s->nsources; s->granules_preserved = r.source_order = !s->reordered && !moved; }
	if (!s->any_unsettled && (s->single_out || (s->source_rows > 0 && (uint64) rb->n == s->source_rows)) && !s->mapped && s->nout == 0 && s->src_ngens > 0 && s->src_descs != NULL)
	{
		if (s->draft == NULL) r.compact_lineage = sift_compact_lineage_build_full(s->rel, s->spec, s->src_descs, s->src_ngranules, s->src_ngens, s->dm, s->fold, s->res->aborted_dropped == 0, false, (uint64) rb->n, &r.compact_lineage_len);
		else if (s->draft->inline_ok) r.transform_event = sift_transform_capture_inline_full(s->draft, s->cx, s->rel, s->spec, s->src_descs, s->src_ngranules, s->src_ngens, s->dm, s->fold, s->res->aborted_dropped == 0, s->granules_preserved, gen, (uint64) rb->n, &r.transform_event_len);
		r.granule_state = s->draft != NULL || r.compact_lineage != NULL ? sift_compact_granule_state_build(s->rel, s->src_descs, s->src_ngranules, s->src_ngens, s->fold, &r.granule_state_len) : NULL;
	}
	d = sift_part_write_rows(s->rel, s->part_id, gen, s->out_level, out_tier, &r);
	if (!s->any_unsettled && (s->single_out || (s->source_rows > 0 && (uint64) rb->n == s->source_rows)) && !s->mapped && s->nout == 0 && s->src_ngens > 0 && s->src_descs != NULL && s->draft != NULL && !s->draft->populated)
	{ MemoryContext prev = MemoryContextSwitchTo(s->cx); sift_transform_draft_capture_full(s->draft, s->rel, s->spec, s->src_descs, s->src_ngranules, s->src_ngens, s->dm, s->fold, s->res->aborted_dropped == 0, s->granules_preserved, &d, (uint64) rb->n); sift_corr_row_attach_draft(s->draft, s->corr_buf); MemoryContextSwitchTo(prev); }
	s->res->new_gen = s->res->new_gen == 0 ? gen : s->res->new_gen;
	s->res->granules_written += d.ngranules; s->res->bytes_out += d.nbytes;
	sift_maint_objects(d.nbytes); return d;
}

static CompactIn *
read_inputs(Relation rel, uint64 part_id, const SiftPartDesc *parts, int nparts, const uint64 *gens, int ngens, SiftXidHorizonCache *hc, SiftSpool *source)
{
	CompactIn  *in;
	const SiftF2Store *store = sift_f2_store_open(rel);
	SiftPartGenIndex by_gen = {0};

	if (ngens < 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: a compaction of partition %llu needs at least one part generation", (unsigned long long) part_id)));
	in = palloc0(ngens * sizeof(CompactIn));
	if (gens != NULL)
		sift_part_gen_idx_init(&by_gen, parts, nparts);
	for (int i = 0; i < ngens; i++)
	{
		const SiftPartDesc *found = &in[i].d;
		MemoryContext icx;
		SiftPart   *part;
		SiftGranuleDesc *dir;

		if (source)
			sift_spool_read(source, &in[i].d, sizeof(in[i].d));
		else
			found = sift_part_gen_idx_find(&by_gen, gens[i]);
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
	if (gens != NULL)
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

static SiftCompactParResult
par_written(Relation rel, uint64 part_id, const CompactIn *in, const int *order, int ngens, const SiftCompactCut *cut, bool bounds_hold, SiftXidHorizonCache *hc, SiftCompactResult *res, SiftExtent **rel_ext, int *nrel,
			SiftPartDesc **out, int *nout)
{
	SiftPartDesc *descs = palloc(Max(ngens, 1) * sizeof(SiftPartDesc));
	uint32	   *granules = palloc(Max(ngens, 1) * sizeof(uint32));
	SiftCompactParResult par;

	for (int i = 0; i < ngens; i++)
		descs[i] = in[order[i]].d, granules[i] = in[order[i]].ngranules;
	par = sift_compact_par_run(rel, part_id, descs, granules, ngens, cut, bounds_hold, hc->horizon, res, rel_ext, nrel, out, nout);
	pfree(descs);
	pfree(granules);
	return par;
}

static bool
write_outputs(Relation rel, uint64 part_id, CompactIn *in, int ngens, const SiftPartSpec *spec, const SiftCompactCut *cut, bool bounds_hold, SiftCompactAction action, bool slice, bool keep_level,
			  bool keep_dead, bool lossless, SiftXidHorizonCache *hc, void *fold, uint64 slack, SiftDerivedListBuildView *derived, SiftCompactResult *res, SiftExtent **rel_ext, int *nrel, SiftMemTracker *mem, SiftPartDesc **out, int *nout,
			  bool *did_join, SiftLineageFoldBuf *fold_buf, bool *granules_preserved, bool *did_fold, SiftTransformDraft *draft)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, write_outputs_visits, count));
	const SiftPartDesc **at = palloc(Max(ngens, 1) * sizeof(SiftPartDesc *));
	SiftDictMerge *dm;
	SiftPartSpec mspec;
	Sink		sink;
	SiftPartDesc joined;
	bool		split = sift_epoch_cut_splits(cut, spec);
	uint16		level = 0, out_level;
	uint64		total_rows = 0, input_bytes = 0;
	const SiftPartDicts *adopt = NULL;
	MemoryContext granule_cx;
	int			dominant = -1, live = 0;
	const SiftColRemap **remap = palloc0(Max(ngens, 1) * sizeof(SiftColRemap *));
	SiftPart  **opened;
	SiftCompactDead *deads;
	bool		join_only = action == SIFT_COMPACT_JOIN_ONLY, reorder, folding,
				mapped = false, drop_dead = false, carry_lookup = derived != NULL && derived->snapshot != NULL;
	SiftCompactParResult par;
	SiftCompactMerge *merge;
	SiftCorrRowBuf corr_buf;
	sift_corr_row_init(&corr_buf, rel, CurrentMemoryContext);

	if (did_join != NULL) *did_join = false;
	if (granules_preserved != NULL) *granules_preserved = false;
	if (did_fold != NULL) *did_fold = false;
	for (int i = 0; i < ngens; i++)
	{
		at[i] = &in[i].d;
		remap[i] = in[i].remap;
		level = Max(level, at[i]->level);
		input_bytes += at[i]->nbytes;
		mapped |= remap[i] != NULL;
		drop_dead |= action == SIFT_COMPACT_DROP_DEAD && at[i]->ndead > 0;
	}
	out_level = keep_level ? level : Min(level + 1, SIFT_MAX_PART_LEVEL);
	res->nparts_in = ngens;
	reorder = !slice && !join_only && sift_compact_should_reorder(at, ngens);
	folding = folds_any(fold, at, ngens);
	if (did_fold != NULL) *did_fold = folding;
	if (!carry_lookup && !reorder && !slice && !mapped && !folding && !drop_dead &&
		sift_compact_join_parts_at_level(rel, part_id, at, ngens, spec, cut, bounds_hold, hc->horizon, keep_level, rel_ext, nrel, res, &joined))
	{
		*out = memcpy(palloc(sizeof(SiftPartDesc)), &joined, sizeof(SiftPartDesc));
		*nout = 1;
		if (did_join != NULL) *did_join = true;
		if (granules_preserved != NULL) *granules_preserved = true;
		return true;
	}
	bool		any_unsettled = false;

	for (int i = 0; i < ngens; i++)
		any_unsettled |= in[i].dead.unsettled;
	if (any_unsettled && !lossless)
		return false;
	if (!any_unsettled && !carry_lookup && !keep_dead && !reorder && !slice && !mapped && !folding && out_level >= SIFT_MAX_PART_LEVEL &&
		(spec->nsort == 0 || sift_compact_hybrid_parts_disjoint(at, ngens)) &&
		(par = par_written(rel, part_id, in, sift_compact_key_order(at, ngens), ngens, cut, bounds_hold, hc, res, rel_ext, nrel, out, nout)) != SIFT_COMPACT_PAR_OFF)
		return par == SIFT_COMPACT_PAR_DONE;
	opened = palloc0(Max(ngens, 1) * sizeof(SiftPart *));
	deads = palloc(Max(ngens, 1) * sizeof(SiftCompactDead));
	for (int i = 0; i < ngens; i++)
		deads[i] = in[i].dead;
	if (!any_unsettled && !keep_dead && !slice && !mapped && out_level >= SIFT_MAX_PART_LEVEL &&
		sift_compact_hybrid_write(rel, part_id, at, opened, remap, deads, ngens, spec, cut, bounds_hold, hc, slack, mem, folding ? fold : NULL, carry_lookup ? derived : NULL, join_only, draft, res, rel_ext, nrel, out, nout))
		return true;
	if (join_only)
	{
		*nout = 0;
		return true;
	}
	for (int i = 0; i < ngens; i++)
	{
		res->stripped = sift_fxid_max(res->stripped, in[i].dead.stripped);
		total_rows += at[i]->nrows;
	}
	for (int i = 0; i < ngens; i++)
		if (remap[i] == NULL && (dominant < 0 || (at[i]->level >= SIFT_MAX_PART_LEVEL) > (at[dominant]->level >= SIFT_MAX_PART_LEVEL) ||
			((at[i]->level >= SIFT_MAX_PART_LEVEL) == (at[dominant]->level >= SIFT_MAX_PART_LEVEL) && at[i]->nrows > at[dominant]->nrows)))
			dominant = i;
	if (dominant >= 0)
		adopt = sift_part_codec_dicts(rel, opened[dominant] = in[dominant].part = sift_compact_open_input(rel, at[dominant], (uint32) part_id, &in[dominant].cx));
	dm = sift_dict_merge_plan_from(rel, (uint32) part_id, at, opened, ngens, spec, fold != NULL ? sift_compact_fold->folded_leaves(fold) : NULL, remap, mem->budget / SIFT_COMPACT_DICT_SHARE);
	mspec = sift_dict_merge_spec(dm, spec);
	for (int i = 0; i < ngens; i++)
		if (remap[i] != NULL && remap[i]->incomplete)
			mspec.col_ids = sift_f2_unnamed_path_ids(sift_f2_store_open(rel));
	sink = (Sink) {.rel = rel,.part_id = (uint32) part_id,.level = level,.out_level = out_level,.spec = &mspec,.orig_spec = spec,.dm = dm,.adopt = adopt,.mem = mem,.flush_bytes = mem->budget / SIFT_COMPACT_FLUSH_SHARE,.split = split,.cut = cut,.bounds_hold = bounds_hold,.horizon = hc->horizon,.folding = folding,.keep_dead = keep_dead,.mapped = mapped,.any_unsettled = any_unsettled,.fold = fold,.src_descs = at,.src_ngranules = palloc_array(uint32, Max(ngens, 1)),.src_ngens = ngens,
		.out_track = out,.nout_track = nout,.res = res,.cx = CurrentMemoryContext,.draft = draft,.derived = derived,.defer_preagg = level == 0 && input_bytes < 128 * 1024,
		.sources = palloc_array(SiftGranuleSource, ngens),.reordered = reorder,.fold_buf = fold_buf,.corr_buf = &corr_buf,
		.source_rows = !slice && !mapped && !folding ? total_rows : 0};
	for (int i = 0; i < ngens; i++)
		sink.src_ngranules[i] = in[i].ngranules;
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

		if (c->part == NULL)
			c->part = sift_compact_open_input(rel, at[i], (uint32) part_id, &c->cx);
		if (c->dir == NULL)
		{
			MemoryContext old = MemoryContextSwitchTo(c->cx);

			c->dir = sift_part_granule_dir(rel, c->part);
			MemoryContextSwitchTo(old);
		}
		if (add_part_rows(rel, c, &sink, &dm->map[i * dm->ncols], hc, fold, merge, i, rel_ext, nrel, granule_cx) && i != dominant)
			sift_mem_delete_release(c->cx);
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
	{ int live_b = 0; for (int b = 0; b < sink.es.nbuckets; b++) live_b += (sink.es.items[b].rb != NULL && sink.es.items[b].rb->n > 0); sink.single_out = (sink.nout == 0 && live_b == 1); }
	for (int b = 0; b < sink.es.nbuckets; b++)
	{
		if (sink.es.items[b].rb != NULL && sink.es.items[b].rb->n > 0) sink_flush(&sink, b, true);
		if (sink.es.items[b].rb != NULL) sift_rowbuf_free(sink.es.items[b].rb);
		sink.es.items[b].rb = NULL;
	}
	if (dominant >= 0) sift_mem_delete_release(in[dominant].cx);
	if (sink.adopt_cx != NULL) sift_mem_delete_release(sink.adopt_cx);
	for (int b = 0; b < sink.es.nbuckets; b++)
		join_open(&sink, b);
	for (int i = 0; i < sink.nout; i++)
		if (sink.out[i].nrows > 0) sink.out[live++] = sink.out[i];
	*out = sink.out;
	*nout = live;
	if (granules_preserved != NULL) *granules_preserved = sink.granules_preserved && live == 1;
	return true;
}

SiftCompactParResult
sift_compact_write_slice(Relation rel, uint64 part_id, const SiftPartSpec *spec, const SiftCompactSlice *in, int nin, const SiftCompactCut *cut, bool bounds_hold,
						 FullTransactionId horizon, int nparticipants, SiftCompactResult *res, SiftExtVec *wide, SiftPartDesc *out, int out_cap, int *nout)
{
	sift_phase_visit(sift_resource_id(col_compact_plan, compact_write_slice_visits, count));
	SiftMemTracker mem;
	MemoryContext old;
	SiftXidHorizonCache hc;
	SiftExtent *rel_ext;
	SiftPartDesc *written = NULL;
	CompactIn  *ci;
	int			nrel = 0;
	SiftCompactParResult result;

	sift_host_pin_heap();
	sift_mem_init_sub(&mem, "f2_compact", sift_mem_allocset_create(CurrentMemoryContext, "f2_compact"), true, sift_maint_worker_budget_bytes(2 * nparticipants, 1));
	old = MemoryContextSwitchTo(mem.root_cx);
	memset(res, 0, sizeof(*res));
	sift_xid_horizon_init(&hc, horizon);
	rel_ext = palloc(sizeof(SiftExtent));
	ci = palloc0(nin * sizeof(CompactIn));
	for (int i = 0; i < nin; i++)
	{
		const SiftCompactSlice *slice = &in[i];

		ci[i] = (CompactIn) {.d = *slice->part,.dir = slice->dir,.ngranules = slice->count,.g_lo = slice->lo,.g_hi = slice->hi,.share = true};
		ci[i].dead = sift_compact_bits_of(rel, slice->part, slice->count, slice->rows, &hc);
	}
	result = write_outputs(rel, part_id, ci, nin, spec, cut, bounds_hold, SIFT_COMPACT_TRY_JOIN, true, false, false, false, &hc, NULL, SIFT_PAG_BUDGET_SLACK, NULL, res, &rel_ext, &nrel, &mem, &written, nout, NULL, NULL, NULL, NULL, NULL) ? SIFT_COMPACT_PAR_DONE : SIFT_COMPACT_PAR_UNSETTLED;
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
	return result;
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

typedef struct CompactRun
{
	void	   *fold;
	SiftPartDesc *out;
	int			nout;
	int			bridge_slot;
	volatile bool committed;
	bool		split_locked;
	bool		lineage_locked;
	bool		part_locked;
	SiftLineageFoldBuf fold_buf;
	SiftTransformDraft draft;
	SiftLineagePrepared lineage;
	SiftDerivedListBuildView derived;
} CompactRun;

bool
sift_compact_batch_write(SiftCompactBatch *b, SiftSpool *source, int n, SiftMemTracker *mem, SiftCompactChunk *run, SiftCompactResult *res)
{
	sift_phase_visit(sift_resource_id(col_compact_publish, compact_batch_write_visits, count));
	Relation	rel = b->rel;
	uint64		id = b->entry->part_id, rows = 0, total = b->entry->total_rows - b->entry->total_dead;
	SiftXidHorizonCache hc;
	SiftExtent *ext = palloc(sizeof(SiftExtent));
	int			next = 0;
	bool		done, granules_preserved = false;
	const bool	need_bridge = sift_f2s_bridge_needed(rel), need_xform = need_bridge || sift_transform_has_preagg(rel);
	SiftTransformDraft draft = {0};
	SiftLineageFoldBuf fbuf = {.cx = CurrentMemoryContext};
	sift_xid_horizon_init(&hc, b->horizon);
	CompactIn  *in = read_inputs(rel, id, NULL, 0, NULL, n, &hc, source);
	draft.inline_ok = need_xform && sift_transform_inline_ok(rel, need_bridge, (const char *) &in[0].d, sizeof(in[0]), n);
	for (int i = 0; i < n; i++) rows += in[i].d.nrows - Min(in[i].d.nrows, in[i].d.ndead);
	uint64		slack = total ? SIFT_PAG_BUDGET_SLACK * rows / total : SIFT_PAG_BUDGET_SLACK;
	run->derived = sift_derived_list_prepare(rel);
	done = write_outputs(rel, id, in, n, b->spec, &b->cut, true, SIFT_COMPACT_TRY_JOIN, false, false, false, false, &hc,
						 NULL, slack, &run->derived, res, &ext, &next, mem, &run->out, &run->nout, NULL, need_bridge ? &fbuf : NULL, &granules_preserved, NULL, need_xform ? &draft : NULL);
	if (done && need_xform && !draft.embedded && (need_bridge || draft.populated))
		sift_compact_batch_record_xform(b, &draft, (const char *) &in[0].d, sizeof(in[0]), n, run->out, run->nout, granules_preserved, res->dead_dropped, res->aborted_dropped, need_bridge ? &fbuf : NULL);
	for (int i = 0; i < n; i++)
		if (!done) sift_manifest_batch_put(b->list, &in[i].d);
		else { sift_manifest_batch_expect(b->list, &in[i].d, in[i].dead.stream_len); sift_dv_extents_push(rel, &in[i].d, &ext, &next); }
	if (done) sift_manifest_batch_retire(b->list, ext, next);
	return done;
}

static bool
compact_online(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec, const SiftCompactCut *cut, FullTransactionId horizon,
			   SiftCompactAction action, bool keep_level, bool keep_dead, bool scoped, SiftCompactResult *res, SiftMemTracker *mem, CompactRun *run)
{
	sift_phase_visit(sift_resource_id(col_compact_publish, compact_online_visits, count));
	SiftPartitionEntry entry;
	SiftPartDesc *parts;
	CompactIn  *in;
	int			nparts, nrel = 0;
	SiftExtent *rel_ext = palloc(sizeof(SiftExtent));
	SiftManifestEdit e = {.part_id = part_id,.key_lo = key_lo,.drop_gens = gens,.ndrop = ngens,.key_sig = sift_f2_spec_key_sig(spec)};
	SiftCompactDeletes delta = {0};
	SiftXidHorizonCache hc;
	SiftPartGenIndex by_gen = {0};
	bool		did_join = false, granules_preserved = false, did_fold = false;
	const bool	need_bridge = scoped || sift_f2s_bridge_needed(rel);
	const bool	need_lineage = need_bridge || sift_transform_needed(rel);

	sift_xid_horizon_init(&hc, horizon);
	sift_fsm_meta_pool_drain(rel);
	sift_col_meta_maybe_upgrade_24(rel);
	if (!sift_manifest_find_entry(rel, part_id, key_lo, &entry))
		ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift: partition %llu is not in the manifest", (unsigned long long) part_id)));
	const bool bounds_hold = (entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 || sift_epoch_bounds_hold(cut, sift_manifest_read_col_delta(rel, &entry).flags);
	parts = sift_manifest_read_parts(rel, &entry, &nparts);
	in = read_inputs(rel, part_id, parts, nparts, gens, ngens, &hc, NULL);
	bool		any_unsettled = false;
	const bool	lossless = action != SIFT_COMPACT_DROP_DEAD && action != SIFT_COMPACT_JOIN_ONLY && ngens >= 2;

	for (int i = 0; i < ngens; i++)
		any_unsettled |= in[i].dead.unsettled;
	run->draft.inline_ok = need_lineage && !any_unsettled && sift_transform_inline_ok(rel, need_bridge, (const char *) &in[0].d, sizeof(in[0]), ngens);
	if (any_packed_slot(in, ngens)) sift_manifest_require_owners(rel);
	void	   *fold = run->fold = sift_compact_fold != NULL ? sift_compact_fold->open(rel, &entry, parts, nparts, gens, ngens, horizon) : NULL;
	const uint64 slack = sift_compact_preagg_slack(parts, nparts, gens, ngens);
	pfree(parts);
	run->derived = sift_derived_list_prepare(rel);
	run->fold_buf.cx = CurrentMemoryContext;
	if (!write_outputs(rel, part_id, in, ngens, spec, cut, bounds_hold, action, false, keep_level, keep_dead, lossless, &hc,
					   fold, slack, &run->derived, res, &rel_ext, &nrel, mem, &run->out, &run->nout, &did_join,
					   need_bridge ? &run->fold_buf : NULL, &granules_preserved, &did_fold, need_lineage ? &run->draft : NULL))
	{
		res->fail_reason = SIFT_COMPACT_FAIL_UNSETTLED_DV;
		return false;
	}
	sift_derived_list_view_end(&run->derived);
	SiftPartDesc *out = run->out;
	int			nout = run->nout;
	if (action == SIFT_COMPACT_JOIN_ONLY && nout == 0) return true;
	if (fold != NULL) sift_compact_fold->prepare(fold, part_id, key_lo, out, nout);
	/* Lossless merge: remap unsettled DVs onto the new outputs with original (xmax, cmax) before locking the partition. */
	if (any_unsettled && !did_join && nout > 0)
	{
		SiftCompactDeletes unsettled = {0};

		for (int i = 0; i < ngens; i++)
			if (in[i].dead.unsettled)
				sift_compact_collect_unsettled_dead(rel, part_id, &in[i].d, in[i].ngranules, in[i].grows,
													in[i].dead.all, in[i].dead.settled, &hc,
													fold != NULL ? sift_compact_fold->row_tids : NULL, fold, &unsettled);
		if (unsettled.n > 0 && !sift_compact_adopt_deletes(rel, part_id, &unsettled, out, nout))
		{
			if (unsettled.recs != NULL)
				pfree(unsettled.recs);
			res->fail_reason = SIFT_COMPACT_FAIL_DELETE_RACE;
			goto abandon;
		}
		if (unsettled.recs != NULL)
			pfree(unsettled.recs);
	}
	SIFT_F2_GATE(SIFT_F2_GATE_COMPACT);
#ifdef SIFT_TESTING
	if (sift_test_compact_delete > 0) sift_compact_test_delete_meanwhile(rel, part_id, key_lo, &in[0].d, spec);
#endif
	SIFT_TEST_GATE(sift_test_release_gate, 6);
	const bool	bg = sift_maint_step_active();
	if (any_packed_slot(in, ngens) && !(run->split_locked = ConditionalLockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock))) { res->fail_reason = SIFT_COMPACT_FAIL_LOCK_BUSY; goto abandon; }
	if (need_lineage && !run->draft.embedded && (need_bridge || run->draft.populated || did_join || any_unsettled) &&
		!(run->lineage_locked = bg ? ConditionalLockPage(rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock) : (LockPage(rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock), true))) { res->fail_reason = SIFT_COMPACT_FAIL_LOCK_BUSY; goto abandon; }
	if (!(run->part_locked = sift_part_lock_acquire(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock, bg))) { res->fail_reason = SIFT_COMPACT_FAIL_LOCK_BUSY; goto abandon; }
	parts = sift_manifest_find_entry(rel, part_id, key_lo, &entry) ? sift_manifest_read_parts(rel, &entry, &nparts) : NULL;
	if (parts != NULL) sift_part_gen_idx_init(&by_gen, parts, nparts);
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
			sift_compact_collect_meanwhile(rel, (uint32) part_id, &in[i].d, in[i].dead.committed, now, fold, &delta);
			MemoryContextDelete(vector_cx);
			in[i].d = *now_d;
		}
		else in[i].d = *now_d;
	}
	sift_part_gen_idx_free(&by_gen);
	if (keep_dead && !did_join && parts != NULL && nout > 0)
		for (int i = 0; i < ngens; i++)
			sift_compact_collect_settled_dead(rel, part_id, &in[i].d, in[i].ngranules, in[i].grows, in[i].dead.settled,
											  fold != NULL ? sift_compact_fold->row_tids : NULL, fold, &delta);
	if (parts == NULL) { res->fail_reason = SIFT_COMPACT_FAIL_STALE_INPUT; goto abandon; }
	if (delta.n > 0 && !sift_compact_adopt_deletes(rel, part_id, &delta, out, nout)) { res->fail_reason = SIFT_COMPACT_FAIL_DELETE_RACE; goto abandon; }
	res->promoted = nout > 0;
	for (int i = 0; i < ngens; i++)
	{
		res->promoted = res->promoted && out[0].level > in[i].d.level;
		sift_dv_extents_push(rel, &in[i].d, &rel_ext, &nrel);
	}
	if (fold != NULL && !sift_compact_fold->commit(fold, &entry, parts, nparts, out, nout, &e, &rel_ext, &nrel, &res->stripped)) { res->fail_reason = SIFT_COMPACT_FAIL_FOLD_CONFLICT; goto abandon; }
	e.nadd = nout; e.add_parts = out; e.release = rel_ext; e.nrelease = nrel; e.committed = &run->committed;
	res->nparts_out = nout;
	(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, res->stripped);
	if (need_lineage && !run->draft.embedded && (need_bridge || run->draft.populated || did_join || any_unsettled))
	{
		sift_f2s_lineage_attach_run(rel, part_id, &run->draft, (const char *) &in[0].d, sizeof(in[0]), ngens, out, nout,
									granules_preserved, res->dead_dropped, res->aborted_dropped, did_fold, need_bridge ? &run->fold_buf : NULL,
									&run->lineage, &e, &rel_ext, &nrel);
		if (need_bridge) run->bridge_slot = sift_f2s_bridge_begin(rel, part_id, (const char *) &in[0].d, sizeof(in[0]), ngens, out, nout);
	}
	sift_manifest_commit(rel, &e); sift_transform_commit(rel, &run->lineage.xform);
	SIFT_CRASH_POINT_IF(fold != NULL, f2_col_delta_fold_post_p2);
	return true;

abandon:
	run->nout = 0;
	sift_f2s_lineage_abort(rel, &run->lineage);
	if (fold != NULL) sift_compact_fold->finish(fold, false, InterruptHoldoffCount);
	sift_compact_release_outputs(rel, part_id, out, nout);
	return false;
}

bool
sift_partition_compact_opts(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec,
							SiftCompactCut cut, FullTransactionId horizon, SiftCompactAction action, bool keep_level, bool keep_dead, bool scoped, SiftCompactResult *res)
{
	SiftMemTracker mem;
	CompactRun *run;
	uint32		holdoff = InterruptHoldoffCount;
	bool		done = false;

	sift_host_pin_heap();
	sift_mem_init_sub(&mem, "f2_compact", sift_mem_allocset_create(CurrentMemoryContext, "f2_compact"), true, sift_maint_worker_budget_bytes(2, 1));
	MemoryContext root = mem.root_cx, old = MemoryContextSwitchTo(root);
	run = palloc_object(CompactRun);
	*run = (CompactRun) {.bridge_slot = -1};
	memset(res, 0, sizeof(*res));
	PG_TRY();
	{
		if (sift_part_lock_acquire(rel, part_id, SIFT_PART_COMPACT, ExclusiveLock, true))
		{
			PG_TRY(_locks);
			{
				done = compact_online(rel, part_id, key_lo, gens, ngens, spec, &cut, horizon, action, keep_level, keep_dead, scoped, res, &mem, run);
			}
			PG_FINALLY(_locks);
			{
				sift_f2s_bridge_finish(run->bridge_slot, run->committed);
				if (run->part_locked) sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
				if (run->lineage_locked) UnlockPage(rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock);
				if (run->split_locked) UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
				sift_part_lock_release(rel, part_id, SIFT_PART_COMPACT, ExclusiveLock);
				MemoryContextSwitchTo(root);
				sift_derived_list_view_end(&run->derived);
			}
			PG_END_TRY(_locks);
			if (run->committed)
			{
				if (run->fold != NULL) sift_compact_fold->finish(run->fold, true, InterruptHoldoffCount);
				(void) sift_mem_used(&mem);
				sift_derived_request_for_base(rel);
			}
		}
		else res->fail_reason = SIFT_COMPACT_FAIL_LOCK_BUSY;
	}
	PG_CATCH();
	{
		ErrorData *edata = sift_error_take(old);
		HOLD_INTERRUPTS();
		if (run->fold != NULL) sift_compact_fold->finish(run->fold, run->committed, holdoff + 1);
		if (!run->committed)
		{
			sift_f2s_lineage_abort(rel, &run->lineage);
			sift_compact_release_outputs_quiet(rel, part_id, run->out, run->nout);
			sift_fsm_note_orphans(&rel->rd_locator);
		}
		RESUME_INTERRUPTS();
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	SIFT_COMPACT_NOTE(res, action == SIFT_COMPACT_JOIN_ONLY, done);
	MemoryContextSwitchTo(old);
	sift_mem_end(&mem);
	return done;
}
