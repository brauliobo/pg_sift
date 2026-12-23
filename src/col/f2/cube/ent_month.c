/*
 * col/f2/cube/ent_month.c - entity-month summaries with sparse-cardinality rejection and base-16 compaction of LZ4-framed spills;
 * the rows of keys that do not fit go to hash partitions (ent_month_part.c), folded one at a time at the end.
 */
/* check-memory: allow-allocs entity-month accumulator spills sorted LZ4 runs to BufFile past budget */
#include "core/host.h"
#include "storage/buffile.h"
#include "storage/fd.h"

#include <math.h>

#include "core/bounds.h"
#include "col/compress.h"
#include "col/f2/cube/ent_month_int.h"
#include "col/f2/cube/leaf_f8.h"
#include "core/cmp.h"
#include "core/errctx.h"
#include "core/hash.h"
#include "core/f2/gate.h"
#include "core/limits.h"
#include "core/tempfile.h"

#define EM_FRAME_BLK	(64 * 1024)

static inline void
em_hll_add(uint8 hll[EM_HLL_M], uint64 h)
{
	const uint32 reg = (uint32) (h >> (64 - EM_HLL_BITS));
	const uint64 w = h & ((UINT64CONST(1) << (64 - EM_HLL_BITS)) - 1);
	const uint8 rho = w == 0 ? (uint8) (64 - EM_HLL_BITS + 1) : (uint8) (__builtin_clzll(w) - EM_HLL_BITS + 1);

	if (rho > hll[reg])
		hll[reg] = rho;
}

static void
em_hll_union(SiftEntityMonthAcc *a)
{
	sift_phase_visit(sift_resource_id(scope_build_members, em_hll_union_visits, count));
	if (a->shared_hll == NULL)
		return;
	for (uint32 i = 0; i < EM_HLL_M; i++)
	{
		uint8      *reg = &a->shared_hll[i];
		uint8		v = __atomic_load_n(reg, __ATOMIC_RELAXED);

		while (v < a->hll[i] && !__atomic_compare_exchange_n(reg, &v, a->hll[i], false, __ATOMIC_RELAXED, __ATOMIC_RELAXED))
			;
		a->hll[i] = Max(a->hll[i], v);
	}
}

typedef struct EmFrameHdr
{
	uint32		raw_len;
	uint32		comp_len;		/* 0: uncompressed raw_len bytes follow */
} EmFrameHdr;

static inline SiftScopeShape
em_shape(SiftScopeShape s)
{
	SiftScopeShape out = {.nmeas = s.nmeas,.ndims = s.ndims,.float_meas = s.float_meas,.bin_meas = s.bin_meas,.nrollups = s.nrollups,.minmax = s.minmax,.dim_bins = s.dim_bins && sift_mm_any(s.bin_meas) && (s.ndims > 0 || s.nrollups > 0)};

	memcpy(out.rollup, s.rollup, sizeof(out.rollup));
	return out;
}

static inline SiftScopeDim *em_slot_dims(const SiftEntityMonthAcc *a, uint32 dim_slot) { return a->slot_dims + (Size) dim_slot * a->ndim_all; }

static void
em_release_dims(SiftEntityMonthAcc *a, bool free_arr)
{
	for (uint32 i = 0; i < a->n * a->ndim_all && a->slot_dims != NULL; i++)
		sift_sdim_release(&a->slot_dims[i]);
	a->dim_bytes = 0;
	if (free_arr && a->slot_dims != NULL)
	{
		pfree(a->slot_dims);
		a->slot_dims = NULL;
	}
}

static inline uint32 em_hash(const EmKey *k) { uint64 h = sift_em_hash64(k); return (uint32) (h ^ (h >> 32)); }
static inline bool em_too_sparse(const SiftEntityMonthAcc *a) { return a->max_entries != UINT32_MAX && sift_em_hll_estimate(a->hll) > (double) a->max_entries + (double) (a->max_entries / 4); }
static int em_slot_cmp(const void *a, const void *b) { return em_key_cmp(&((const EmSlotHdr *) a)->k, &((const EmSlotHdr *) b)->k); }
static inline char *em_slot_at(const SiftEntityMonthAcc *a, uint32 idx) { return a->slots + (Size) idx * a->slot_size; }
static inline EmLeaf *em_slot_leaves(char *slot) { return (EmLeaf *) (slot + sizeof(EmSlotHdr)); }
static inline uint32 *em_slot_dmasks(const SiftEntityMonthAcc *a, char *slot) { return (uint32 *) (slot + sizeof(EmSlotHdr) + (Size) a->shape.nmeas * sizeof(EmLeaf)); }
static inline uint64 *em_slot_bins(const SiftEntityMonthAcc *a, char *slot, int8 bslot) { return (uint64 *) (slot + sizeof(EmSlotHdr) + (Size) a->shape.nmeas * sizeof(EmLeaf) + ((Size) ((a->shape.nmeas + 1U) & ~1U)) * sizeof(uint32)) + (Size) bslot * 5; }
static inline double em_bits_double(int64 v) { double d; memcpy(&d, &v, sizeof(d)); return d; }

