/*
 * col/f2/build/stage.c - compressed in-RAM granule staging (spill-only-on-overflow)
 * and per-partition k-way min-heap merge for Format 2 builds.
 */
#include "postgres.h"

#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/buffile.h"
#include "storage/fd.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"
#include "utils/memutils.h"

#include "col/f2/build/stage_int.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/range.h"

typedef struct StageLocalSlice
{
	SiftF2StageSlice s;
	int			next_in_part;
} StageLocalSlice;

struct SiftF2Stage
{
	const SiftF2Rel *f;
	const SiftF2BuildRange *splits;
	int			nparts;
	Size		budget;
	Size		work_cap;
	Size		pool_cap;
	Size		pool_used;
	pg_atomic_uint64 *shared_pool_used;
	bool		parallel;
	bool		keys_cover_order;
	int			worker_id;
	int			nparticipants;
	dsa_area   *dsa;
	SharedFileSet *fileset;
	SiftF2StageWorkerSlot *slots;
	MemoryContext cx;
	MemoryContext pool_cx;
	BufFile    *spill_file;
	BufFile    *reduce_files[2];
	int			reduce_end_fileno[2];
	int64		reduce_end_offset[2];
	StageLocalSlice *local;
	int			nlocal;
	int			caplocal;
	int		   *part_head;
	Size	   *in_ram_bytes;
#ifdef SIFT_TESTING
	SiftF2StageStats *stats;
#endif
};

#ifdef SIFT_TESTING
static void
stats_add_pool(SiftF2Stage *st, int64 delta)
{
	uint64		cur;
	uint64		peak;

	if (st->stats == NULL)
		return;
	if (delta >= 0)
		cur = pg_atomic_add_fetch_u64(&st->stats->cur_bytes, (uint64) delta);
	else
		cur = pg_atomic_sub_fetch_u64(&st->stats->cur_bytes, (uint64) (-delta));
	peak = pg_atomic_read_u64(&st->stats->peak_bytes);
	while (cur > peak && !pg_atomic_compare_exchange_u64(&st->stats->peak_bytes, &peak, cur))
		;
}

static void
stats_add_spill(SiftF2Stage *st, uint64 bytes, uint64 files, uint64 slices)
{
	if (st->stats == NULL)
		return;
	if (bytes > 0)
		(void) pg_atomic_fetch_add_u64(&st->stats->temp_bytes, bytes);
	if (files > 0)
		(void) pg_atomic_fetch_add_u64(&st->stats->temp_files, files);
	if (slices > 0)
		(void) pg_atomic_fetch_add_u64(&st->stats->spilled_slices, slices);
}
#else
#define stats_add_pool(st, delta)			((void) 0)
#define stats_add_spill(st, b, f, s)		((void) 0)
#endif

Size
sift_f2_stage_work_cap(Size budget)
{
	Size		cap = Max((Size) 128 * 1024, Min((Size) 64 << 20, budget / 4));

	return Min(cap, Max((Size) 128 * 1024, budget / 2));
}

Size
sift_f2_stage_pool_cap(Size budget)
{
	Size		work = sift_f2_stage_work_cap(budget);

	return budget > work ? budget - work : budget / 2;
}

SiftF2Stage *
sift_f2_stage_begin(const SiftF2Rel *f, const SiftF2BuildRange *splits, int nparts,
					Size budget, bool parallel, int worker_id, int nparticipants,
					dsa_area *dsa, SharedFileSet *fileset, SiftF2StageWorkerSlot *slots,
					pg_atomic_uint64 *shared_pool_used
#ifdef SIFT_TESTING
					,SiftF2StageStats *stats
#endif
)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 stage");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftF2Stage *st = palloc0(sizeof(SiftF2Stage));

	st->f = f;
	st->splits = splits;
	st->nparts = nparts;
	st->budget = budget;
	st->work_cap = sift_f2_stage_work_cap(budget);
	st->pool_cap = sift_f2_stage_pool_cap(budget);
	st->shared_pool_used = shared_pool_used;
	if (parallel && nparticipants > 1)
	{
		Size		total_pool = Min(st->pool_cap * (Size) nparticipants,
									 Max((Size) 64 * 1024, (Size) sift_mem_maint_kb() * 1024 * 3 / 4));
		Size		per_worker = total_pool / (Size) nparticipants;

		if (st->budget > per_worker)
			st->work_cap = Max(st->work_cap, Min(st->budget / 2, st->budget - per_worker));
		st->pool_cap = shared_pool_used != NULL ? total_pool : Max((Size) 64 * 1024, per_worker);
	}
	st->parallel = parallel;
	st->keys_cover_order = f->spec.nsort <= SIFT_BOUND_COMPS && sift_spec_int_keys(&f->spec) == f->spec.nsort;
	st->worker_id = worker_id;
	st->nparticipants = nparticipants;
	st->dsa = dsa;
	st->fileset = fileset;
	st->slots = slots;
