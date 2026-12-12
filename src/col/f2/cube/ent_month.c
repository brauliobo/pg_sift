/*
 * col/f2/cube/ent_month.c - entity-month summaries with sparse-cardinality rejection and base-8 compaction of LZ4-framed spills.
 */
/* check-memory: allow-allocs entity-month accumulator spills sorted LZ4 runs to BufFile past budget */
#include "core/host.h"
#include "storage/buffile.h"
#include "storage/fd.h"

#include <math.h>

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
#define EM_FAN_IN		8
#define EM_CHECK_STRIDE	256
#define EM_MAX_RUNS		64
#define EM_HLL_BITS		11
#define EM_HLL_M		(1U << EM_HLL_BITS)

static inline void
em_hll_add(uint8 hll[EM_HLL_M], uint64 h)
{
	const uint32 reg = (uint32) (h >> (64 - EM_HLL_BITS));
	const uint64 w = h & ((UINT64CONST(1) << (64 - EM_HLL_BITS)) - 1);
	const uint8 rho = w == 0 ? (uint8) (64 - EM_HLL_BITS + 1) : (uint8) (__builtin_clzll(w) - EM_HLL_BITS + 1);

	if (rho > hll[reg])
		hll[reg] = rho;
}

static inline double
em_hll_estimate(const uint8 hll[EM_HLL_M])
{
	const double alpha = 0.7213 / (1.0 + 1.079 / (double) EM_HLL_M);
	double		inv = 0.0, est;
	uint32		zeros = 0;

	for (uint32 i = 0; i < EM_HLL_M; i++)
	{
		inv += ldexp(1.0, -(int) hll[i]);
		zeros += (hll[i] == 0);
	}
	est = alpha * (double) EM_HLL_M * (double) EM_HLL_M / inv;
	return est <= 2.5 * (double) EM_HLL_M && zeros > 0 ? (double) EM_HLL_M * log((double) EM_HLL_M / (double) zeros) : est;
}

typedef struct EmSlotHdr
{
	EmKey		k;
	uint64		row_count;
	int64		time_min;
	int64		time_max;
	uint32		skip_mask;
	uint32		bin_mask;
	uint32		dim_slot;
	uint8		has_time;
	uint8		pad[3];
} EmSlotHdr;

StaticAssertDecl(sizeof(EmSlotHdr) % 8 == 0, "EmSlotHdr 8-byte aligned");

typedef struct EmLeaf
{
	uint64		nnull;
	int64		min;
	int64		max;
	union
	{
		SiftCI128_a8 sum;
		double		sum_f;
	};
} EmLeaf;

typedef struct EmFrameHdr
{
	uint32		raw_len;
	uint32		comp_len;		/* 0: uncompressed raw_len bytes follow */
} EmFrameHdr;

typedef struct EmSpillRun
{
	BufFile    *f;
	uint64		n;
} EmSpillRun;

struct SiftEntityMonthAcc
{
	MemoryContext mcxt;
	SiftScopeShape shape;
	bool		has_cut;		/* bin_cut holds the cuts of shape.bin_meas: else no bin is known */
	double		bin_cut[SIFT_SCOPE_MEAS_CAP][2];
	Size		budget;
	uint32		frame_blk;		/* the raw bytes of a spill frame: EM_FAN_IN of them fit in half the budget */
	Size		slot_size;
	int8		bin_slot[SIFT_SCOPE_MEAS_CAP];
	uint8		nbins;
	uint32		max_entries;
	bool		sparse;
	volatile uint32 *abort_flag;
	uint32		calls;
	uint32		hll_adds;
	uint8		hll[EM_HLL_M];
	char	   *slots;
	SiftScopeDim *slot_dims;
	uint32		ndim_all;
	Size		dim_bytes;
	uint32		n;
	uint32		cap;
	uint32	   *ht;
	uint32		ht_cap;
	EmSpillRun runs[EM_MAX_RUNS];
	uint32		nruns;
	uint64		spills;
};