static void
em_slot_to_cube(SiftEntityMonthAcc *a, const char *slot, SiftScopeCubeAcc *dst, SiftScopeLeafAgg *leaf)
{
	const EmSlotHdr *h = (const EmSlotHdr *) slot;
	const EmLeaf *el = (const EmLeaf *) (slot + sizeof(EmSlotHdr));

	sift_scube_view(dst, a->shape, leaf);
	dst->row_count = h->row_count;
	dst->time_min = h->time_min;
	dst->time_max = h->time_max;
	dst->time_nn = h->time_nn;
	dst->time_min_cnt = h->time_min_cnt;
	dst->time_max_cnt = h->time_max_cnt;
	dst->has_time = h->has_time != 0;
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg *l = &dst->leaf[m];
		const bool	fl = sift_mm_test(a->shape.float_meas, m);

		l->zflags = (fl ? SIFT_SLA_FLOAT : 0) |
			(sift_mm_test(h->skip_mask, m) ? SIFT_SLA_SKIP : 0) |
			(sift_mm_test(h->bin_mask, m) ? SIFT_SLA_BINS : 0);
		l->nnull = el[m].nnull;
		l->min = el[m].min;
		l->max = el[m].max;
		l->min_cnt = el[m].min_cnt;
		l->max_cnt = el[m].max_cnt;
		if (fl)
			l->sum_f = el[m].sum_f;
		else
			l->sum = el[m].sum;
		if (sift_mm_test(h->bin_mask, m))
			memcpy(l->bin_n, em_slot_bins(a, (char *) slot, a->bin_slot[m]), sizeof(l->bin_n));
	}
	if (a->slot_dims != NULL)
	{
		SiftScopeDim *sd = em_slot_dims(a, h->dim_slot);

		/* Sort slot dims in place before shallow-copying into dst so sift_sdim_sort frees sd->ht here, not in a local copy later double-freed by em_release_dims. */
		for (uint32 i = 0; i < a->ndim_all; i++)
			sift_sdim_sort(&a->shape, &sd[i]);
		for (uint32 d = 0; d < a->shape.ndims; d++)
			dst->dim[d] = sd[d];
		for (uint32 r = 0; r < a->shape.nrollups; r++)
			dst->rollup[r] = sd[a->shape.ndims + r];
	}
}

void
sift_em_slot_add_row(SiftEntityMonthAcc *a, char *slot, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map)
{
	EmSlotHdr  *h = (EmSlotHdr *) slot;
	EmLeaf	   *el = em_slot_leaves(slot);
	const SiftScopeShape *sh = &a->shape;
	bool		valid[SIFT_SCOPE_MEAS_CAP];

	for (uint32 m = 0; m < sh->nmeas; m++)
	{
		valid[m] = false;
		if (r->meas[m] == NULL || (r->meas_null[m] != NULL && r->meas_null[m][row] == SIFT_MEAS_ASIDE))
		{
			sift_mm_set(&h->skip_mask, m);
			continue;
		}
		if (r->meas_null[m] != NULL && r->meas_null[m][row])
		{
			el[m].nnull++;
			if (a->bin_slot[m] >= 0 && a->has_cut)
				sift_mm_set(&h->bin_mask, m);
			continue;
		}
		valid[m] = true;
		{
			const int64 v = r->meas[m][row];
			const bool	first = h->row_count == el[m].nnull;

			if (sift_mm_test(sh->float_meas, m))
			{
				if (!sift_scube_f8_add(&el[m].sum_f, em_bits_double(v)))
					sift_mm_set(&h->skip_mask, m);
			}
			else
				el[m].sum += v;
			sift_em_leaf_add_one(sh, m, first, v, &el[m]);
			if (a->bin_slot[m] >= 0 && a->has_cut)
			{
				SiftScopeLeafAgg tmp = {0};

				sift_scube_shape_bin_add(sh, a->bin_cut, &tmp, m, v);
				if (tmp.zflags & SIFT_SLA_BINS)
				{
					uint64	   *bn = em_slot_bins(a, slot, a->bin_slot[m]);

					for (int b = 0; b < 5; b++)
						bn[b] += tmp.bin_n[b];
					sift_mm_set(&h->bin_mask, m);
				}
			}
		}
	}
	if (a->slot_dims != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(a->mcxt);

		sift_scube_dim_add_row(sh, em_slot_dims(a, h->dim_slot), r, row, valid, map, a->has_cut ? a->bin_cut : NULL, &a->dim_bytes);
		MemoryContextSwitchTo(old);
	}
	if (r->time != NULL && (r->time_null == NULL || !r->time_null[row]))
		sift_em_time_add(h, r->time[row], r->time[row], 1, 1, 1), sift_em_dm_add_row(h, em_slot_dmasks(a, slot), sh, valid, r->time[row]);
	else
		h->day_unknown = 1;
	h->row_count++;
}