#ifdef SIFT_TESTING
	st->stats = stats;
#endif
	st->cx = cx;
	if (!parallel)
		st->pool_cx = sift_mem_allocset_create(cx, "sift f2 stage pool");
	st->caplocal = Max(32, nparts * 2);
	st->local = palloc((Size) st->caplocal * sizeof(StageLocalSlice));
	st->part_head = palloc((Size) nparts * sizeof(int));
	for (int p = 0; p < nparts; p++)
		st->part_head[p] = -1;
	st->in_ram_bytes = palloc0((Size) nparts * sizeof(Size));
	MemoryContextSwitchTo(old);
	return st;
}

bool
sift_f2_stage_work_full(const SiftF2Stage *st, const SiftRowBuf *rb)
{
	return rb->mem_bytes >= st->work_cap || sift_rowbuf_at_cap(rb, 0);
}

static void
spill_name(char *buf, Size len, int worker_id)
{
	snprintf(buf, len, "f2_stage_%d", worker_id);
}

static BufFile *
ensure_spill_file(SiftF2Stage *st)
{
	if (st->spill_file == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(st->cx);

		if (st->parallel)
		{
			char		name[32];

			spill_name(name, sizeof(name), st->worker_id);
			st->spill_file = BufFileCreateFileSet(&st->fileset->fs, name);
		}
		else
			st->spill_file = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
		stats_add_spill(st, 0, 1, 0);
	}
	return st->spill_file;
}

static void
write_to_spill(SiftF2Stage *st, SiftF2StageSlice *s, const void *data, uint32 len)
{
	BufFile    *f = ensure_spill_file(st);

	BufFileTell(f, &s->fileno, &s->offset);
	BufFileWrite(f, data, len);
	s->in_spill = true;
	stats_add_spill(st, len, 0, 1);
}

static Size
pool_used_now(const SiftF2Stage *st)
{
	return st->shared_pool_used != NULL ? (Size) pg_atomic_read_u64(st->shared_pool_used) : st->pool_used;
}

static void
pool_used_add(SiftF2Stage *st, int64 delta)
{
	if (delta >= 0)
	{
		st->pool_used += (Size) delta;
		if (st->shared_pool_used != NULL)
			(void) pg_atomic_fetch_add_u64(st->shared_pool_used, (uint64) delta);
	}
	else
	{
		Size		sub = (Size) (-delta);

		st->pool_used = st->pool_used > sub ? st->pool_used - sub : 0;
		if (st->shared_pool_used != NULL)
			(void) pg_atomic_fetch_sub_u64(st->shared_pool_used, (uint64) sub);
	}
	stats_add_pool(st, delta);
}

static bool
evict_largest_partition(SiftF2Stage *st, Size need)
{
	int			victim = -1;
	Size		best = 0;
	Size		freed = 0;

	for (int p = 0; p < st->nparts; p++)
	{
		if (st->in_ram_bytes[p] > best)
		{
			best = st->in_ram_bytes[p];
			victim = p;
		}
	}
	if (victim < 0)
		return false;

	for (int idx = st->part_head[victim]; idx >= 0 && (need == 0 || freed < need); idx = st->local[idx].next_in_part)
	{
		SiftF2StageSlice *s = &st->local[idx].s;

		if (s->in_spill)
			continue;
		if (st->parallel)
		{
			void	   *ptr = dsa_get_address(st->dsa, s->dp);

			write_to_spill(st, s, ptr, s->comp_len);
			dsa_free(st->dsa, s->dp);
			s->dp = InvalidDsaPointer;
		}
		else
		{
			write_to_spill(st, s, s->local_ptr, s->comp_len);
			pfree(s->local_ptr);
			s->local_ptr = NULL;
		}
		st->in_ram_bytes[victim] = st->in_ram_bytes[victim] > s->comp_len ? st->in_ram_bytes[victim] - s->comp_len : 0;
		pool_used_add(st, -(int64) s->comp_len);
		freed += s->comp_len;
	}
	return freed > 0;
}

