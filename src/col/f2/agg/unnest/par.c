/*
 * col/f2/agg/unnest/par.c - the driver of col/f2/agg/unnest/par.h.
 */
/* check-memory: allow-allocs the slots follow the threads of the pool and the columns of one statement, never the rows of the table */
#include "postgres.h"

#include <stdalign.h>

#include "miscadmin.h"
#include "utils/memutils.h"

#include "agg/par/gsink.h"
#include "agg/par/pinrun.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/agg/unnest/par.h"
#include "col/f2/agg/unnest/par_int.h"
#include "core/memtrack.h"
#include "core/par/pool.h"
#include "core/popcount.h"

#define SCRATCH_BYTES	(64u << 10)
#define STATE_BYTES		(4u << 20)
#define WORK_BYTES		(1u << 20)
#define SINK_BYTES		(1u << 20)
#define INLINE_BYTES	12
#define CHUNK_STR_BYTES	(1u << 20)
#define STRING_BLOCK	(64u << 10)

typedef struct UnChunk
{
	uint32		first;
	uint32		end;
	uint64		mask[SIFT_VEC_WORDS];
} UnChunk;

typedef struct UnCursor
{
	const SiftF2ExtBatch *batch;
	const SiftVec *cols;
	const uint64 *keep;
	uint64		mask[SIFT_VEC_WORDS];
	uint32		parent;
	uint32		elem;
	bool		hit;
} UnCursor;

typedef struct UnDictSnap
{
	uint32		refcnt;
	const SiftGranuleDict *src_dict;
	const char *src_bytes;
	uint32		src_n;
	SiftGranuleDict dict;
	uint32	   *off;
	char	   *bytes;
} UnDictSnap;

typedef struct UnPar
{
	const SiftAggUnnestSrc *src;
	const SiftAggSpec *spec;
	SiftAggGroup *g;
	SiftParWordShape sh;
	SiftParUnnest *un;
	UnParPlan	plan;
	UnParWorker *gw[SIFT_PAR_MAX_THREADS];
	SiftAggGSink *sink;
	SiftParGroup *grp;
	MemoryContext cx;
	int			ncols;
	int			nel;
	uint64		estr;
	SiftVecType type[SIFT_UN_COLS_MAX + SIFT_UN_ELEMS_MAX];
	uint32		nslots;
	UnParSlot **slot;
	UnDictSnap *cur_snap[SIFT_UN_ELEMS_MAX];
	uint32	   *seq;			/* the batch of each slot */
	uint32		nbatch;			/* the batches read, the ones the leader folded itself too */
	UnCursor	cursor;
	uint8	   *folded;			/* bit of a batch: the threads folded it */
	uint32		folded_cap;
	size_t		state_bytes;	/* the state arena and the stream of groups of each thread */
	size_t		sink_bytes;
} UnPar;

static void
snap_unref(UnDictSnap *s)
{
	if (s == NULL || --s->refcnt > 0)
		return;
	if (s->off != NULL)
		pfree(s->off);
	if (s->bytes != NULL)
		pfree(s->bytes);
	pfree(s);
}

static UnDictSnap *
snap_acquire(UnPar *r, int c, const SiftGranuleDict *src)
{
	UnDictSnap *s = r->cur_snap[c];
	size_t		nbytes;

	if (s != NULL && s->src_dict == src && s->src_bytes == src->bytes && s->src_n == src->n)
	{
		s->refcnt++;
		return s;
	}
	snap_unref(s);
	s = MemoryContextAllocZero(r->cx, sizeof(UnDictSnap));
	s->refcnt = 2;				/* 1 for r->cur_snap[c], 1 for caller slot */
	s->src_dict = src;
	s->src_bytes = src->bytes;
	s->src_n = src->n;
	s->off = MemoryContextAlloc(r->cx, (size_t) (src->n + 1) * sizeof(uint32));
	memcpy(s->off, src->off, (size_t) (src->n + 1) * sizeof(uint32));
	nbytes = src->off[src->n];
	s->bytes = MemoryContextAlloc(r->cx, Max(nbytes, (size_t) 1));
	if (nbytes > 0)
		memcpy(s->bytes, src->bytes, nbytes);
	s->dict = (SiftGranuleDict) {.n = src->n,.off = s->off,.bytes = s->bytes};
	r->cur_snap[c] = s;
	return s;
}

/* ---- the slots ---- */