static void
em_slot_add_cube(SiftEntityMonthAcc *a, char *slot, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map, bool track_day)
{
	EmSlotHdr  *h = (EmSlotHdr *) slot;
	EmLeaf	   *el = em_slot_leaves(slot);
	const SiftScopeShape *sh = &a->shape;

	for (uint32 m = 0; m < sh->nmeas; m++)
	{
		const SiftScopeLeafAgg *o = &src->leaf[m];
		bool		dst_has,
					src_has;

		if (o->zflags & SIFT_SLA_SKIP)
		{
			sift_mm_set(&h->skip_mask, m);
			if (sift_mm_test(sh->float_meas, m))
				el[m].sum_f += o->sum_f;
			continue;
		}
		dst_has = h->row_count > el[m].nnull;
		src_has = src->row_count > o->nnull;
		sift_em_leaf_merge(sh, m, dst_has, src_has, &el[m], o);
		el[m].nnull += o->nnull;
		if (sift_mm_test(sh->float_meas, m))
		{
			if (!sift_scube_f8_add(&el[m].sum_f, o->sum_f))
				sift_mm_set(&h->skip_mask, m);
		}
		else
			el[m].sum += o->sum;
		if (a->bin_slot[m] >= 0)
		{
			if ((o->zflags & SIFT_SLA_BINS) && (h->row_count == 0 || sift_mm_test(h->bin_mask, m)))
			{
				uint64	   *bn = em_slot_bins(a, slot, a->bin_slot[m]);

				for (int b = 0; b < 5; b++)
					bn[b] += o->bin_n[b];
				sift_mm_set(&h->bin_mask, m);
			}
			else
				sift_mm_clear(&h->bin_mask, m);
		}
	}
	if (a->slot_dims != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(a->mcxt);

		sift_scube_dim_merge_dims(sh, em_slot_dims(a, h->dim_slot), src, map, &a->dim_bytes);
		MemoryContextSwitchTo(old);
	}
	if (src->has_time)
		sift_em_time_add(h, src->time_min, src->time_max, src->time_nn, src->time_min_cnt, src->time_max_cnt);
	if (track_day)
		sift_em_dm_add_cube(h, em_slot_dmasks(a, slot), sh, src);
	h->row_count += src->row_count;
}

void
sift_em_merge_slot(SiftEntityMonthAcc *a, char *dst_slot, char *src_slot)
{
	SiftScopeCubeAcc cube;
	SiftScopeLeafAgg leaf[SIFT_SCOPE_MEAS_CAP];
	em_slot_to_cube(a, src_slot, &cube, leaf);
	em_slot_add_cube(a, dst_slot, &cube, NULL, false);
	sift_em_dm_merge_slot((EmSlotHdr *) dst_slot, em_slot_dmasks(a, dst_slot), (const EmSlotHdr *) src_slot, em_slot_dmasks(a, src_slot), a->shape.nmeas);
	if (a->slot_dims != NULL)
	{
		SiftScopeDim *ds = em_slot_dims(a, ((EmSlotHdr *) src_slot)->dim_slot);

		for (uint32 i = 0; i < a->ndim_all; i++)
			sift_sdim_release(&ds[i]);
	}
}

static void em_rehash(SiftEntityMonthAcc *a, uint32 cap)
{
	Size		sz = sizeof(uint32) * (Size) cap;

	if (a->ht != NULL)
		pfree(a->ht);
	a->ht_cap = cap;
	/* check-memory: allow bounded by a->budget (spills via sift_em_spill before doubling past budget) */
	a->ht = sz > MaxAllocSize ? MemoryContextAllocHuge(a->mcxt, sz) : MemoryContextAllocZero(a->mcxt, sz);
	if (sz > MaxAllocSize)
		memset(a->ht, 0, sz);
	for (uint32 i = 0; i < a->n; i++)
	{
		const EmSlotHdr *h = (const EmSlotHdr *) em_slot_at(a, i);
		uint32		at = em_hash(&h->k) & (cap - 1);

		while (a->ht[at] != 0)
			at = (at + 1) & (cap - 1);
		a->ht[at] = i + 1;
	}
}

void sift_em_rehash(SiftEntityMonthAcc *a, uint32 cap) { em_rehash(a, cap); }

SiftEntityMonthAcc *
sift_em_begin(MemoryContext mcxt, SiftScopeShape shape, const double (*bin_cut)[2], Size budget, uint64 nrows)
{
	SiftEntityMonthAcc *a = MemoryContextAllocZero(mcxt, sizeof(*a));

	a->mcxt = mcxt;
	a->shape = em_shape(shape);
	a->ndim_all = a->shape.ndims + a->shape.nrollups;
	a->has_cut = bin_cut != NULL;
	if (!a->has_cut)
		a->shape.dim_bins = false;
	else
		memcpy(a->bin_cut, bin_cut, sizeof(a->bin_cut));
	a->max_entries = nrows == 0 ? UINT32_MAX : (uint32) Min(nrows / SIFT_ENT_MONTH_MIN_ROWS, UINT32_MAX);
	for (uint32 m = 0; m < SIFT_SCOPE_MEAS_CAP; m++)
		a->bin_slot[m] = (m < a->shape.nmeas && sift_mm_test(a->shape.bin_meas, m)) ? (int8) a->nbins++ : -1;
	a->slot_size = sizeof(EmSlotHdr) + (Size) a->shape.nmeas * sizeof(EmLeaf) + ((Size) ((a->shape.nmeas + 1U) & ~1U)) * sizeof(uint32) + (Size) a->nbins * 5 * sizeof(uint64);
	a->budget = Max((Size) sift_limit_or(scope_em_budget, Max(budget, SIFT_EM_MIN_BUDGET)), 256 * sizeof(uint32) + sift_em_slot_width(a));
	a->fan_in = (uint32) Min((Size) EM_FAN_IN, Max((Size) 16, a->budget / (2 * BLCKSZ)));
	a->frame_blk = (uint32) Min(EM_FRAME_BLK, Max(BLCKSZ, a->budget / (2 * a->fan_in)));
	for (a->nparts = EM_PARTS_MAX; a->nparts >= 2 && (Size) a->nparts * EM_PART_MEM * 4 > a->budget; a->nparts /= 2)
		;
	a->nparts = temp_file_limit != 0 && a->nparts >= 2 ? a->nparts : 0;
	a->part_bits = (uint32) pg_ceil_log2_32(Max(a->nparts, 1));
	return a;
}