static void
store_slice(SiftF2Stage *st, int part_idx, uint32 nrows, uint32 ndels, uint32 raw_len, const char *data, uint32 comp_len)
{
	SiftF2StageSlice s = {
		.part_idx = (uint32) part_idx,
		.worker_id = (uint32) st->worker_id,
		.nrows = nrows,
		.ndels = ndels,
		.raw_len = raw_len,
		.comp_len = comp_len
	};
	int			idx;

	while (pool_used_now(st) + comp_len > st->pool_cap)
	{
		Size		need = pool_used_now(st) + comp_len - st->pool_cap;

		if (!evict_largest_partition(st, need))
			break;
	}
	if (pool_used_now(st) + comp_len <= st->pool_cap)
	{
		if (st->parallel)
		{
			dsa_pointer dp = dsa_allocate_extended(st->dsa, comp_len, DSA_ALLOC_NO_OOM);

			while (dp == InvalidDsaPointer && evict_largest_partition(st, comp_len))
				dp = dsa_allocate_extended(st->dsa, comp_len, DSA_ALLOC_NO_OOM);
			if (dp != InvalidDsaPointer)
			{
				memcpy(dsa_get_address(st->dsa, dp), data, comp_len);
				s.dp = dp;
			}
		}
		else
		{
			s.local_ptr = MemoryContextAlloc(st->pool_cx, comp_len);
			memcpy(s.local_ptr, data, comp_len);
		}
	}
	if (!s.in_spill && s.dp == InvalidDsaPointer && s.local_ptr == NULL)
		write_to_spill(st, &s, data, comp_len);
	else
	{
		st->in_ram_bytes[part_idx] += comp_len;
		pool_used_add(st, (int64) comp_len);
	}

	if (st->nlocal == st->caplocal)
	{
		MemoryContext old = MemoryContextSwitchTo(st->cx);
		Size		bytes = sift_alloc_grow((Size) st->caplocal * sizeof(StageLocalSlice),
											(Size) (st->nlocal + 1) * sizeof(StageLocalSlice),
											"staged build slices");

		st->caplocal = (int) (bytes / sizeof(StageLocalSlice));
		st->local = repalloc(st->local, (Size) st->caplocal * sizeof(StageLocalSlice));
		MemoryContextSwitchTo(old);
	}
	idx = st->nlocal++;
	st->local[idx].s = s;
	st->local[idx].next_in_part = st->part_head[part_idx];
	st->part_head[part_idx] = idx;
}

typedef struct DelHash
{
	const SiftPendDelRec *ended;
	uint32	   *slots;			/* 0: empty, else index + 1 */
	size_t		mask;
} DelHash;

static DelHash
del_hash_build(const SiftPendDelRec *ended, int nended)
{
	size_t		size = pg_nextpower2_64(2 * (uint64) Max(nended, 1));
	DelHash		dh = {.ended = ended,.slots = palloc0(size * sizeof(uint32)),.mask = size - 1};	/* check-memory: allow bounded by working SiftRowBuf cap */

	for (int i = 0; i < nended; i++)
	{
		size_t		h = sift_fmix64(ended[i].tid) & dh.mask;

		while (dh.slots[h] != 0)
			h = (h + 1) & dh.mask;
		dh.slots[h] = (uint32) (i + 1);
	}
	return dh;
}

static const SiftPendDelRec *
del_hash_find(const DelHash *dh, uint64 tid)
{
	size_t		h = sift_fmix64(tid) & dh->mask;

	while (dh->slots[h] != 0)
	{
		uint32		idx = dh->slots[h] - 1;

		if (dh->ended[idx].tid == tid)
			return &dh->ended[idx];
		h = (h + 1) & dh->mask;
	}
	return NULL;
}

