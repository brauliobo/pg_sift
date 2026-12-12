/*
 * agg/order/bsort.c - core in-memory & parallel introsort, construction, input, and lifecycle
 * for SiftBlockSort (agg/order/bsort.h); external spill/merge/cursors live in bsort_merge.c.
 */
#include "agg/order/bsort_int.h"
#include "core/bounds.h"

#include "port/atomics.h"
#include "core/par/pool.h"
#include "core/limits.h"

/* ---- Row comparison ---- */

static inline int
compare_tuple_rows(SiftBlockSort *s, const uint8 *a, uint64 ak0, bool anull,
				   const uint8 *b, uint64 bk0, bool bnull)
{
	int			start = 0;

	if (s->k0_byval && s->nkeys > 0)
	{
		int			c = ApplySortComparator((Datum) ak0, anull, (Datum) bk0, bnull, &s->ssup[0]);

		if (c != 0 || s->nkeys == 1)
			return c;
		start = 1;
	}
	if (s->nkeys == 0)
		return 0;
	if (++s->cmp_ops % 64 == 0)
		MemoryContextReset(s->cmp_cx);
	{
		MemoryContext old = MemoryContextSwitchTo(s->cmp_cx);
		int			c = 0;

		ExecStoreMinimalTuple((MinimalTuple) unconstify(uint8 *, a), s->cmp_a, false);
		ExecStoreMinimalTuple((MinimalTuple) unconstify(uint8 *, b), s->cmp_b, false);
		for (int k = start; k < s->nkeys; k++)
		{
			bool		na,
						nb;
			Datum		da = slot_getattr(s->cmp_a, s->attnos[k], &na);
			Datum		db = slot_getattr(s->cmp_b, s->attnos[k], &nb);

			c = ApplySortComparator(da, na, db, nb, &s->ssup[k]);
			if (c != 0)
				break;
		}
		MemoryContextSwitchTo(old);
		return c;
	}
}

int
bsort_compare_rows(SiftBlockSort *s, const uint8 *a, uint32 alen_flags, uint64 ak0,
				   const uint8 *b, uint32 blen_flags, uint64 bk0)
{
	if (s->is_tuple)
		return compare_tuple_rows(s, a, ak0, (alen_flags & BSORT_K0_NULL_FLAG) != 0,
								  b, bk0, (blen_flags & BSORT_K0_NULL_FLAG) != 0);
	return s->raw_cmp(a, alen_flags & BSORT_LEN_MASK, ak0, b, blen_flags & BSORT_LEN_MASK, bk0, s->raw_arg);
}

static inline int
compare_entries(SiftBlockSort *s, const BsEntry *a, const BsEntry *b)
{
	int			c = bsort_compare_rows(s, s->arena + a->off, a->len_flags, a->k0,
									   s->arena + b->off, b->len_flags, b->k0);

	s->stats.run_comparisons++;
	if (c != 0)
		return c;
	return a->off < b->off ? -1 : (a->off > b->off ? 1 : 0);
}

/* ---- Pure-C Introsort (safe on core/par/pool compute threads when parallel_safe) ---- */

static inline int
raw_entry_cmp(const uint8 *arena, SiftBsRawCmp cmp, void *arg, const BsEntry *a, const BsEntry *b)
{
	int			c = cmp(arena + a->off, a->len_flags & BSORT_LEN_MASK, a->k0,
						arena + b->off, b->len_flags & BSORT_LEN_MASK, b->k0, arg);

	if (c != 0)
		return c;
	return a->off < b->off ? -1 : (a->off > b->off ? 1 : 0);
}

/* How the introsort orders the entries: by s (tuple mode, which may call SortSupport comparators and checks for interrupts), or by cmp over arena
 * (pure C, safe on core/par/pool compute threads, giving up when *stop is set) */
typedef struct BsOrder
{
	SiftBlockSort *s;
	const uint8 *arena;
	SiftBsRawCmp cmp;
	void	   *arg;
	pg_atomic_uint32 *stop;
} BsOrder;