void sift_em_share(SiftEntityMonthAcc *a, volatile uint32 *flag, uint8 *hll) { a->abort_flag = flag; a->shared_hll = hll; }
void sift_em_set_shard(SiftEntityMonthAcc *a, uint32 shard_id, uint32 shard_n) { if (a != NULL) { a->shard_id = shard_id; a->shard_n = shard_n; } }

static void
em_close_runs(SiftEntityMonthAcc *a, void (*close_file) (BufFile *volatile *))
{
	for (uint32 r = 0; r < a->nruns; r++)
		close_file(&a->runs[r].f);
	a->nruns = 0;
	a->spills = 0;
}

static void
em_drop(SiftEntityMonthAcc *a, void (*close_file) (BufFile *volatile *))
{
	if (a == NULL || a->sparse)
		return;
	em_release_dims(a, true);
	a->n = 0;
	sift_em_cache_clear(a);
	em_close_runs(a, close_file);
	sift_em_close_parts(a, close_file);
	if (a->slots != NULL)
	{
		pfree(a->slots);
		a->slots = NULL;
		a->cap = 0;
	}
	if (a->ht != NULL)
	{
		pfree(a->ht);
		a->ht = NULL;
		a->ht_cap = 0;
	}
	a->sparse = true;
	if (a->abort_flag != NULL)
		__atomic_store_n(a->abort_flag, 1, __ATOMIC_RELAXED);
#ifdef SIFT_TESTING
	sift_f2_scope_proj_em_stats.em_sparse_drops++;
#endif
}

/* The entries hold too few rows each or a granule was skipped: drop the summary so reads scan the parts */
void sift_em_drop(SiftEntityMonthAcc *a) { em_drop(a, sift_buffile_close); }
void sift_em_drop_unwind(SiftEntityMonthAcc *a) { em_drop(a, sift_buffile_close_unwind); }

static inline int em_spill_codec(void) { return sift_colz_available(SIFT_CC_ALG_ZSTD) ? SIFT_CC_ALG_ZSTD : SIFT_CC_ALG_LZ4; }

void
sift_em_flush_frame(BufFile *f, StringInfo fbuf)
{
	EmFrameHdr	fh;
	char	   *packed = NULL;
	const char *body = fbuf->data;
	uint32		wlen = (uint32) fbuf->len;
	const int	codec = em_spill_codec();

	if (fbuf->len == 0)
		return;
	CHECK_FOR_INTERRUPTS();
	fh.raw_len = (uint32) fbuf->len;
	fh.comp_len = 0;
	if (sift_colz_available(codec))
	{
		Size		cap = sift_colz_bound(codec, fbuf->len);
		Size		clen;

		packed = palloc(cap);
		clen = sift_colz_compress(codec, codec == SIFT_CC_ALG_ZSTD ? 5 : 0, fbuf->data, fbuf->len, packed, cap);
		if (clen > 0 && clen < (Size) fbuf->len)
		{
			fh.comp_len = (uint32) clen;
			body = packed;
			wlen = (uint32) clen;
		}
	}
	BufFileWrite(f, &fh, sizeof(fh));
	BufFileWrite(f, body, wlen);
	if (packed != NULL)
		pfree(packed);
	resetStringInfo(fbuf);
}

void
sift_em_frame_next(BufFile *f, EmFrameIn *in)
{
	EmFrameHdr	fh;

	CHECK_FOR_INTERRUPTS();
	BufFileReadExact(f, &fh, sizeof(fh));
	if (fh.raw_len > in->cap)
	{
		in->cap = fh.raw_len;
		in->buf = in->buf == NULL ? palloc(in->cap) : repalloc(in->buf, in->cap);
	}
	if (fh.comp_len > 0)
	{
		char	   *packed = palloc(fh.comp_len);

		BufFileReadExact(f, packed, fh.comp_len);
		SIFT_INVARIANT(sift_colz_decompress(em_spill_codec(), packed, fh.comp_len, in->buf, fh.raw_len),
					   "entity_month: damaged compressed spill frame");
		pfree(packed);
	}
	else
		BufFileReadExact(f, in->buf, fh.raw_len);
	in->pos = 0;
	in->len = fh.raw_len;
}

/* A run being written: its records go out a frame at a time */
typedef struct EmRunWriter
{
	EmSpillRun	run;
	uint64		prev;
	StringInfoData cb;
	StringInfoData fbuf;
	uint32		frame_blk;
} EmRunWriter;

static void
em_run_begin(EmRunWriter *w, uint32 frame_blk)
{
	w->run = (EmSpillRun) {.f = BufFileCreateTemp(false)};
	w->frame_blk = frame_blk;
	initStringInfo(&w->cb);
	initStringInfo(&w->fbuf);
}

static bool
em_run_put(void *arg, const EmKey *k, const SiftScopeCubeAcc *cube, const SiftEmDayMasks *dm)
{
	EmRunWriter *w = arg;
	uint32		clen, rec_len;
	uint8		dm_tag;
	uint16		dm_bytes;

	resetStringInfo(&w->cb);
	sift_scube_write(&w->cb, cube);
	clen = (uint32) w->cb.len;
	dm_tag = dm != NULL ? sift_em_dm_encode(dm, cube->shape.nmeas, &w->cb) : 0;
	dm_bytes = (uint16) ((uint32) w->cb.len - clen);
	rec_len = 24U + (uint32) w->cb.len;
	if (w->fbuf.len > 0 && (uint32) w->fbuf.len + rec_len > w->frame_blk)
		sift_em_flush_frame(w->run.f, &w->fbuf);
	sift_em_rec_put(&w->fbuf, (uint64) k->entity_id - w->prev, k->month_id, k->part_id, k->is_excl, clen, dm_bytes, dm_tag == SIFT_EM_DM_WIDE_LEN);
	w->prev = (uint64) k->entity_id;
	appendBinaryStringInfo(&w->fbuf, w->cb.data, w->cb.len);
	w->run.n++;
	return true;
}