static int
find_split_start(const SiftRowBuf *rb, int lo, int hi, const uint8 *bound)
{
	while (lo < hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (memcmp(rb->keys[mid], bound, SIFT_BOUND_BYTES) < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

void
sift_f2_stage_flush_work(SiftF2Stage *st, SiftRowBuf *rb, const SiftPendDelRec *ended, int nended)
{
	MemoryContext tmp_cx;
	MemoryContext old;
	DelHash		dh = {0};
	StringInfoData slice_buf;
	SiftF2StageDel *dels = NULL;
	int			dels_cap = 0;
	int			cur_lo = 0;

	if (rb->n == 0)
		return;
	tmp_cx = sift_mem_allocset_create(st->cx, "sift f2 stage flush");
	old = MemoryContextSwitchTo(tmp_cx);
	sift_rowbuf_sort(rb, &st->f->spec);
	if (nended > 0)
		dh = del_hash_build(ended, nended);
	initStringInfo(&slice_buf);

	for (int p = 0; p < st->nparts && cur_lo < rb->n; p++)
	{
		int			hi = (p + 1 < st->nparts) ? find_split_start(rb, cur_lo, rb->n, st->splits[p + 1].lo) : rb->n;
		int			ndels = 0;

		CHECK_FOR_INTERRUPTS();
		if (hi <= cur_lo)
			continue;
		if (nended > 0)
		{
			for (int r = cur_lo; r < hi; r++)
			{
				const SiftPendDelRec *d = del_hash_find(&dh, rb->tid[r]);

				if (d == NULL)
					continue;
				if (ndels == dels_cap)
				{
					dels_cap = Max(32, dels_cap * 2);
					dels = dels ? repalloc(dels, (Size) dels_cap * sizeof(SiftF2StageDel))
						: palloc((Size) dels_cap * sizeof(SiftF2StageDel));
				}
				dels[ndels++] = (SiftF2StageDel) {.row_idx = (uint32) (r - cur_lo),.xmax = d->xmax,.cmax = d->cmax};
			}
		}
		sift_f2_stage_encode_slice(rb, cur_lo, hi, &st->f->spec, dels, ndels, &slice_buf);
		store_slice(st, p, (uint32) (hi - cur_lo), (uint32) ndels, (uint32) slice_buf.len, slice_buf.data, (uint32) slice_buf.len);
		cur_lo = hi;
	}
	{
		Size		tmp_freed = MemoryContextMemAllocated(tmp_cx, true);

		MemoryContextSwitchTo(old);
		MemoryContextDelete(tmp_cx);
		sift_mem_release_os(tmp_freed);
	}
}

void
sift_f2_stage_scan_done(SiftF2Stage *st)
{
	if (!st->parallel)
		return;
	st->slots[st->worker_id].nslices = (uint32) st->nlocal;
	if (st->nlocal > 0)
	{
		Size		bytes = (Size) st->nlocal * sizeof(SiftF2StageSlice);
		dsa_pointer dp = dsa_allocate_extended(st->dsa, bytes, DSA_ALLOC_NO_OOM);
		SiftF2StageSlice *dst;

		while (dp == InvalidDsaPointer && evict_largest_partition(st, bytes))
			dp = dsa_allocate_extended(st->dsa, bytes, DSA_ALLOC_NO_OOM);
		if (dp == InvalidDsaPointer)
			dp = dsa_allocate(st->dsa, bytes);
		dst = dsa_get_address(st->dsa, dp);
		for (int i = 0; i < st->nlocal; i++)
			dst[i] = st->local[i].s;
		st->slots[st->worker_id].slices_dp = dp;
	}
	else
		st->slots[st->worker_id].slices_dp = InvalidDsaPointer;
	if (st->local != NULL)
	{
		pfree(st->local);
		st->local = NULL;
		st->nlocal = 0;
		st->caplocal = 0;
	}
	if (st->part_head != NULL)
	{
		pfree(st->part_head);
		st->part_head = NULL;
	}
	if (st->in_ram_bytes != NULL)
	{
		pfree(st->in_ram_bytes);
		st->in_ram_bytes = NULL;
	}
	if (st->spill_file != NULL)
	{
		BufFileExportFileSet(st->spill_file);
		BufFileClose(st->spill_file);
		st->spill_file = NULL;
		st->slots[st->worker_id].spilled = true;
	}
}

/* ---- Phase 2: per-partition k-way min-heap merge ---- */

typedef struct MergeHeap
{
	StageSliceCursor **items;
	int			n;
	bool		keys_cover_order;
} MergeHeap;

static void
heap_sift_down(MergeHeap *h, int idx)
{
	StageSliceCursor *x = h->items[idx];

	for (;;)
	{
		int			left = 2 * idx + 1;
		int			right = left + 1;
		int			best = left;

		if (left >= h->n)
			break;
		if (right < h->n && sift_f2_stage_cursor_cmp(h->items[right], h->items[left], h->keys_cover_order) < 0)
			best = right;
		if (sift_f2_stage_cursor_cmp(x, h->items[best], h->keys_cover_order) <= 0)
			break;
		h->items[idx] = h->items[best];
		idx = best;
	}
	h->items[idx] = x;
}

static void
free_consumed_slice(SiftF2Stage *st, const SiftF2StageSlice *s)
{
	if (s->in_spill)
		return;
	if (st->parallel && s->dp != InvalidDsaPointer)
	{
		dsa_free(st->dsa, s->dp);
		pool_used_add(st, -(int64) s->comp_len);
	}
	else if (!st->parallel && s->local_ptr != NULL)
	{
		pfree(s->local_ptr);
		pool_used_add(st, -(int64) s->comp_len);
	}
}

static void
stage_merge_batch(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *batch, int k,
				  BufFile **spill_handles, BufFile *reduce_in, BufFile *reduce_out,
				  SiftF2StageSlice *reduced_out, SiftF2Build *bs)
{
	const SiftPartSpec *spec = &st->f->spec;
	MergeHeap	h = {
		.items = palloc((Size) k * sizeof(StageSliceCursor *)),
		.n = 0,
		.keys_cover_order = st->keys_cover_order
	};
	SiftCell   *cells = palloc0((Size) spec->ncols * sizeof(SiftCell));
	SiftCell  **elem = palloc0((Size) spec->ncols * sizeof(SiftCell *));
	uint32	   *elem_cap = palloc0((Size) spec->ncols * sizeof(uint32));
	SiftRowBuf *dst_rb = bs == NULL ? sift_rowbuf_new(spec) : NULL;
	SiftF2StageDel *dels = NULL;
	int			ndels = 0;
	int			dels_cap = 0;

	if (bs == NULL)
	{
		Size		hdr_written pg_attribute_unused() = sift_f2_stage_stream_begin(reduce_out, &reduced_out->fileno, &reduced_out->offset);

		stats_add_spill(st, hdr_written, 0, 0);
	}

	for (int i = 0; i < k; i++)
	{
		SiftF2StageSlice *s = &batch[i];
		const void *mem_base = NULL;
		BufFile    *sf = NULL;

		if (s->in_spill)
		{
			if (s->worker_id == UINT32_MAX)
				sf = reduce_in;
			else if (st->parallel)
			{
				if (spill_handles[s->worker_id] == NULL)
				{
					char		name[32];

					spill_name(name, sizeof(name), (int) s->worker_id);
					spill_handles[s->worker_id] = BufFileOpenFileSet(&st->fileset->fs, name, O_RDONLY, false);
				}
				sf = spill_handles[s->worker_id];
			}
			else
				sf = st->spill_file;
		}
		else
			mem_base = st->parallel ? dsa_get_address(st->dsa, s->dp) : s->local_ptr;

		h.items[h.n++] = sift_f2_stage_cursor_open(merge_cx, s, spec, mem_base, sf);
	}
	for (int i = h.n / 2 - 1; i >= 0; i--)
		heap_sift_down(&h, i);

	while (h.n > 0)
	{
		StageSliceCursor *top = h.items[0];
		SiftF2StageDel del;
		bool		has_del = false;

		CHECK_FOR_INTERRUPTS();
		sift_f2_stage_cursor_emit(top, cells, elem, elem_cap, merge_cx, dst_rb, &del, &has_del, bs);
		if (bs == NULL)
		{
			if (has_del)
			{
				if (ndels == dels_cap)
				{
					dels_cap = Max(32, dels_cap * 2);
					dels = dels ? repalloc(dels, (Size) dels_cap * sizeof(SiftF2StageDel))
						: palloc((Size) dels_cap * sizeof(SiftF2StageDel));
				}
				dels[ndels++] = del;
			}
			if (dst_rb->n >= SIFT_STAGE_CHUNK_ROWS || dst_rb->mem_bytes >= SIFT_STAGE_CHUNK_TARGET_RAW || sift_rowbuf_at_cap(dst_rb, 0))
			{
				Size		freed = dst_rb->mem_bytes;
				Size		chunk_written pg_attribute_unused() = sift_f2_stage_stream_chunk(dst_rb, dels, ndels, reduce_out);

				stats_add_spill(st, chunk_written, 0, 0);
				sift_rowbuf_free(dst_rb);
				sift_mem_release_os(freed);
				dst_rb = sift_rowbuf_new(spec);
				ndels = 0;
			}
		}
		if (sift_f2_stage_cursor_advance(top))
			heap_sift_down(&h, 0);
		else
		{
			const SiftF2StageSlice *done_slice = sift_f2_stage_cursor_slice(top);

			sift_f2_stage_cursor_close(top);
			free_consumed_slice(st, done_slice);
			h.n--;
			if (h.n > 0)
			{
				h.items[0] = h.items[h.n];
				heap_sift_down(&h, 0);
			}
		}
	}

	if (bs == NULL)
	{
		Size		freed = dst_rb->mem_bytes;
		Size		chunk_written pg_attribute_unused() = sift_f2_stage_stream_chunk(dst_rb, dels, ndels, reduce_out);
		Size		end_written pg_attribute_unused() = sift_f2_stage_stream_end(reduce_out);

		stats_add_spill(st, chunk_written + end_written, 0, 1);
		*reduced_out = (SiftF2StageSlice) {
			.part_idx = batch[0].part_idx,
			.worker_id = UINT32_MAX,
			.in_spill = true,
			.fileno = reduced_out->fileno,
			.offset = reduced_out->offset
		};
		sift_rowbuf_free(dst_rb);
		sift_mem_release_os(freed);
	}
	pfree(h.items);
	pfree(cells);
	for (int c = 0; c < spec->ncols; c++)
		if (elem[c] != NULL)
			pfree(elem[c]);
	pfree(elem);
	pfree(elem_cap);
	if (dels != NULL)
		pfree(dels);
}

static int
collect_part_slices(const SiftF2Stage *st, int part_idx, SiftF2StageSlice **out)
{
	int			cap = 16;
	int			n = 0;
	SiftF2StageSlice *arr = palloc((Size) cap * sizeof(SiftF2StageSlice));

	if (st->parallel)
	{
		for (int w = 0; w < st->nparticipants; w++)
		{
			const SiftF2StageWorkerSlot *slot = &st->slots[w];
			const SiftF2StageSlice *ws;

			if (slot->nslices == 0)
				continue;
			ws = dsa_get_address(st->dsa, slot->slices_dp);
			for (uint32 i = 0; i < slot->nslices; i++)
			{
				if ((int) ws[i].part_idx != part_idx)
					continue;
				if (n == cap)
				{
					Size		bytes = sift_alloc_grow((Size) cap * sizeof(SiftF2StageSlice),
														(Size) (n + 1) * sizeof(SiftF2StageSlice),
														"staged partition slices");

					cap = (int) (bytes / sizeof(SiftF2StageSlice));
					arr = repalloc(arr, (Size) cap * sizeof(SiftF2StageSlice));
				}
				arr[n++] = ws[i];
			}
		}
	}
	else
	{
		for (int idx = st->part_head[part_idx]; idx >= 0; idx = st->local[idx].next_in_part)
		{
			if (n == cap)
			{
				Size		bytes = sift_alloc_grow((Size) cap * sizeof(SiftF2StageSlice),
													(Size) (n + 1) * sizeof(SiftF2StageSlice),
													"staged partition slices");

				cap = (int) (bytes / sizeof(SiftF2StageSlice));
				arr = repalloc(arr, (Size) cap * sizeof(SiftF2StageSlice));
			}
			arr[n++] = st->local[idx].s;
		}
	}
	*out = arr;
	return n;
}

static void
merge_partition(SiftF2Stage *st, SiftF2Build *bs, int part_idx)
{
	MemoryContext merge_cx = sift_mem_allocset_create(st->cx, "sift f2 stage merge");
	MemoryContext old = MemoryContextSwitchTo(merge_cx);
	SiftF2StageSlice *slices = NULL;
	int			k = collect_part_slices(st, part_idx, &slices);
	int			fanin = (int) Max(4, st->budget / SIFT_STAGE_CHUNK_TARGET_RAW);
	BufFile   **spill_handles;
	BufFile    *reduce_in = NULL;
	int			pass = 0;
	bool		any_spilled = false;

	if (k == 0)
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(merge_cx);
		return;
	}
	for (int i = 0; i < k; i++)
	{
		if (slices[i].in_spill)
		{
			any_spilled = true;
			break;
		}
	}
	if (any_spilled)
		fanin = Min(fanin, (int) Max(24, (st->budget * 2 / 3) / SIFT_STAGE_CHUNK_TARGET_RAW));
	spill_handles = palloc0((Size) st->nparticipants * sizeof(BufFile *));

	while (k > fanin && (any_spilled || temp_file_limit != 0))
	{
		int			rslot = pass & 1;
		BufFile    *reduce_out;
		int			next_k = 0;
		int			batch_limit = k < 2 * fanin ? (k - fanin + 1) : k;

		if (st->reduce_files[rslot] == NULL)
		{
			MemoryContext rcx = MemoryContextSwitchTo(st->cx);

			st->reduce_files[rslot] = BufFileCreateTemp(false);
			MemoryContextSwitchTo(rcx);
			stats_add_spill(st, 0, 1, 0);
		}
		reduce_out = st->reduce_files[rslot];
		if (BufFileSeek(reduce_out, st->reduce_end_fileno[rslot], st->reduce_end_offset[rslot], SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: staged build reduce seek failed")));	/* check-errors: allow */

		for (int off = 0; off < k;)
		{
			int			take = off < batch_limit ? Min(fanin, batch_limit - off) : 1;

			if (take == 1)
			{
				slices[next_k++] = slices[off];
			}
			else
			{
				SiftF2StageSlice merged;

				stage_merge_batch(st, merge_cx, slices + off, take, spill_handles, reduce_in, reduce_out, &merged, NULL);
				slices[next_k++] = merged;
			}
			off += take;
		}
		BufFileTell(reduce_out, &st->reduce_end_fileno[rslot], &st->reduce_end_offset[rslot]);
		reduce_in = reduce_out;
		k = next_k;
		pass++;
	}

	sift_f2_build_begin_range(bs, part_idx);
	stage_merge_batch(st, merge_cx, slices, k, spill_handles, reduce_in, NULL, NULL, bs);
	sift_f2_build_finish_range(bs);

	for (int w = 0; w < st->nparticipants; w++)
		if (spill_handles[w] != NULL)
			BufFileClose(spill_handles[w]);
	{
		Size		merge_freed = MemoryContextMemAllocated(merge_cx, true);

		MemoryContextSwitchTo(old);
		MemoryContextDelete(merge_cx);
		sift_mem_release_os(merge_freed);
	}
}

void
sift_f2_stage_merge_serial(SiftF2Stage *st, SiftF2Build *bs)
{
	for (int p = 0; p < st->nparts; p++)
		merge_partition(st, bs, p);
}

void
sift_f2_stage_merge_parallel(SiftF2Stage *st, SiftF2Build *bs, pg_atomic_uint32 *next_part)
{
	for (;;)
	{
		uint32		p = pg_atomic_fetch_add_u32(next_part, 1);

		if ((int) p >= st->nparts)
			break;
		merge_partition(st, bs, (int) p);
	}
}

void
sift_f2_stage_end(SiftF2Stage *st)
{
	Size		freed;

	if (st == NULL)
		return;
	if (st->spill_file != NULL)
	{
		BufFileClose(st->spill_file);
		st->spill_file = NULL;
	}
	for (int r = 0; r < 2; r++)
	{
		if (st->reduce_files[r] != NULL)
		{
			BufFileClose(st->reduce_files[r]);
			st->reduce_files[r] = NULL;
		}
	}
	freed = Max(st->pool_used, MemoryContextMemAllocated(st->cx, true));
	MemoryContextDelete(st->cx);
	sift_mem_release_os(freed);
}