static inline int
order_cmp(const BsOrder *o, const BsEntry *a, const BsEntry *b)
{
	return o->s != NULL ? compare_entries(o->s, a, b) : raw_entry_cmp(o->arena, o->cmp, o->arg, a, b);
}

static inline bool
order_stopped(const BsOrder *o)
{
	if (o->s != NULL)
		CHECK_FOR_INTERRUPTS();
	return o->stop != NULL && pg_atomic_read_u32(o->stop) != 0;
}

static void
bs_insertion_sort(BsEntry *arr, uint64 lo, uint64 hi, const BsOrder *o)
{
	for (uint64 i = lo + 1; i < hi; i++)
	{
		BsEntry		key = arr[i];
		uint64		j = i;

		while (j > lo && order_cmp(o, &key, &arr[j - 1]) < 0)
		{
			arr[j] = arr[j - 1];
			j--;
		}
		arr[j] = key;
	}
}

static void
bs_sift_down(BsEntry *arr, uint64 lo, uint64 n, uint64 i, const BsOrder *o)
{
	for (;;)
	{
		uint64		largest = i;
		uint64		l = 2 * i + 1;
		uint64		r = l + 1;

		if (l < n && order_cmp(o, &arr[lo + l], &arr[lo + largest]) > 0)
			largest = l;
		if (r < n && order_cmp(o, &arr[lo + r], &arr[lo + largest]) > 0)
			largest = r;
		if (largest == i)
			break;
		{
			BsEntry		tmp = arr[lo + i];

			arr[lo + i] = arr[lo + largest];
			arr[lo + largest] = tmp;
		}
		i = largest;
	}
}

static void
bs_heapsort(BsEntry *arr, uint64 lo, uint64 hi, const BsOrder *o)
{
	uint64		n = hi - lo;

	if (n <= 1)
		return;
	for (uint64 i = n / 2; i > 0; i--)
		bs_sift_down(arr, lo, n, i - 1, o);
	for (uint64 i = n - 1; i > 0; i--)
	{
		BsEntry		tmp = arr[lo];

		arr[lo] = arr[lo + i];
		arr[lo + i] = tmp;
		bs_sift_down(arr, lo, i, 0, o);
	}
}

static void
bs_introsort(BsEntry *arr, uint64 lo, uint64 hi, int depth, const BsOrder *o)
{
	while (hi - lo > 24)
	{
		if (order_stopped(o))
			return;
		if (depth <= 0)
		{
			bs_heapsort(arr, lo, hi, o);
			return;
		}
		depth--;
		{
			uint64		mid = lo + (hi - lo) / 2;
			uint64		last = hi - 1;
			BsEntry		pivot;
			uint64		i = lo;
			uint64		j = last;

			/* Median-of-three pivot */
			if (order_cmp(o, &arr[mid], &arr[lo]) < 0)
			{
				BsEntry		t = arr[lo];

				arr[lo] = arr[mid];
				arr[mid] = t;
			}
			if (order_cmp(o, &arr[last], &arr[mid]) < 0)
			{
				BsEntry		t = arr[mid];

				arr[mid] = arr[last];
				arr[last] = t;
				if (order_cmp(o, &arr[mid], &arr[lo]) < 0)
				{
					t = arr[lo];
					arr[lo] = arr[mid];
					arr[mid] = t;
				}
			}
			pivot = arr[mid];
			for (;;)
			{
				while (order_cmp(o, &arr[i], &pivot) < 0)
					i++;
				while (order_cmp(o, &pivot, &arr[j]) < 0)
					j--;
				if (i >= j)
					break;
				{
					BsEntry		t = arr[i];

					arr[i] = arr[j];
					arr[j] = t;
				}
				i++;
				j--;
			}
			if (j + 1 - lo < hi - (j + 1))
			{
				bs_introsort(arr, lo, j + 1, depth, o);
				lo = j + 1;
			}
			else
			{
				bs_introsort(arr, j + 1, hi, depth, o);
				hi = j + 1;
			}
		}
	}
	if (hi > lo)
		bs_insertion_sort(arr, lo, hi, o);
}