static void
em_run_end(SiftEntityMonthAcc *a, EmRunWriter *w, uint32 first)
{
	Assert(first < EM_MAX_RUNS);
	a->runs[first] = w->run;
	a->nruns = first + 1;
	w->run.f = NULL;
	pfree(w->fbuf.data);
	pfree(w->cb.data);
}

typedef bool (*EmEmitFn) (void *arg, const EmKey *k, const SiftScopeCubeAcc *cube, const SiftEmDayMasks *dm);
static bool em_merge(SiftEntityMonthAcc *a, uint32 first, EmEmitFn emit, void *arg);
static void em_fill_slots(SiftEntityMonthAcc *a, EmRunWriter *w);

/* A run written from slots or compacted runs: the writer is not a local of the PG_TRY, and its file is closed quietly when the write raises */
static void
em_write_run(SiftEntityMonthAcc *a, uint32 first, MemoryContext cx)
{
	EmRunWriter *w = palloc0(sizeof(EmRunWriter));

	PG_TRY();
	{
		em_run_begin(w, a->frame_blk);
		if (first == a->nruns)
			em_fill_slots(a, w);
		else
		{
			SIFT_F2_GATE(SIFT_F2_GATE_SCOPE_EM);
			(void) em_merge(a, first, em_run_put, w);
		}
		sift_em_flush_frame(w->run.f, &w->fbuf);
#ifdef SIFT_TESTING
		int			fileno;
		off_t		offset;

		BufFileTell(w->run.f, &fileno, &offset);
		elog(DEBUG1, "sift entity-month spill: " UINT64_FORMAT " records, %d segments, %lld bytes",
			 w->run.n, fileno, (long long) offset);
#endif
		em_run_end(a, w, first);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_buffile_close_unwind(&w->run.f);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	pfree(w);
}

static void
em_fill_slots(SiftEntityMonthAcc *a, EmRunWriter *w)
{
	SiftScopeLeafAgg leaf[SIFT_SCOPE_MEAS_CAP];

	sift_em_cache_clear(a);
	qsort(a->slots, a->n, a->slot_size, em_slot_cmp);
	for (uint32 i = 0; i < a->n; i++)
	{
		const char *slot = em_slot_at(a, i);
		SiftScopeCubeAcc cube;
		SiftEmDayMasks dm;

		if ((i & (EM_CHECK_STRIDE - 1)) == 0)
			CHECK_FOR_INTERRUPTS();
		em_slot_to_cube(a, slot, &cube, leaf);
		sift_em_dm_from_slot((const EmSlotHdr *) slot, em_slot_dmasks(a, (char *) slot), a->shape.nmeas, &dm);
		(void) em_run_put(w, &((const EmSlotHdr *) slot)->k, &cube, &dm);
	}
}

void
sift_em_spill(SiftEntityMonthAcc *a)
{
	MemoryContext old;

	sift_phase_visit(sift_resource_id(scope_build_members, em_spill_visits, count));
	if (a->n == 0)
		return;
	em_hll_union(a);
	if (temp_file_limit == 0 || sift_em_aborted(a) || em_too_sparse(a) || sift_em_part_local_sparse(a))
	{
		if (temp_file_limit != 0 && !sift_em_aborted(a) && sift_em_collapse_parts(a))
		{
			if (sift_em_mem_used(a) <= a->budget)
				return;
		}
		else
		{
			sift_em_drop(a);
			return;
		}
	}
	old = MemoryContextSwitchTo(a->mcxt);
	/* The slots are the last input of the lowest tier. Higher tiers consume only files. */
	uint64		count = ++a->spills;

	em_write_run(a, a->nruns - (count % a->fan_in == 0 ? a->fan_in - 1 : 0), old);
	em_release_dims(a, false);
	a->n = 0;
	sift_em_cache_clear(a);
	while (count % ((uint64) a->fan_in * a->fan_in) == 0)
	{
		em_write_run(a, a->nruns - a->fan_in, old);
		count /= a->fan_in;
	}
	if (a->ht != NULL)
		memset(a->ht, 0, sizeof(uint32) * a->ht_cap);
	MemoryContextSwitchTo(old);
}

char *
sift_em_get(SiftEntityMonthAcc *a, EmKey k, bool part_ok)
{
	const int64 entity_id = k.entity_id;
	const int32 month_id = k.month_id;
	const uint8 is_excl = k.is_excl;
	uint64		h64;
	uint32		at, cap = a->cap;
	char	   *slot;

	if (a->sparse)
		return NULL;
	if (a->drop_part_id)
		k.part_id = 0;
	if ((slot = sift_em_cache_hit(a, &k)) != NULL)
	{
		sift_em_test_note_slot_cache_hit();
		return slot;
	}
	if (a->ht_cap == 0)
		em_rehash(a, 256);
	h64 = sift_em_hash64(&k);
	at = (uint32) (h64 ^ (h64 >> 32)) & (a->ht_cap - 1);
	while (a->ht[at] != 0)
	{
		uint32		idx = a->ht[at] - 1;
		EmSlotHdr  *h = (EmSlotHdr *) em_slot_at(a, idx);

		if (h->k.entity_id == entity_id && h->k.month_id == month_id && h->k.is_excl == is_excl && h->k.part_id == k.part_id)
		{
			sift_em_cache_set(a, &k, idx);
			return (char *) h;
		}
		at = (at + 1) & (a->ht_cap - 1);
	}
	if (a->n == a->max_entries)
	{
		if (sift_em_collapse_parts(a)) return sift_em_get(a, (EmKey) {entity_id, 0, month_id, is_excl}, part_ok);
		sift_em_drop(a);
		return NULL;
	}
	em_hll_add(a->hll, h64);
	if (!a->drop_part_id)
		em_hll_add(a->global_hll, sift_em_hash64(&(EmKey) {entity_id, 0, month_id, is_excl}));
	if ((++a->hll_adds & (EM_CHECK_STRIDE - 1)) == 0)
	{
		em_hll_union(a);
		if (em_too_sparse(a))
		{
			if (sift_em_collapse_parts(a)) return sift_em_get(a, (EmKey) {entity_id, 0, month_id, is_excl}, part_ok);
			sift_em_drop(a);
			return NULL;
		}
	}
	if (part_ok && a->n > 0 && sift_em_mem_used(a) + sift_em_slot_width(a) > a->budget && sift_em_part_open(a))
		return NULL;
	if (a->n == a->cap || (uint64) (a->n + 1) * 2 > a->ht_cap)
	{
		const Size width = sift_em_slot_width(a);
		const uint32 next_ht = (uint64) (a->n + 1) * 2 > a->ht_cap ? a->ht_cap * 2 : a->ht_cap;
		const Size overhead = (Size) next_ht * sizeof(uint32) + a->dim_bytes + (Size) a->nparts * EM_PART_MEM;
		const Size slot_budget = (a->ndim_all > 0 || a->nparts > 0) ? a->budget / 2 : a->budget;

		if (a->n == a->cap)
			cap = Min(a->cap == 0 ? 64U : (uint64) a->cap * 2, a->max_entries);
		/* The slots, the table and the partitions take half the budget when dimensions or partitions are active */
		cap = Max(Max(a->cap, 1U), Min(cap, (slot_budget - Min(slot_budget, overhead - a->dim_bytes)) / width));
		if (a->n > 0 && (cap == a->n || (Size) cap * width + overhead > a->budget))
		{
			if (part_ok && sift_em_part_open(a))
				return NULL;
			sift_em_spill(a);
			if (a->sparse) return NULL;
			if (a->n > 0 || (a->drop_part_id && k.part_id != 0)) return sift_em_get(a, k, part_ok);
			at = (uint32) (h64 ^ (h64 >> 32)) & (a->ht_cap - 1);
			cap = a->cap;
		}
	}
	if (cap > a->cap)
	{
		Size		sz = (Size) cap * a->slot_size;

		a->cap = cap;
		/* check-memory: allow bounded by a->budget (spills via sift_em_spill before doubling past budget) */
		a->slots = a->slots == NULL ? MemoryContextAllocHuge(a->mcxt, sz) : repalloc_huge(a->slots, sz);
		if (a->ndim_all > 0)
		{
			Size		dsz = (Size) a->cap * a->ndim_all * sizeof(SiftScopeDim);

			/* check-memory: allow bounded by a->budget (included in proj above, spills via sift_em_spill) */
			a->slot_dims = a->slot_dims == NULL ? MemoryContextAllocHuge(a->mcxt, dsz) : repalloc_huge(a->slot_dims, dsz);
		}
	}
	slot = em_slot_at(a, a->n);
	memset(slot, 0, a->slot_size);
	((EmSlotHdr *) slot)->k = k;
	((EmSlotHdr *) slot)->dim_slot = a->n;
	if (a->slot_dims != NULL)
	{
		SiftScopeDim *ds = em_slot_dims(a, a->n);

		memset(ds, 0, sizeof(SiftScopeDim) * a->ndim_all);
		sift_scube_dim_init_arr(&a->shape, ds);
	}
	a->n++;
	if ((uint64) a->n * 2 > a->ht_cap)
		sift_em_rehash(a, a->ht_cap * 2);
	else
		a->ht[at] = a->n;
	sift_em_cache_set(a, &k, a->n - 1);
	return slot;
}

void
sift_em_add_cube_map(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map)
{
	char	   *slot;

	if (a == NULL || a->sparse || src->row_count == 0)
		return;
	if (a->shard_n > 1 && ((uint64) entity_id % a->shard_n) != a->shard_id)
		return;
	if ((++a->calls & (EM_CHECK_STRIDE - 1)) == 0 && sift_em_aborted(a))
		return;
	if (a->n > 0 && sift_em_mem_used(a) > a->budget)
		sift_em_spill(a);
	slot = sift_em_get(a, (EmKey) {entity_id, a->cur_part_id, month_id, is_excl}, false);
	if (slot != NULL)
		em_slot_add_cube(a, slot, src, map, true);
}

void sift_em_set_part(SiftEntityMonthAcc *a, uint64 part_id) { if (a != NULL && !a->drop_part_id && a->cur_part_id != part_id) { a->cur_part_id = part_id; if (part_id != 0) a->nparts_seen++; } }
void sift_em_add_cube(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl, const SiftScopeCubeAcc *src) { sift_em_add_cube_map(a, entity_id, month_id, is_excl, src, NULL); }

void
sift_em_add_row_map(SiftEntityMonthAcc *a, int64 entity_id, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map, uint8 is_excl)
{
	EmKey		k = {entity_id, a != NULL ? a->cur_part_id : 0, SIFT_SCOPE_NO_MONTH, is_excl};

	if (a == NULL || a->sparse)
		return;
	if (a->shard_n > 1 && ((uint64) entity_id % a->shard_n) != a->shard_id)
		return;
	if ((++a->calls & (EM_CHECK_STRIDE - 1)) == 0 && sift_em_aborted(a))
		return;
	if (r->time != NULL && (r->time_null == NULL || !r->time_null[row]))
		k.month_id = sift_scope_month_of(r->time[row]);
	sift_em_add_row_key(a, &k, r, row, map);
}

void sift_em_add_row(SiftEntityMonthAcc *a, int64 entity_id, const SiftScopeRows *r, uint32 row, uint8 is_excl) { sift_em_add_row_map(a, entity_id, r, row, NULL, is_excl); }

/* The rows of the granule, each in its month: false, folding nothing, when the source decodes no rows */
static bool
fold_rows(SiftEntityMonthAcc *a, const SiftScopeGranSource *src, uint32 gidx, int64 entity_id, uint8 is_excl)
{
	SiftScopeRows rows = {0};
	const SiftScopeDictMap *map = NULL;

	if (src->rows == NULL)
		return false;
	src->rows(src->arg, gidx, &rows, &map);
	for (uint32 r = 0; r < rows.n; r++)
		sift_em_add_row_map(a, entity_id, &rows, r, map, is_excl);
	return true;
}

bool
sift_em_fold_granule(SiftEntityMonthAcc *a, const SiftScopeGranSource *src, uint32 gidx, const SiftScopeGranHead *h, const SiftScopeGranCube *gc,
					 bool by_month, uint8 is_excl)
{
	const int64 entity_id = h->member.min;
	SiftScopeGranCube own = {0};

	if (!sift_em_live(a))
		return false;

	if (by_month && h->time.nnull > 0 && h->time.nnull < h->nrows && fold_rows(a, src, gidx, entity_id, is_excl))
		return true;
	if (gc == NULL)
	{
		src->cube(src->arg, gidx, &own);
		gc = &own;
	}
	if (by_month && gc->months != NULL && gc->months->n > 0)
		for (uint32 i = 0; i < gc->months->n; i++)
			sift_em_add_cube_map(a, entity_id, gc->months->e[i].month_id, is_excl, &gc->months->e[i].cube, gc->map);
	else if (by_month && h->time.nnull == 0 && h->nrows > 0 && fold_rows(a, src, gidx, entity_id, is_excl))
		return true;
	else if (gc->all != NULL && gc->all->row_count > 0)
		sift_em_add_cube_map(a, entity_id, SIFT_SCOPE_NO_MONTH, is_excl, gc->all, gc->map);
	return false;
}

/* Per-run cursor for k-way heap merge of LZ4-framed BufFiles + optional in-memory sorted slots */
typedef struct EmCursor
{
	SiftEntityMonthAcc *acc;
	BufFile   **run_f;			/* points to a->runs[r].f for early BufFileClose */
	uint32		mem_pos;
	uint64		rem;
	EmKey		k;
	SiftScopeCubeAcc cube;
	SiftEmDayMasks dm;
	SiftScopeLeafAgg *leaf;		/* the leaves of a cube of a slot in memory */
	EmFrameIn	in;
	bool		valid;
} EmCursor;

static void
em_cursor_close_run(EmCursor *c)
{
	if (c->run_f != NULL)
		sift_buffile_close(c->run_f);
	if (c->in.buf != NULL)
	{
		pfree(c->in.buf);
		c->in = (EmFrameIn) {0};
	}
}

static void
em_cursor_next(EmCursor *c)
{
	uint32		clen;
	uint16		dmlen = 0;
	bool		dm_wide = false;

	if (c->valid && c->run_f != NULL)
		sift_scube_free(&c->cube);
	c->valid = false;
	if (c->rem == 0)
	{
		em_cursor_close_run(c);
		return;
	}
	c->rem--;
	if (c->run_f == NULL)
	{
		const char *slot = em_slot_at(c->acc, c->mem_pos++);

		c->k = ((const EmSlotHdr *) slot)->k;
		em_slot_to_cube(c->acc, slot, &c->cube, c->leaf);
		sift_em_dm_from_slot((const EmSlotHdr *) slot, em_slot_dmasks(c->acc, (char *) slot), c->acc->shape.nmeas, &c->dm);
		c->valid = true;
		return;
	}
	if (c->in.pos >= c->in.len)
		sift_em_frame_next(*c->run_f, &c->in);
	clen = sift_em_rec_get(&c->in, &c->k, &dmlen, &dm_wide);
	if (c->acc != NULL && c->acc->drop_part_id)
		c->k.part_id = 0;
	SIFT_INVARIANT(c->in.pos + clen + dmlen <= c->in.len, "entity_month: truncated spill cube");
	SIFT_INVARIANT(sift_scube_read(c->in.buf + c->in.pos, clen, &c->cube), "entity_month: damaged spill cube");
	c->in.pos += clen;
	if (dmlen > 0) { SIFT_INVARIANT(sift_em_dm_decode(c->in.buf + c->in.pos, dmlen, dm_wide, &c->dm), "entity_month: damaged spill day mask"); c->in.pos += dmlen; }
	else c->dm = (SiftEmDayMasks) {0};
	c->valid = true;
	if (c->rem == 0)
		em_cursor_close_run(c);
}

static inline bool
em_cur_before(const EmCursor *cur, const uint32 *a, const uint32 *b)
{
	return em_key_cmp(&cur[*a].k, &cur[*b].k) < 0;
}

SIFT_DEFINE_HEAP(em_heap, uint32, const EmCursor *, em_cur_before)

/* Merge the run suffix and in-memory slots in key order, consuming the inputs and summing equal keys. */
static bool
em_merge(SiftEntityMonthAcc *a, uint32 first, EmEmitFn emit, void *arg)
{
	uint32		nruns = a->nruns - first;
	uint32		nc = nruns + (a->n > 0 ? 1 : 0);
	Size		cur_bytes = MAXALIGN(Max(nc, 1) * sizeof(EmCursor));
	EmCursor   *cur = palloc0(cur_bytes + (Size) a->shape.nmeas * sizeof(SiftScopeLeafAgg));
	uint32	   *heap = palloc(Max(nc, 1) * sizeof(uint32));
	uint32		hsize = 0;
	uint32		nout = 0;
	bool		ok = true;

	if (a->n > 0)
		sift_em_cache_clear(a);
	qsort(a->slots, a->n, a->slot_size, em_slot_cmp);
	for (uint32 r = 0; r < nruns; r++)
	{
		EmSpillRun *run = &a->runs[first + r];

		SIFT_INVARIANT(BufFileSeek(run->f, 0, 0, SEEK_SET) == 0, "entity_month: rewind failed");
		cur[r].acc = a;
		cur[r].run_f = &run->f;
		cur[r].rem = run->n;
		em_cursor_next(&cur[r]);
		if (cur[r].valid)
			em_heap_push(heap, (size_t) hsize++, r, cur);
	}
	if (a->n > 0)
	{
		uint32		mr = nruns;

		cur[mr].acc = a;
		cur[mr].rem = a->n;
		cur[mr].leaf = a->shape.nmeas > 0 ? (SiftScopeLeafAgg *) ((char *) cur + cur_bytes) : NULL;
		em_cursor_next(&cur[mr]);
		if (cur[mr].valid)
			em_heap_push(heap, (size_t) hsize++, mr, cur);
	}
	while (ok && hsize > 0)
	{
		EmKey		best = cur[heap[0]].k;
		SiftScopeCubeAcc acc;
		SiftEmDayMasks dm_acc = {.valid = true};

		if ((++nout & (EM_CHECK_STRIDE - 1)) == 0)
			CHECK_FOR_INTERRUPTS();
		sift_scube_init(&acc, a->shape);
		while (hsize > 0 && em_key_cmp(&cur[heap[0]].k, &best) == 0)
		{
			uint32		r = heap[0];

			sift_scube_merge(&acc, &cur[r].cube, NULL);
			sift_em_dm_merge(&dm_acc, &cur[r].dm);
			em_cursor_next(&cur[r]);
			if (cur[r].valid)
				em_heap_sift_down(heap, 0, (size_t) hsize, cur);
			else if (--hsize > 0)
			{
				heap[0] = heap[hsize];
				em_heap_sift_down(heap, 0, (size_t) hsize, cur);
			}
		}
		ok = emit(arg, &best, &acc, &dm_acc);
		sift_scube_free(&acc);
	}
	for (uint32 r = 0; r < nc; r++)
	{
		if (cur[r].valid && cur[r].run_f != NULL)
			sift_scube_free(&cur[r].cube);
		em_cursor_close_run(&cur[r]);
	}
	pfree(heap);
	pfree(cur);
	return ok;
}

typedef struct EmFinish { SiftEntityMonthAcc *a; EmOut eo; } EmFinish;

static bool
em_out_put(void *arg, const EmKey *k, const SiftScopeCubeAcc *cube, const SiftEmDayMasks *dm)
{
	EmFinish   *f = arg;

	if (f->eo.n >= f->a->max_entries)
	{
		if (f->a->abort_flag != NULL)
			__atomic_store_n(f->a->abort_flag, 1, __ATOMIC_RELAXED);
		return false;
	}
	sift_em_out_emit_cube(&f->eo, k, cube, dm);
	return true;
}

bool
sift_em_finish(SiftEntityMonthAcc *a, SiftScopeWrite *out)
{
	EmFinish	f = {.a = a};
	bool		ok;

	sift_phase_visit(sift_resource_id(scope_build_members, em_finish_visits, count));
	if (a->sparse || sift_em_aborted(a))
		return false;
	em_hll_union(a);
	if (em_too_sparse(a) && !sift_em_collapse_parts(a))
	{
		sift_em_drop(a);
		return false;
	}
	sift_em_drain_parts(a);
	if (a->sparse)
		return false;
	if (a->n == 0 && a->nruns == 0)
		return true;
	while (a->nruns + (a->n != 0) > a->fan_in)
	{
		uint32		take = 2 + (a->nruns + (a->n != 0) - 2) % (a->fan_in - 1);

		em_write_run(a, a->nruns - take + (a->n != 0), CurrentMemoryContext);
		em_release_dims(a, false);
		a->n = 0;
	}
	sift_em_out_init(&f.eo, out);
	ok = em_merge(a, 0, em_out_put, &f);
	em_release_dims(a, true);
	a->n = 0;
	sift_em_cache_clear(a);
	em_close_runs(a, sift_buffile_close);
	if (ok) sift_em_out_finish(&f.eo);
	sift_em_out_free(&f.eo);
	return ok;
}