static inline SiftScopeShape
em_shape(SiftScopeShape s)
{
	SiftScopeShape out = {.nmeas = s.nmeas,.ndims = s.ndims,.float_meas = s.float_meas,.bin_meas = s.bin_meas,.nrollups = s.nrollups,.minmax = s.minmax,.dim_bins = s.dim_bins && s.bin_meas != 0 && (s.ndims > 0 || s.nrollups > 0)};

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

static inline uint64 em_hash64(const EmKey *k) { return sift_fmix64((uint64) k->entity_id) ^ sift_fmix64(((uint64) (uint32) k->month_id << 1) | k->is_excl); }
static inline uint32 em_hash(const EmKey *k) { uint64 h = em_hash64(k); return (uint32) (h ^ (h >> 32)); }
static inline bool em_too_sparse(const SiftEntityMonthAcc *a) { return a->max_entries != UINT32_MAX && em_hll_estimate(a->hll) > (double) a->max_entries + (double) (a->max_entries / 4); }
static int em_slot_cmp(const void *a, const void *b) { return em_key_cmp(&((const EmSlotHdr *) a)->k, &((const EmSlotHdr *) b)->k); }
static inline Size em_slot_width(const SiftEntityMonthAcc *a) { return a->slot_size + (Size) a->ndim_all * sizeof(SiftScopeDim); }
static inline char *em_slot_at(const SiftEntityMonthAcc *a, uint32 idx) { return a->slots + (Size) idx * a->slot_size; }
static inline EmLeaf *em_slot_leaves(char *slot) { return (EmLeaf *) (slot + sizeof(EmSlotHdr)); }
static inline uint64 *em_slot_bins(const SiftEntityMonthAcc *a, char *slot, int8 bslot) { return (uint64 *) (slot + sizeof(EmSlotHdr) + (Size) a->shape.nmeas * sizeof(EmLeaf)) + (Size) bslot * 5; }
static inline double em_bits_double(int64 v) { double d; memcpy(&d, &v, sizeof(d)); return d; }
static inline void em_time_add(EmSlotHdr *h, int64 lo, int64 hi) { h->time_min = h->has_time ? Min(h->time_min, lo) : lo; h->time_max = h->has_time ? Max(h->time_max, hi) : hi; h->has_time = 1; }

static void
em_slot_to_cube(SiftEntityMonthAcc *a, const char *slot, SiftScopeCubeAcc *dst, SiftScopeLeafAgg *leaf)
{
	const EmSlotHdr *h = (const EmSlotHdr *) slot;
	const EmLeaf *el = (const EmLeaf *) (slot + sizeof(EmSlotHdr));

	sift_scube_view(dst, a->shape, leaf);
	dst->row_count = h->row_count;
	dst->time_min = h->time_min;
	dst->time_max = h->time_max;
	dst->has_time = h->has_time != 0;
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		SiftScopeLeafAgg *l = &dst->leaf[m];
		const bool	fl = ((a->shape.float_meas >> m) & 1) != 0;

		l->zflags = (fl ? SIFT_SLA_FLOAT : 0) |
			(((h->skip_mask >> m) & 1) ? SIFT_SLA_SKIP : 0) |
			(((h->bin_mask >> m) & 1) ? SIFT_SLA_BINS : 0);
		l->nnull = el[m].nnull;
		l->min = el[m].min;
		l->max = el[m].max;
		if (fl)
			l->sum_f = el[m].sum_f;
		else
			l->sum = el[m].sum;
		if ((h->bin_mask >> m) & 1)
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

static void
em_slot_add_row(SiftEntityMonthAcc *a, char *slot, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map)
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
			h->skip_mask |= UINT32_C(1) << m;
			continue;
		}
		if (r->meas_null[m] != NULL && r->meas_null[m][row])
		{
			el[m].nnull++;
			if (a->bin_slot[m] >= 0 && a->has_cut)
				h->bin_mask |= UINT32_C(1) << m;
			continue;
		}
		valid[m] = true;
		{
			const int64 v = r->meas[m][row];
			const bool	first = h->row_count == el[m].nnull;

			if ((sh->float_meas >> m) & 1)
				h->skip_mask |= (uint32) !sift_scube_f8_add(&el[m].sum_f, em_bits_double(v)) << m;
			else
				el[m].sum += v;
			if (first || sift_scope_meas_less(sh, m, v, el[m].min))
				el[m].min = v;
			if (first || sift_scope_meas_less(sh, m, el[m].max, v))
				el[m].max = v;
			if (a->bin_slot[m] >= 0 && a->has_cut)
			{
				SiftScopeLeafAgg tmp = {0};

				sift_scube_shape_bin_add(sh, a->bin_cut, &tmp, m, v);
				if (tmp.zflags & SIFT_SLA_BINS)
				{
					uint64	   *bn = em_slot_bins(a, slot, a->bin_slot[m]);

					for (int b = 0; b < 5; b++)
						bn[b] += tmp.bin_n[b];
					h->bin_mask |= UINT32_C(1) << m;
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
		em_time_add(h, r->time[row], r->time[row]);
	h->row_count++;
}

static void
em_slot_add_cube(SiftEntityMonthAcc *a, char *slot, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map)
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
			h->skip_mask |= UINT32_C(1) << m;
			continue;
		}
		dst_has = h->row_count > el[m].nnull;
		src_has = src->row_count > o->nnull;
		if (src_has && (!dst_has || sift_scope_meas_less(sh, m, o->min, el[m].min)))
			el[m].min = o->min;
		if (src_has && (!dst_has || sift_scope_meas_less(sh, m, el[m].max, o->max)))
			el[m].max = o->max;
		el[m].nnull += o->nnull;
		if ((sh->float_meas >> m) & 1)
			h->skip_mask |= (uint32) !sift_scube_f8_add(&el[m].sum_f, o->sum_f) << m;
		else
			el[m].sum += o->sum;
		if (a->bin_slot[m] >= 0)
		{
			if ((o->zflags & SIFT_SLA_BINS) && (h->row_count == 0 || ((h->bin_mask >> m) & 1)))
			{
				uint64	   *bn = em_slot_bins(a, slot, a->bin_slot[m]);

				for (int b = 0; b < 5; b++)
					bn[b] += o->bin_n[b];
				h->bin_mask |= UINT32_C(1) << m;
			}
			else
				h->bin_mask &= ~(UINT32_C(1) << m);
		}
	}
	if (a->slot_dims != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(a->mcxt);

		sift_scube_dim_merge_dims(sh, em_slot_dims(a, h->dim_slot), src, map, &a->dim_bytes);
		MemoryContextSwitchTo(old);
	}
	if (src->has_time)
		em_time_add(h, src->time_min, src->time_max);
	h->row_count += src->row_count;
}