typedef struct BsParSortJob
{
	BsEntry    *entries;
	const uint8 *arena;
	SiftBsRawCmp cmp;
	void	   *arg;
	uint64		nrows;
	uint32		nslices;
	int			depth;
	pg_atomic_uint32 next_slice;
	pg_atomic_uint32 stop;
} BsParSortJob;

static void
bsort_par_worker(int worker, void *ctx)
{
	BsParSortJob *j = ctx;
	const BsOrder o = {.arena = j->arena,.cmp = j->cmp,.arg = j->arg,.stop = &j->stop};

	(void) worker;
	for (;;)
	{
		uint32		s;
		uint64		lo;
		uint64		hi;

		if (pg_atomic_read_u32(&j->stop) != 0)
			return;
		s = pg_atomic_fetch_add_u32(&j->next_slice, 1);
		if (s >= j->nslices)
			return;
		lo = (j->nrows * (uint64) s) / (uint64) j->nslices;
		hi = (j->nrows * (uint64) (s + 1)) / (uint64) j->nslices;
		if (hi > lo)
			bs_introsort(j->entries, lo, hi, j->depth, &o);
	}
}

static void
bsort_par_stop(void *ctx)
{
	BsParSortJob *j = ctx;

	pg_atomic_write_u32(&j->stop, 1);
}

static void
merge_slices_raw(const BsEntry *src, BsEntry *dst, uint64 lo, uint64 mid, uint64 hi,
				 const uint8 *arena, SiftBsRawCmp cmp, void *arg)
{
	uint64		i = lo,
				j = mid,
				k = lo;

	while (i < mid && j < hi)
	{
		if (raw_entry_cmp(arena, cmp, arg, &src[i], &src[j]) <= 0)
			dst[k++] = src[i++];
		else
			dst[k++] = src[j++];
	}
	while (i < mid)
		dst[k++] = src[i++];
	while (j < hi)
		dst[k++] = src[j++];
}

static int
log2_depth(uint64 n)
{
	int			d = 2;

	while (n > 1)
	{
		n >>= 1;
		d += 2;
	}
	return d;
}

void
bsort_sort_in_memory(SiftBlockSort *s)
{
	const BsOrder o = {.s = s->is_tuple ? s : NULL,.arena = s->arena,.cmp = s->raw_cmp,.arg = s->raw_arg};
	int			depth;

	if (s->nrows <= 1)
		return;
	depth = log2_depth(s->nrows);
	if (!s->is_tuple && s->parallel_safe && s->nrows >= BSORT_PAR_MIN_ROWS && sift_par_pool_usable())
	{
		int			nt = sift_par_pool_threads();

		if (nt > 1)
		{
			uint64		max_t = s->nrows / BSORT_PAR_CHUNK;

			if ((uint64) nt > max_t)
				nt = (int) max_t;
		}
		if (nt > 1 && bsort_fits(s, s->nrows * sizeof(BsEntry)))
		{
			BsParSortJob job = {
				.entries = s->entries,
				.arena = s->arena,
				.cmp = s->raw_cmp,
				.arg = s->raw_arg,
				.nrows = s->nrows,
				.nslices = (uint32) nt,
				.depth = depth
			};
			BsEntry    *tmp;
			uint64		bounds[SIFT_PAR_MAX_THREADS + 1];

			pg_atomic_init_u32(&job.next_slice, 0);
			pg_atomic_init_u32(&job.stop, 0);
			PG_TRY();
			{
				sift_par_pool_start(nt, bsort_par_worker, bsort_par_stop, &job);
				bsort_par_worker(0, &job);
			}
			PG_FINALLY();
			{
				sift_par_pool_wait();
			}
			PG_END_TRY();
			for (int t = 0; t <= nt; t++)
				bounds[t] = (s->nrows * (uint64) t) / (uint64) nt;
			/* MEM[MEM-AGG-25]: temporary merge buffer admitted beside the run and tape */
			/* check-memory: allow temporary merge buffer bounded by s->budget (<= MaxAllocSize / 4) */
			tmp = MemoryContextAlloc(s->cx, s->nrows * sizeof(BsEntry));
			bsort_memory(s);
			{
				BsEntry    *src = s->entries;
				BsEntry    *dst = tmp;
				int			slices = nt;

				while (slices > 1)
				{
					int			next_slices = 0;
					uint64		next_bounds[SIFT_PAR_MAX_THREADS + 1];

					next_bounds[0] = 0;
					for (int p = 0; p < slices; p += 2)
					{
						if (p + 1 < slices)
						{
							merge_slices_raw(src, dst, bounds[p], bounds[p + 1], bounds[p + 2],
											 s->arena, s->raw_cmp, s->raw_arg);
							next_bounds[++next_slices] = bounds[p + 2];
						}
						else
						{
							memcpy(dst + bounds[p], src + bounds[p],
								   (bounds[p + 1] - bounds[p]) * sizeof(BsEntry));
							next_bounds[++next_slices] = bounds[p + 1];
						}
					}
					memcpy(bounds, next_bounds, (next_slices + 1) * sizeof(uint64));
					slices = next_slices;
					{
						BsEntry    *sw = src;

						src = dst;
						dst = sw;
					}
				}
				if (src != s->entries)
					memcpy(s->entries, src, s->nrows * sizeof(BsEntry));
			}
			pfree(tmp);
			return;
		}
	}
	bs_introsort(s->entries, 0, s->nrows, depth, &o);
}