static UnParSlot *
slot_new(UnPar *r)
{
	UnParSlot  *sl = MemoryContextAllocAligned(r->cx, sizeof(UnParSlot), alignof(UnParSlot), MCXT_ALLOC_ZERO);

	sl->base.ncols = r->ncols;
	sl->base.nel = r->nel;
	sl->base.strings = sift_mem_allocset_create(r->cx, "sift unnest slot strings");
	for (int i = 0; i < r->ncols; i++)
	{
		sl->base.data[i] = MemoryContextAllocAligned(r->cx, SIFT_VEC_LEN * sift_gather_width(r->type[i]) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		sl->base.valid[i] = MemoryContextAllocZero(r->cx, (SIFT_VEC_WORDS + 1) * sizeof(uint64));
	}
	sl->base.ebits = MemoryContextAllocZero(r->cx, ((SIFT_UN_CHUNK_ELEMS + 63) / 64 + 1) * sizeof(uint64));
	for (int c = 0; c < r->nel; c++)
		if ((r->src->eused >> c) & 1)
		{
			sl->base.edata[c] = MemoryContextAllocAligned(r->cx, (size_t) SIFT_UN_CHUNK_ELEMS * sift_gather_width(r->type[r->ncols + c]) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
			sl->base.evalid[c] = MemoryContextAllocZero(r->cx, ((SIFT_UN_CHUNK_ELEMS + 63) / 64 + 1) * sizeof(uint64));
		}
	return sl;
}

static bool
bit_at(const uint64 *m, uint32 i)
{
	return m == NULL || ((m[i >> 6] >> (i & 63)) & 1);
}

static size_t
string_bytes(const SiftVec *v, uint32 row)
{
	uint32		len;

	if (v->type != SVEC_STRVIEW || (!v->all_valid && !bit_at(v->valid, row)))
		return 0;
	len = ((const SiftStrView *) v->data)[row].len;
	return len > INLINE_BYTES ? len : 0;
}

typedef struct UnStrings
{
	MemoryContext cx;
	char	   *at;
	size_t		left;
} UnStrings;

static void
own_strings(UnStrings *dst, SiftVec *v, uint32 n, const uint64 *mask)
{
	if (v->type != SVEC_STRVIEW)
		return;
	for (uint32 i = 0; i < n; i++)
		if (bit_at(mask, i))
		{
			const size_t len = string_bytes(v, i);
			SiftStrView *sv;

			if (len == 0)
				continue;
			if (len > dst->left)
			{
				dst->left = Max(len, STRING_BLOCK);
				dst->at = MemoryContextAlloc(dst->cx, dst->left);
			}
			sv = &((SiftStrView *) v->data)[i];
			memcpy(dst->at, sift_vstr_bytes(sv), len);
			*sv = sift_vstr_make(dst->at, len);
			dst->at += len;
			dst->left -= len;
		}
}

static void
slot_materialize_dict_elems(UnParSlot *sl)
{
	for (int c = 0; c < sl->base.nel; c++)
	{
		SiftVec    *v = &sl->base.elem[c];
		const SiftGranuleDict *d = v->dict;
		const uint32 *codes;
		SiftStrView *out;

		if (v->type != SVEC_DICT32 || d == NULL)
			continue;
		codes = (const uint32 *) v->data;
		out = (SiftStrView *) sl->base.edata[c];
		/* Reverse sweep converts in-place from 4-byte uint32 codes to 16-byte SiftStrView pointing into stable snap->bytes. */
		for (uint32 i = sl->base.nelems; i-- > 0;)
		{
			if (!bit_at(v->valid, i))
				out[i] = (SiftStrView) {0};
			else
			{
				const uint32 code = codes[i];

				out[i] = sift_vstr_make(d->bytes + d->off[code], d->off[code + 1] - d->off[code]);
			}
		}
		v->type = SVEC_STRVIEW;
		v->dict = NULL;
	}
}

static bool
doc_valid(const SiftF2ElemStream *es, uint32 row)
{
	return bit_at(es->doc_valid, row);
}

static size_t
element_bytes(const UnPar *r, const SiftF2ElemStream *es, uint32 elem)
{
	size_t		bytes = 0;

	for (uint64 bits = r->estr; bits != 0; bits &= bits - 1)
	{
		const int	c = __builtin_ctzll(bits);

		if (es->child_type[c] == SVEC_DICT32 && es->child_dict[c] != NULL)
			continue;
		{
			const SiftVec v = {.type = r->type[r->ncols + c],.data = (void *) es->child_data[c],.valid = (uint64 *) es->child_valid[c]};

			bytes += string_bytes(&v, elem);
		}
	}
	return bytes;
}

static bool
next_chunk(UnPar *r, UnCursor *cur, UnChunk *chunk)
{
	const SiftF2ExtBatch *b = cur->batch;
	const SiftF2ElemStream *es = b->elem;
	size_t		bytes = 0;
	bool		progress = false;

	*chunk = (UnChunk) {.first = cur->elem};
	for (; cur->parent < (uint32) b->n; cur->parent++)
	{
		const uint32 row = cur->parent;
		const uint32 end = es->layout.offsets[row + 1];
		const bool	selected = bit_at(cur->mask, row);
		const bool	valid = doc_valid(es, row);
		size_t		row_bytes = 0;
		bool		hit = false;

		if (selected)
			for (int c = 0; c < r->ncols; c++)
				row_bytes += string_bytes(&cur->cols[c], row);
		if (progress && bytes + row_bytes > CHUNK_STR_BYTES)
			break;
		bytes += row_bytes;
		while (cur->elem < end && cur->elem - chunk->first < SIFT_UN_CHUNK_ELEMS)
		{
			const size_t len = element_bytes(r, es, cur->elem);

			if (progress && bytes + len > CHUNK_STR_BYTES)
				break;
			bytes += len;
			hit |= selected && valid && bit_at(cur->keep, cur->elem);
			cur->elem++;
			progress = true;
		}
		cur->hit |= hit;
		if (hit || (selected && r->src->left && cur->elem == end && !cur->hit))
			chunk->mask[row / 64] |= UINT64CONST(1) << (row % 64);
		if (cur->elem != end)
			break;
		cur->hit = false;
		progress = true;
	}
	chunk->end = cur->elem;
	return progress;
}

/* The n bits of src from bit `from` as the first n bits of dst (and no bit past them): one word at a time */
static void
copy_bits(uint64 *dst, const uint64 *src, uint32 from, uint32 n)
{
	const uint32 words = (n + 63) / 64,
				shift = from & 63,
				last = (from + n - 1) / 64 - from / 64;
	const uint64 *s = src + from / 64;

	for (uint32 w = 0; w < words; w++)
		dst[w] = s[w] >> shift | (shift != 0 && w + 1 <= last ? s[w + 1] << (64 - shift) : 0);
	if (n & 63)
		dst[words - 1] &= (UINT64CONST(1) << (n & 63)) - 1;
	dst[words] = 0;
}

static void
copy_valid(uint64 *dst, const SiftVec *src, uint32 from, uint32 n)
{
	if (n == 0)
		dst[0] = 0;
	else if (src->all_valid || src->valid == NULL)
	{
		memset(dst, 0xff, (n + 63) / 64 * sizeof(uint64));
		if (n & 63)
			dst[n / 64] = (UINT64CONST(1) << (n & 63)) - 1;
		dst[(n + 63) / 64] = 0;
	}
	else
		copy_bits(dst, src->valid, from, n);
}

/* The batch b with the rows of mask and the elements of keep (NULL: all), made the slot's own: nothing of it points into the memory of the scan */
static void
slot_fill(UnPar *r, UnParSlot *sl, const UnCursor *cur, const UnChunk *chunk)
{
	const SiftF2ExtBatch *b = cur->batch;
	const SiftF2ElemStream *es = b->elem;
	const uint32 n = b->n,
				words = (n + 63) / 64,
				first = chunk->first,
				nelems = chunk->end - first;
	UnStrings	strings = {.cx = sl->base.strings};

	MemoryContextReset(sl->base.strings);
	sl->base.n = n;
	sl->base.nelems = nelems;
	for (uint32 i = 0; i <= n; i++)
		sl->base.offsets[i] = Min(Max(es->layout.offsets[i], first), chunk->end) - first;
	for (uint32 i = 0; i < n; i++)
		sl->base.lengths[i] = sl->base.offsets[i + 1] - sl->base.offsets[i];
	for (uint32 k = 0; k <= words; k++)
		sl->base.block_off[k] = sl->base.offsets[Min(k * 64, n)];
	memcpy(sl->base.mask, chunk->mask, words * sizeof(uint64));
	memcpy(sl->base.doc_valid, es->doc_valid, words * sizeof(uint64));
	for (int i = 0; i < r->ncols; i++)
	{
		memcpy(sl->base.data[i], cur->cols[i].data, n * sift_gather_width(r->type[i]));
		copy_valid(sl->base.valid[i], &cur->cols[i], 0, n);
		sl->base.col[i] = (SiftVec) {.data = sl->base.data[i],.valid = sl->base.valid[i],.len = (uint16) n,.dense = true,.type = r->type[i]};
		own_strings(&strings, &sl->base.col[i], n, sl->base.mask);
	}
	for (int c = 0; c < r->nel; c++)
	{
		const SiftVecType type = r->type[r->ncols + c];
		const size_t ew = sift_gather_width(type);

		sl->base.elem[c] = (SiftVec) {.type = type};
		if (!((r->src->eused >> c) & 1))
			continue;
		if (es->child_type[c] == SVEC_DICT32 && es->child_dict[c] != NULL && type == SVEC_STRVIEW)
		{
			UnDictSnap *snap = snap_acquire(r, c, es->child_dict[c]);

			snap_unref(sl->ed_snap[c]);
			sl->ed_snap[c] = snap;
			if (nelems > 0)
				memcpy(sl->base.edata[c], (const uint32 *) es->child_data[c] + first, (size_t) nelems * sizeof(uint32));
			copy_valid(sl->base.evalid[c], &(SiftVec) {.valid = (uint64 *) es->child_valid[c]}, first, nelems);
			sl->base.elem[c] = (SiftVec) {.data = sl->base.edata[c],.valid = sl->base.evalid[c],.dense = true,.type = SVEC_DICT32,.dict = &snap->dict};
		}
		else
		{
			snap_unref(sl->ed_snap[c]);
			sl->ed_snap[c] = NULL;
			if (nelems > 0)
				memcpy(sl->base.edata[c], (const char *) es->child_data[c] + first * ew, nelems * ew);
			copy_valid(sl->base.evalid[c], &(SiftVec) {.valid = (uint64 *) es->child_valid[c]}, first, nelems);
			sl->base.elem[c] = (SiftVec) {.data = sl->base.edata[c],.valid = sl->base.evalid[c],.dense = true,.type = type};
			own_strings(&strings, &sl->base.elem[c], nelems, NULL);
		}
	}
	sl->base.emask = cur->keep == NULL ? NULL : sl->base.ebits;
	if (cur->keep != NULL && nelems > 0)
		copy_bits(sl->base.ebits, cur->keep, first, nelems);
	if (r->plan.active)
		sift_f2_unnest_dict_fill_slot(r->src->run, b, sl, first, nelems);
}

static bool
read_chunk(UnPar *r, UnChunk *chunk)
{
	UnCursor   *cur = &r->cursor;
	const SiftAggUnnestSrc *src = r->src;

	while (cur->batch == NULL || !next_chunk(r, cur, chunk))
	{
		if (!src->next(src->arg, &cur->batch, &cur->cols, cur->mask))
			return false;
		cur->keep = src->elem_keep(src->arg, cur->batch);
		cur->parent = 0;
		cur->elem = cur->batch->elem->layout.offsets[0];
		cur->hit = false;
	}
	return true;
}

/* ---- the batches the threads folded ---- */

static void
mark_folded(UnPar *r, uint32 seq, bool on)
{
	if (seq >= r->folded_cap * 8)
	{
		const uint32 cap = Max(r->folded_cap * 2, 1024);

		r->folded = r->folded == NULL ? MemoryContextAllocZero(r->cx, cap) : repalloc0(r->folded, r->folded_cap, cap);
		r->folded_cap = cap;
	}
	if (on)
		r->folded[seq >> 3] |= (uint8) (1 << (seq & 7));
	else
		r->folded[seq >> 3] &= (uint8) ~(1 << (seq & 7));
}

static bool
was_folded(const UnPar *r, uint32 seq)
{
	return seq >= r->nbatch || (seq < r->folded_cap * 8 && ((r->folded[seq >> 3] >> (seq & 7)) & 1));
}

/* ---- the ring ---- */

static bool
un_fill(void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err)
{
	UnPar	   *r = arg;
	UnParSlot  *sl = r->slot[lo % r->nslots];

	if (r->plan.active)
		return sift_f2_unnest_par_gen_fill(r->spec, &r->sh, &r->plan, r->src->left, r->gw[worker], sl, out, err);
	return sift_par_unnest_batch(r->un, worker, &sl->base, err, out);
}

static void
un_emit(void *arg, int worker, const SiftParGroupRow *row)
{
	sift_agg_gsink_emit(((UnPar *) arg)->sink, worker, row);
}

static bool
op_feed(void *vr, uint32 item)
{
	UnPar	   *r = vr;
	const uint32 at = item % r->nslots;
	UnChunk		chunk;

	if (!read_chunk(r, &chunk))
		return false;
	slot_fill(r, r->slot[at], &r->cursor, &chunk);
	r->seq[at] = r->nbatch++;
	mark_folded(r, r->seq[at], true);
	return true;
}

static void
op_release(void *vr, uint32 item)
{
	UnPar	   *r = vr;
	UnParSlot  *sl = r->slot[item % r->nslots];

	for (int c = 0; c < r->nel; c++)
	{
		snap_unref(sl->ed_snap[c]);
		sl->ed_snap[c] = NULL;
	}
}

static void
op_fallback(void *vr, uint32 item)
{
	UnPar	   *r = vr;
	const uint32 at = item % r->nslots;

	mark_folded(r, r->seq[at], false);
	if (r->src->fold_slot != NULL)
	{
		slot_materialize_dict_elems(r->slot[at]);
		r->src->fold_slot(r->src->arg, r->slot[at]);
	}
	else
		sift_un_slot_pairs(r->src->pairs, &r->slot[at]->base, r->src->left, NULL);
}

static bool
op_phase1(void *vr, int t, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err)
{
	return sift_par_group_ops.phase1(((UnPar *) vr)->grp, t, lo, hi, scratch, done, err);
}

static bool
op_prepare(void *vr, int t, SiftErr *err)
{
	return sift_par_group_ops.prepare(((UnPar *) vr)->grp, t, err);
}

static bool
op_seal(void *vr, uint32 *nparts, SiftErr *err)
{
	return sift_par_group_ops.seal(((UnPar *) vr)->grp, nparts, err);
}

static bool
op_phase2(void *vr, int t, uint32 part, SiftArena *work, SiftErr *err)
{
	return sift_par_group_ops.phase2(((UnPar *) vr)->grp, t, part, work, err);
}

static void
op_finish(void *vr)
{
	sift_par_group_ops.finish(((UnPar *) vr)->grp);
}

static void
op_overflow(void *vr, const SiftParRange *left, uint32 nleft)
{
}

static const SiftParOps un_ops = {.feed_slot = op_feed,.release_slot = op_release,.fallback_item = op_fallback,.phase1 = op_phase1,.prepare = op_prepare,.seal = op_seal,.phase2 = op_phase2,
	.finish = op_finish,.overflow_drain = op_overflow};

static void
un_fold(void *arg, const SiftParGroupRow *row)
{
	const UnPar *r = arg;

	if (r->plan.active)
		sift_f2_unnest_par_gen_fold(r->g, r->spec, &r->sh, &r->plan, row);
	else
		sift_agg_pin_fold_words(r->g, r->spec, &r->sh, row);
}

/* The batches the threads had are read again and folded by the serial run, with the ones that were not read yet */
static void
redo_serial(UnPar *r)
{
	const SiftAggUnnestSrc *src = r->src;
	UnParSlot  *slot = r->slot[0];
	UnChunk		chunk;
	uint32		seq = 0;

	src->redo(src->arg);
	r->cursor = (UnCursor) {0};
	while (read_chunk(r, &chunk))
	{
		CHECK_FOR_INTERRUPTS();
		if (!was_folded(r, seq++))
			continue;
		slot_fill(r, slot, &r->cursor, &chunk);
		if (src->fold_slot != NULL)
		{
			slot_materialize_dict_elems(slot);
			src->fold_slot(src->arg, slot);
		}
		else
			sift_un_slot_pairs(src->pairs, &slot->base, src->left, NULL);
	}
}

/*
 * The threads the leader makes for within work_mem (fewer than asked, or 0 when it does not hold two): each has its scratch, a sink of words, the slots of the ring, and what is left of its share
 * goes five sixths to its state (the tables and the partitions of its groups) and one sixth to its stream of groups
 */
static int
threads_fit(UnPar *r, int nthreads)
{
	const SiftParWordShape *sh = &r->sh;
	const uint64 words = (uint64) SIFT_UN_PAIRS_MAX * 8 * (sh->gs.nk + sh->nsum) + (uint64) sift_pc64(sh->gs.strs) * SIFT_UN_PAIRS_MAX * 28;
	uint64		slot = sizeof(UnParSlot) + CHUNK_STR_BYTES + SIFT_UN_CHUNK_ELEMS / 8;
	uint64		fixed;
	const uint64 budget = (uint64) work_mem * 1024 * 3 / 4;
	uint64		share;

	for (int i = 0; i < r->ncols; i++)
		slot += SIFT_VEC_LEN * sift_gather_width(r->type[i]) + SIFT_VEC_LEN / 8 + SIFT_VEC_PAD;
	for (int i = 0; i < r->nel; i++)
		if ((r->src->eused >> i) & 1)
			slot += SIFT_UN_CHUNK_ELEMS * sift_gather_width(r->type[r->ncols + i]) + SIFT_UN_CHUNK_ELEMS / 8 + SIFT_VEC_PAD;
	fixed = SCRATCH_BYTES + WORK_BYTES + words + 2 * slot;
	nthreads = (int) Min((uint64) nthreads, budget / (fixed + STATE_BYTES + SINK_BYTES));
	if (nthreads < 2)
		return 0;
	share = budget / nthreads - fixed;
	r->state_bytes = share * 5 / 6;
	r->sink_bytes = share / 6;
	return nthreads;
}

bool
sift_agg_unnest_par(const SiftAggSpec *spec, SiftAggGroup *g, Relation index, const SiftAggUnnestSrc *src)
{
	UnPar		run = {.src = src,.spec = spec,.g = g};
	UnPar	   *r = &run;
	int			nthreads = sift_par_pool_threads();
	MemoryContext old;
	SiftParArenas *ar;
	SiftParGroupHooks hooks;
	SiftErr		err = {0};
	bool		done,
				kept;

	const int	ncols = src->ncols > 0 || src->run != NULL ? (src->run != NULL ? src->run->ncols : src->ncols) : src->pipe->nfact - src->nel;

	if (nthreads < 2 || ncols > SIFT_UN_COLS_MAX || src->nel > SIFT_UN_ELEMS_MAX)
		return false;
	for (int d = 0; spec->ext != NULL && d < spec->ext->ndims; d++)
		if (src->pipe->dim[d] != NULL && src->pipe->dim[d]->lazy != NULL)
			return false;
	if (!sift_par_unnest_shape(spec, &r->sh))
	{
		if (src->run == NULL || !sift_f2_unnest_par_build_plan(src->run, &r->sh, &r->plan))
			return false;
	}
	r->nel = src->nel;
	r->ncols = ncols;
	memcpy(r->type, src->pipe->type, (ncols + r->nel) * sizeof(SiftVecType));
	for (int c = 0; c < r->nel; c++)
		if (((src->eused >> c) & 1) && r->type[r->ncols + c] == SVEC_STRVIEW)
			r->estr |= UINT64CONST(1) << c;
	if ((nthreads = threads_fit(r, nthreads)) < 2)
		return false;
	r->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg unnest run");
	old = MemoryContextSwitchTo(r->cx);
	r->nslots = 2 * nthreads;
	r->slot = palloc(r->nslots * sizeof(UnParSlot *));
	r->seq = palloc0(r->nslots * sizeof(uint32));
	for (uint32 s = 0; s < r->nslots; s++)
		r->slot[s] = slot_new(r);
	if (r->plan.active)
	{
		for (int t = 0; t < nthreads; t++)
			r->gw[t] = sift_f2_unnest_par_worker_new(r->cx, &r->sh);
	}
	else
		r->un = sift_par_unnest_new(r->cx, &r->sh, src->pipe, src->left, nthreads, r->ncols, r->nel, src->eused);
	r->sink = sift_agg_gsink_new(r->cx, &r->sh.gs, nthreads, r->sink_bytes);
	ar = sift_par_arenas_create(r->cx, nthreads, SCRATCH_BYTES, r->state_bytes, WORK_BYTES);
	hooks = (SiftParGroupHooks) {.fill = un_fill,.emit = un_emit,.arg = r};
	r->grp = sift_par_group_create(ar, &r->sh.gs, false, UINT64_MAX, &hooks, &err);
	MemoryContextSwitchTo(old);
	if (r->grp == NULL)
	{
		MemoryContextDelete(r->cx);
		return false;
	}
	done = sift_par_run(&(SiftParCfg) {.mode = SIFT_PAR_RING,.nthreads = nthreads,.ring_slots = r->nslots}, &un_ops, r, ar, index);
	kept = done && !sift_agg_gsink_full(r->sink);
	if (kept)
		sift_agg_gsink_drain(r->sink, un_fold, r);
	else
		redo_serial(r);
	elog(DEBUG1, "sift agg unnest: %u batches on %d threads, %s", r->nbatch, nthreads, kept ? "folded by the threads" : "the groups outgrew the stream: folded by the scan");
	MemoryContextDelete(r->cx);
	return true;
}