static void
em_rehash(SiftEntityMonthAcc *a, uint32 cap)
{
	Size		sz = sizeof(uint32) * (Size) cap;

	if (a->ht != NULL)
		pfree(a->ht);
	a->ht_cap = cap;
	/* check-memory: allow bounded by a->budget (spills via em_spill before doubling past budget) */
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
		a->bin_slot[m] = (m < a->shape.nmeas && ((a->shape.bin_meas >> m) & 1)) ? (int8) a->nbins++ : -1;
	a->slot_size = sizeof(EmSlotHdr) + (Size) a->shape.nmeas * sizeof(EmLeaf) + (Size) a->nbins * 5 * sizeof(uint64);
	a->budget = Max((Size) sift_limit_or(scope_em_budget, budget), 256 * sizeof(uint32) + em_slot_width(a));
	a->frame_blk = (uint32) Min(EM_FRAME_BLK, Max(BLCKSZ, a->budget / (2 * EM_FAN_IN)));
	return a;
}

void
sift_em_set_abort(SiftEntityMonthAcc *a, volatile uint32 *flag)
{
	if (a != NULL)
		a->abort_flag = flag;
}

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
	em_close_runs(a, close_file);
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
}

/* The entries hold too few rows each or a granule was skipped: drop the summary so reads scan the parts */
void sift_em_drop(SiftEntityMonthAcc *a) { em_drop(a, sift_buffile_close); }
void sift_em_drop_unwind(SiftEntityMonthAcc *a) { em_drop(a, sift_buffile_close_unwind); }

static inline bool
em_aborted(SiftEntityMonthAcc *a)
{
	CHECK_FOR_INTERRUPTS();
	if (a->abort_flag != NULL && __atomic_load_n(a->abort_flag, __ATOMIC_RELAXED) != 0)
	{
		sift_em_drop(a);
		return true;
	}
	return false;
}

static void
em_flush_frame(BufFile *f, StringInfo fbuf)
{
	EmFrameHdr	fh;
	char	   *packed = NULL;
	const char *body = fbuf->data;
	uint32		wlen = (uint32) fbuf->len;

	if (fbuf->len == 0)
		return;
	CHECK_FOR_INTERRUPTS();
	fh.raw_len = (uint32) fbuf->len;
	fh.comp_len = 0;
	if (sift_colz_available(SIFT_CC_ALG_LZ4))
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, fbuf->len);
		Size		clen;

		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, fbuf->data, fbuf->len, packed, cap);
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