/* ---- Construction & Input ---- */

static SiftBlockSort *
bsort_alloc_common(MemoryContext parent, uint64 budget, int64 bound, bool random_access, bool parallel_safe)
{
	MemoryContext cx = sift_mem_allocset_exact_create(parent, "sift block sort");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftBlockSort *s = palloc0(sizeof(SiftBlockSort));

	s->cx = cx;
	s->cmp_cx = AllocSetContextCreate(cx, "sift block sort cmp", ALLOCSET_SMALL_SIZES);
	s->budget = Min(Max(budget, BSORT_MIN_BUDGET), (uint64) MaxAllocSize / 4);
	s->run_rows = sift_limit(bsort_run_rows, PG_UINT32_MAX);
	s->bound = bound;
	s->random_access = random_access;
	s->parallel_safe = parallel_safe;
	MemoryContextSwitchTo(old);
	return s;
}

SiftBlockSort *
sift_bsort_begin_raw(MemoryContext parent, uint64 budget, int64 bound,
					 bool random_access, bool parallel_safe,
					 SiftBsRawCmp cmp, void *cmp_arg)
{
	SiftBlockSort *s = bsort_alloc_common(parent, budget, bound, random_access, parallel_safe);

	s->is_tuple = false;
	s->raw_cmp = cmp;
	s->raw_arg = cmp_arg;
	return s;
}

SiftBlockSort *
sift_bsort_begin_tuple(MemoryContext parent, TupleDesc desc, int nkeys,
					   const AttrNumber *attnos, const Oid *sortops,
					   const Oid *collations, const bool *nulls_first,
					   uint64 budget, int64 bound, bool random_access)
{
	SiftBlockSort *s = bsort_alloc_common(parent, budget, bound, random_access, false);
	MemoryContext old = MemoryContextSwitchTo(s->cx);

	s->is_tuple = true;
	s->desc = CreateTupleDescCopy(desc);
	s->nkeys = nkeys;
	if (nkeys > 0)
	{
		/* check-memory: allow bounded by sort key count (nkeys) */
		s->attnos = palloc(nkeys * sizeof(AttrNumber));
		/* check-memory: allow bounded by sort key count (nkeys) */
		s->ssup = palloc0(nkeys * sizeof(SortSupportData));
		for (int k = 0; k < nkeys; k++)
		{
			s->attnos[k] = attnos[k];
			s->ssup[k].ssup_cxt = s->cx;
			s->ssup[k].ssup_collation = collations != NULL ? collations[k] : InvalidOid;
			s->ssup[k].ssup_nulls_first = nulls_first != NULL ? nulls_first[k] : false;
			s->ssup[k].ssup_attno = attnos[k];
			PrepareSortSupportFromOrderingOp(sortops[k], &s->ssup[k]);
		}
		s->k0_byval = TupleDescAttr(s->desc, attnos[0] - 1)->attbyval;
	}
	s->cmp_a = MakeSingleTupleTableSlot(s->desc, &TTSOpsMinimalTuple);
	s->cmp_b = MakeSingleTupleTableSlot(s->desc, &TTSOpsMinimalTuple);
	MemoryContextSwitchTo(old);
	return s;
}

void
sift_bsort_set_bound(SiftBlockSort *s, int64 bound)
{
	Assert(!s->finished);
	s->bound = bound;
}

static void *
grow_run_buffer(SiftBlockSort *s, void *old, Size used, Size bytes)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, grow_run_buffer_visits, count));
	/* MEM[MEM-AGG-25]: run_room reserves the new capacity with the original buffer still live */
	void	   *buf = MemoryContextAlloc(s->cx, bytes);

	bsort_memory(s);
	if (old != NULL)
	{
		memcpy(buf, old, used);
		pfree(old);
	}
	return buf;
}

static void
run_room(SiftBlockSort *s, uint64 aligned)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, run_room_visits, count));
	uint64		entries;
	uint64		arena;

	if (s->nrows > 0 && s->nrows >= s->run_rows)
		bsort_spill_current_run(s);
	while (true)
	{
		uint64		extra = 0;

		entries = s->entries_cap;
		arena = s->arena_cap;
		if (s->nrows == entries)
		{
			entries = entries ? entries * 2 : BSORT_INIT_ENTRIES;
			extra += entries * sizeof(BsEntry);
		}
		if (s->arena_used + aligned > arena)
		{
			arena = Max(s->arena_used + aligned, s->nrows ? arena * 2 : BSORT_INIT_ARENA);
			extra += arena;
		}
		if (extra == 0)
			return;
		if (s->nrows == 0 || bsort_fits(s, extra))
			break;
		if (!bsort_try_prune_bound(s))
			bsort_spill_current_run(s);
	}
	if (entries != s->entries_cap)
	{
		s->entries = grow_run_buffer(s, s->entries, s->nrows * sizeof(BsEntry), entries * sizeof(BsEntry));
		s->entries_cap = entries;
	}
	if (arena != s->arena_cap)
	{
		if (s->nrows == 0 && s->arena != NULL)
		{
			pfree(s->arena);
			s->arena = NULL;
		}
		s->arena = grow_run_buffer(s, s->arena, s->arena_used, arena);
		s->arena_cap = arena;
	}
}

static void
bsort_append_row(SiftBlockSort *s, uint64 k0, uint32 len_flags, const void *data)
{
	uint32		len = len_flags & BSORT_LEN_MASK;
	uint64		aligned = MAXALIGN(len);

	Assert(!s->finished);
	if (s->bound == 0)
		return;
	run_room(s, aligned);
	if (len > 0)
		memcpy(s->arena + s->arena_used, data, len);
	s->entries[s->nrows++] = (BsEntry) {
		.k0 = k0,
		.off = s->arena_used,
		.len_flags = len_flags
	};
	s->arena_used += aligned;
	s->row_bytes = Max(s->row_bytes, aligned);
	s->total_rows++;
}

void
sift_bsort_put_raw(SiftBlockSort *s, uint64 k0, const void *data, uint32 len)
{
	Assert(!s->is_tuple);
	bsort_append_row(s, k0, len & BSORT_LEN_MASK, data);
}