/* A run being written: its records go out a frame at a time */
typedef struct EmRunWriter
{
	EmSpillRun	run;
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
em_run_put(void *arg, const EmKey *k, const SiftScopeCubeAcc *cube)
{
	EmRunWriter *w = arg;
	uint32		clen,
				rec_len;

	resetStringInfo(&w->cb);
	sift_scube_write(&w->cb, cube);
	clen = (uint32) w->cb.len;
	rec_len = (uint32) sizeof(EmKey) + (uint32) sizeof(clen) + clen;
	if (w->fbuf.len > 0 && (uint32) w->fbuf.len + rec_len > w->frame_blk)
		em_flush_frame(w->run.f, &w->fbuf);
	appendBinaryStringInfo(&w->fbuf, (const char *) k, sizeof(EmKey));
	appendBinaryStringInfo(&w->fbuf, (const char *) &clen, sizeof(clen));
	appendBinaryStringInfo(&w->fbuf, w->cb.data, clen);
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

typedef bool (*EmEmitFn) (void *arg, const EmKey *k, const SiftScopeCubeAcc *cube);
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
		em_flush_frame(w->run.f, &w->fbuf);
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

	qsort(a->slots, a->n, a->slot_size, em_slot_cmp);
	for (uint32 i = 0; i < a->n; i++)
	{
		const char *slot = em_slot_at(a, i);
		SiftScopeCubeAcc cube;

		if ((i & (EM_CHECK_STRIDE - 1)) == 0)
			CHECK_FOR_INTERRUPTS();
		em_slot_to_cube(a, slot, &cube, leaf);
		(void) em_run_put(w, &((const EmSlotHdr *) slot)->k, &cube);
	}
}

static inline uint32 em_carry(uint64 s) { uint32 c = 0; for (; s % EM_FAN_IN == EM_FAN_IN - 1; s /= EM_FAN_IN) c++; return c; }

static void
em_spill(SiftEntityMonthAcc *a)
{
	MemoryContext old;

	if (a->n == 0)
		return;
	if (temp_file_limit == 0 || em_aborted(a) || em_too_sparse(a))
	{
		sift_em_drop(a);
		return;
	}
	old = MemoryContextSwitchTo(a->mcxt);
	/* The runs are the digits of spills in base EM_FAN_IN, largest first. A carry merges the slots and the full levels it replaces. */
	em_write_run(a, a->nruns - em_carry(a->spills++) * (EM_FAN_IN - 1), old);
	em_release_dims(a, false);
	a->n = 0;
	if (a->ht != NULL)
		memset(a->ht, 0, sizeof(uint32) * a->ht_cap);
	MemoryContextSwitchTo(old);
}

static char *
em_get(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl)
{
	EmKey		k = {entity_id, month_id, is_excl};
	uint64		h64;
	uint32		at, cap = a->cap;
	char	   *slot;

	if (a->sparse)
		return NULL;
	if (a->ht_cap == 0)
		em_rehash(a, 256);
	h64 = em_hash64(&k);
	at = (uint32) (h64 ^ (h64 >> 32)) & (a->ht_cap - 1);
	while (a->ht[at] != 0)
	{
		uint32		idx = a->ht[at] - 1;
		EmSlotHdr  *h = (EmSlotHdr *) em_slot_at(a, idx);

		if (h->k.entity_id == entity_id && h->k.month_id == month_id && h->k.is_excl == is_excl)
			return (char *) h;
		at = (at + 1) & (a->ht_cap - 1);
	}
	if (a->n == a->max_entries)
	{
		sift_em_drop(a);
		return NULL;
	}
	em_hll_add(a->hll, h64);
	if ((++a->hll_adds & (EM_CHECK_STRIDE - 1)) == 0 && em_too_sparse(a))
	{
		sift_em_drop(a);
		return NULL;
	}
	if (a->n == a->cap || (uint64) (a->n + 1) * 2 > a->ht_cap)
	{
		const Size width = em_slot_width(a);
		const uint32 next_ht = (uint64) (a->n + 1) * 2 > a->ht_cap ? a->ht_cap * 2 : a->ht_cap;
		const Size overhead = (Size) next_ht * sizeof(uint32) + a->dim_bytes;

		if (a->n == a->cap)
			cap = Min(a->cap == 0 ? 128U : (uint64) a->cap * 2, a->max_entries);
		if (temp_file_limit != 0)
			cap = Max(a->cap, Min(cap, (a->budget - Min(a->budget, overhead)) / width));
		if (temp_file_limit != 0 && a->n > 0 &&
			(cap == a->n || (Size) cap * width + overhead > a->budget))
		{
			em_spill(a);
			if (a->sparse)
				return NULL;
			at = (uint32) (h64 ^ (h64 >> 32)) & (a->ht_cap - 1);
			cap = a->cap;
		}
	}
	if (cap > a->cap)
	{
		Size		sz = (Size) cap * a->slot_size;

		a->cap = cap;
		/* check-memory: allow bounded by a->budget (spills via em_spill before doubling past budget) */
		a->slots = a->slots == NULL ? MemoryContextAllocHuge(a->mcxt, sz) : repalloc_huge(a->slots, sz);
		if (a->ndim_all > 0)
		{
			Size		dsz = (Size) a->cap * a->ndim_all * sizeof(SiftScopeDim);

			/* check-memory: allow bounded by a->budget (included in proj above, spills via em_spill) */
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
		em_rehash(a, a->ht_cap * 2);
	else
		a->ht[at] = a->n;
	return slot;
}

static inline Size
em_mem_used(const SiftEntityMonthAcc *a)
{
	return (Size) a->cap * em_slot_width(a) +
		(Size) a->ht_cap * sizeof(uint32) + a->dim_bytes;
}

void
sift_em_add_cube_map(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl, const SiftScopeCubeAcc *src, const SiftScopeDictMap *map)
{
	char	   *slot;

	if (a == NULL || a->sparse || src->row_count == 0)
		return;
	if ((++a->calls & (EM_CHECK_STRIDE - 1)) == 0 && em_aborted(a))
		return;
	if (a->n > 0 && em_mem_used(a) > a->budget && temp_file_limit != 0)
		em_spill(a);
	slot = em_get(a, entity_id, month_id, is_excl);
	if (slot != NULL)
		em_slot_add_cube(a, slot, src, map);
}

void
sift_em_add_row_map(SiftEntityMonthAcc *a, int64 entity_id, const SiftScopeRows *r, uint32 row, const SiftScopeDictMap *map, uint8 is_excl)
{
	int32		month_id;
	char	   *slot;

	if (a == NULL || a->sparse)
		return;
	if ((++a->calls & (EM_CHECK_STRIDE - 1)) == 0 && em_aborted(a))
		return;
	if (a->n > 0 && em_mem_used(a) > a->budget && temp_file_limit != 0)
		em_spill(a);
	month_id = (r->time != NULL && (r->time_null == NULL || !r->time_null[row])) ?
		sift_scope_month_of(r->time[row]) : SIFT_SCOPE_NO_MONTH;
	slot = em_get(a, entity_id, month_id, is_excl);
	if (slot != NULL)
		em_slot_add_row(a, slot, r, row, map);
}

void sift_em_add_cube(SiftEntityMonthAcc *a, int64 entity_id, int32 month_id, uint8 is_excl, const SiftScopeCubeAcc *src) { sift_em_add_cube_map(a, entity_id, month_id, is_excl, src, NULL); }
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

bool
sift_em_fold_rows(SiftEntityMonthAcc *a, const SiftScopeGranSource *src, uint32 gidx, bool want_filter, bool dual)
{
	SiftScopeRows rows = {.want_filter = want_filter};
	const SiftScopeDictMap *map = NULL;

	if (a == NULL || a->sparse)
		return false;
	if (src->rows == NULL)
	{
		sift_em_drop(a);
		return false;
	}
	src->rows(src->arg, gidx, &rows, &map);
	for (uint32 r = 0; r < rows.n && !a->sparse; r++)
	{
		const bool	excl = rows.excluded != NULL && rows.excluded[r];

		if (rows.member_null != NULL && rows.member_null[r])
			continue;
		if (excl && !dual)
			continue;
		sift_em_add_row_map(a, rows.member[r], &rows, r, map, excl ? 1 : 0);
	}
	return true;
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
	SiftScopeLeafAgg leaf[SIFT_SCOPE_MEAS_CAP];	/* the leaves of a cube of a slot in memory */
	char	   *fbuf;
	uint32		fpos;
	uint32		flen;
	uint32		fcap;
	bool		valid;
} EmCursor;

static void
em_cursor_close_run(EmCursor *c)
{
	if (c->run_f != NULL)
		sift_buffile_close(c->run_f);
	if (c->fbuf != NULL)
	{
		pfree(c->fbuf);
		c->fbuf = NULL;
		c->fpos = c->flen = c->fcap = 0;
	}
}

static void
em_cursor_next(EmCursor *c)
{
	uint32		clen;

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
		c->valid = true;
		return;
	}
	if (c->fpos >= c->flen)
	{
		EmFrameHdr	fh;

		CHECK_FOR_INTERRUPTS();
		BufFileReadExact(*c->run_f, &fh, sizeof(fh));
		if (fh.raw_len > c->fcap)
		{
			c->fcap = fh.raw_len;
			c->fbuf = c->fbuf == NULL ? palloc(c->fcap) : repalloc(c->fbuf, c->fcap);
		}
		if (fh.comp_len > 0)
		{
			char	   *packed = palloc(fh.comp_len);

			BufFileReadExact(*c->run_f, packed, fh.comp_len);
			SIFT_INVARIANT(sift_colz_decompress(SIFT_CC_ALG_LZ4, packed, fh.comp_len, c->fbuf, fh.raw_len),
						   "entity_month: damaged LZ4 spill frame");
			pfree(packed);
		}
		else
			BufFileReadExact(*c->run_f, c->fbuf, fh.raw_len);
		c->fpos = 0;
		c->flen = fh.raw_len;
	}
	SIFT_INVARIANT(c->fpos + sizeof(EmKey) + sizeof(clen) <= c->flen, "entity_month: truncated spill record");
	memcpy(&c->k, c->fbuf + c->fpos, sizeof(EmKey));
	c->fpos += sizeof(EmKey);
	memcpy(&clen, c->fbuf + c->fpos, sizeof(clen));
	c->fpos += sizeof(clen);
	SIFT_INVARIANT(c->fpos + clen <= c->flen, "entity_month: truncated spill cube");
	SIFT_INVARIANT(sift_scube_read(c->fbuf + c->fpos, clen, &c->cube), "entity_month: damaged spill cube");
	c->fpos += clen;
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
	EmCursor   *cur = palloc0(Max(nc, 1) * sizeof(EmCursor));
	uint32	   *heap = palloc(Max(nc, 1) * sizeof(uint32));
	uint32		hsize = 0;
	uint32		nout = 0;
	bool		ok = true;

	if (a->n > 0)
		qsort(a->slots, a->n, a->slot_size, em_slot_cmp);
	for (uint32 r = 0; r < nruns; r++)
	{
		EmSpillRun *run = &a->runs[first + r];

		SIFT_INVARIANT(BufFileSeek(run->f, 0, 0, SEEK_SET) == 0, "entity_month: rewind failed");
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
		em_cursor_next(&cur[mr]);
		if (cur[mr].valid)
			em_heap_push(heap, (size_t) hsize++, mr, cur);
	}
	while (ok && hsize > 0)
	{
		EmKey		best = cur[heap[0]].k;
		SiftScopeCubeAcc acc;

		if ((++nout & (EM_CHECK_STRIDE - 1)) == 0)
			CHECK_FOR_INTERRUPTS();
		sift_scube_init(&acc, a->shape);
		while (hsize > 0 && em_key_cmp(&cur[heap[0]].k, &best) == 0)
		{
			uint32		r = heap[0];

			sift_scube_merge(&acc, &cur[r].cube, NULL);
			em_cursor_next(&cur[r]);
			if (cur[r].valid)
				em_heap_sift_down(heap, 0, (size_t) hsize, cur);
			else if (--hsize > 0)
			{
				heap[0] = heap[hsize];
				em_heap_sift_down(heap, 0, (size_t) hsize, cur);
			}
		}
		ok = emit(arg, &best, &acc);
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
em_out_put(void *arg, const EmKey *k, const SiftScopeCubeAcc *cube)
{
	EmFinish   *f = arg;

	if (f->eo.n >= f->a->max_entries)
	{
		if (f->a->abort_flag != NULL)
			__atomic_store_n(f->a->abort_flag, 1, __ATOMIC_RELAXED);
		return false;
	}
	sift_em_out_emit_cube(&f->eo, k, cube);
	return true;
}

bool
sift_em_finish(SiftEntityMonthAcc *a, SiftScopeWrite *out)
{
	EmFinish	f = {.a = a};
	bool		ok;

	if (a->sparse || em_aborted(a))
		return false;
	if (a->n == 0 && a->nruns == 0)
		return true;
	sift_em_out_init(&f.eo, out);
	ok = em_merge(a, 0, em_out_put, &f);
	em_release_dims(a, true);
	a->n = 0;
	em_close_runs(a, sift_buffile_close);
	if (ok) sift_em_out_finish(&f.eo);
	sift_em_out_free(&f.eo);
	return ok;
}