int
sift_bsort_bytes_cmp(const uint8 *a, uint32 alen, uint64 ak0, const uint8 *b, uint32 blen, uint64 bk0, void *arg)
{
	const uint32 m = Min(alen, blen);
	int			c;

	(void) arg;
	if (ak0 != bk0)
		return ak0 < bk0 ? -1 : 1;
	c = m > 8 ? memcmp(a + 8, b + 8, m - 8) : 0;
	return c != 0 ? c : (alen > blen) - (alen < blen);
}

void
sift_bsort_put_bytes(SiftBlockSort *s, const void *data, uint32 len)
{
	uint64		k0 = 0;

	for (uint32 i = 0; i < Min(len, 8); i++)
		k0 |= (uint64) ((const uint8 *) data)[i] << (56 - 8 * i);
	sift_bsort_put_raw(s, k0, data, len);
}

void
sift_bsort_put_slot(SiftBlockSort *s, TupleTableSlot *slot)
{
	MemoryContext old;
	MinimalTuple mt;
	uint64		k0 = 0;
	uint32		flags = 0;

	Assert(s->is_tuple);
	if (s->bound == 0)
		return;
	if (s->k0_byval && s->nkeys > 0)
	{
		bool		isnull;
		Datum		d = slot_getattr(slot, s->attnos[0], &isnull);

		if (isnull)
			flags = BSORT_K0_NULL_FLAG;
		else
			k0 = (uint64) d;
	}
	old = MemoryContextSwitchTo(s->cx);
	mt = ExecCopySlotMinimalTuple(slot);
	MemoryContextSwitchTo(old);
	bsort_append_row(s, k0, (mt->t_len & BSORT_LEN_MASK) | flags, mt);
	pfree(mt);
}

/* ---- Finish, Read, Skip, Rescan, Mark/Restore ---- */

void
sift_bsort_finish(SiftBlockSort *s)
{
	if (s->finished)
		return;
	s->finished = true;
	s->emitted = 0;
	s->rpos = (BsRandPos) {0};
	s->rmark = (BsRandPos) {0};
	if (s->bound == 0)
	{
		s->nrows = 0;
		s->total_rows = 0;
		return;
	}
	if (s->tape.nruns == 0)
	{
		bsort_sort_in_memory(s);
		if (s->bound > 0 && s->nrows > (uint64) s->bound)
			s->nrows = (uint64) s->bound;
		s->total_rows = s->nrows;
		return;
	}
	if (s->nrows > 0)
		bsort_spill_current_run(s);
	s->stats.initial_runs = s->tape.nruns;
	s->stats.run_bytes = s->spilled_bytes;
	s->stats.budget = s->budget;
	bsort_memory(s);
	/* Release in-memory sort buffers before allocating k-way merge read buffers */
	if (s->entries != NULL)
	{
		pfree(s->entries);
		s->entries = NULL;
		s->entries_cap = 0;
	}
	if (s->arena != NULL)
	{
		pfree(s->arena);
		s->arena = NULL;
		s->arena_cap = 0;
		s->arena_used = 0;
	}
	bsort_merge_runs(s);
}

void
sift_bsort_end(SiftBlockSort *s)
{
	if (s == NULL)
		return;
	bsort_heap_free_runs(s);
	if (s->tape.data != NULL)
		bsort_tape_close(&s->tape);
	if (s->rand_file != NULL)
		BufFileClose(s->rand_file);
	if (s->cmp_a != NULL)
		ExecDropSingleTupleTableSlot(s->cmp_a);
	if (s->cmp_b != NULL)
		ExecDropSingleTupleTableSlot(s->cmp_b);
	if (s->desc != NULL)
		FreeTupleDesc(s->desc);
	MemoryContextDelete(s->cx);
}

const SiftBsStats *
sift_bsort_stats(const SiftBlockSort *s)
{
	return &s->stats;
}

bool
sift_bsort_spilled(const SiftBlockSort *s)
{
	return s->tape.nruns > 0;
}

uint64
sift_bsort_nrows(const SiftBlockSort *s)
{
	return s->total_rows;
}

uint64
sift_bsort_spilled_bytes(const SiftBlockSort *s)
{
	return s->spilled_bytes;
}
