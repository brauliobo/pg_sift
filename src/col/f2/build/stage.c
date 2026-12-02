/*
 * col/f2/build/stage.c - partitioned LZ4 slice staging (spill-only-on-overflow or direct-spill)
 * and per-partition cache-resident loser-tree merge for Format 2 builds.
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
#include "col/f2/build/stream_write.h"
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
	bool		direct_spill;
	bool		keys_cover_order;
	int			worker_id;
	int			nparticipants;
	dsa_area   *dsa;
	SharedFileSet *fileset;
	SiftF2StageWorkerSlot *slots;
	MemoryContext cx;
	MemoryContext pool_cx;

	/* Per-partition (or per-bucket if nparts > 64) spill files */
	int			nbuckets;
	BufFile   **spill_buckets;
	BufFile    *reduce_files[2];
	int			reduce_end_fileno[2];
	int64		reduce_end_offset[2];

	/* Reusable Phase 1 sort/flush scratch (eliminates per-flush allocations & permute) */
	int		   *perm;
	int			perm_cap;
	StringInfoData slice_buf;
	SiftF2StageDel *dels_tmp;
	int			dels_cap;

	StageLocalSlice *local;
	int			nlocal;
	int			caplocal;
	int		   *part_head;
	Size	   *in_ram_bytes;

	SiftP1WorkerSummary *p1;
	SiftBuildSharedCodecs *shared_codecs;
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
sift_f2_stage_work_cap_mode(Size budget, bool direct_spill)
{
	if (direct_spill)
		return Max((Size) 128 * 1024, Min((Size) 512 << 20, budget * 3 / 4));
	return Min(Max((Size) 128 * 1024, Min((Size) 512 << 20, budget / 4)),
			   Max((Size) 128 * 1024, budget / 2));
}

Size
sift_f2_stage_work_cap(Size budget)
{
	return sift_f2_stage_work_cap_mode(budget, false);
}

Size
sift_f2_stage_pool_cap(Size budget)
{
	Size		work = sift_f2_stage_work_cap(budget);

	return budget > work ? budget - work : budget / 2;
}

/* Every slice goes to a temp file when the pool would hold little of them, but only when temp_file_limit takes all of them: the range planner counted only the overflow */
bool
sift_f2_stage_direct_spill(double est_comp_bytes, Size pool_cap)
{
	return est_comp_bytes > (double) pool_cap * 0.8 && (temp_file_limit < 0 || est_comp_bytes * 1.25 <= (double) temp_file_limit * 1024.0);
}

SiftF2Stage *
sift_f2_stage_begin(const SiftF2Rel *f, const SiftF2BuildRange *splits, int nparts,
					Size budget, bool parallel, bool direct_spill, Size est_worker_stage_bytes,
					int worker_id, int nparticipants,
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
	st->direct_spill = direct_spill;
	st->work_cap = sift_f2_stage_work_cap_mode(budget, direct_spill);
	st->pool_cap = direct_spill ? 0 : sift_f2_stage_pool_cap(budget);
	st->shared_pool_used = shared_pool_used;
	if (!direct_spill && parallel && nparticipants > 1)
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
	sift_f2_stage_stats_cur = stats;
#endif
	st->cx = cx;
	if (!parallel && !direct_spill)
		st->pool_cx = sift_mem_allocset_create(cx, "sift f2 stage pool");
	st->nbuckets = est_worker_stage_bytes >= ((Size) 8 << 20)
		? Min(nparts, Min(SIFT_STAGE_DIRECT_BUCKETS, Max(1, (int) (est_worker_stage_bytes / ((Size) 4 << 20)))))
		: 1;
	st->spill_buckets = palloc0((Size) Max(st->nbuckets, 1) * sizeof(BufFile *));
	st->caplocal = Max(32, nparts * 2);
	st->local = palloc((Size) st->caplocal * sizeof(StageLocalSlice));
	st->part_head = palloc((Size) nparts * sizeof(int));
	for (int p = 0; p < nparts; p++)
		st->part_head[p] = -1;
	st->in_ram_bytes = palloc0((Size) nparts * sizeof(Size));
	initStringInfo(&st->slice_buf);
	st->p1 = sift_p1_summary_begin(f, budget, (uint64) worker_id + 1);
	MemoryContextSwitchTo(old);
	return st;
}

static inline uint64
stage_rowbuf_used(const SiftRowBuf *rb)
{
	uint64		slot_alloc = (uint64) rb->max * rb->row_slot_bytes;
	uint64		var_bytes = rb->mem_bytes > slot_alloc ? rb->mem_bytes - slot_alloc : 0;

	return (uint64) rb->n * rb->row_slot_bytes + var_bytes;
}

bool
sift_f2_stage_work_full(const SiftF2Stage *st, const SiftRowBuf *rb)
{
	return stage_rowbuf_used(rb) >= st->work_cap || sift_rowbuf_at_cap(rb, 0);
}

static void
spill_bucket_name(char *buf, Size len, int bucket_id, int worker_id)
{
	snprintf(buf, len, "f2_b%02d_w%02d", bucket_id, worker_id);
}

static BufFile *
ensure_spill_bucket(SiftF2Stage *st, int bucket_id)
{
	if (st->spill_buckets[bucket_id] == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(st->cx);

		if (st->parallel)
		{
			char		name[32];

			spill_bucket_name(name, sizeof(name), bucket_id, st->worker_id);
			st->spill_buckets[bucket_id] = BufFileCreateFileSet(&st->fileset->fs, name);
		}
		else
			st->spill_buckets[bucket_id] = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
		stats_add_spill(st, 0, 1, 0);
	}
	return st->spill_buckets[bucket_id];
}

static void
write_to_spill(SiftF2Stage *st, SiftF2StageSlice *s, const void *data, uint32 len)
{
	int			b = (int) (s->part_idx % (uint32) st->nbuckets);
	BufFile    *f = ensure_spill_bucket(st, b);

	s->bucket_id = (uint16) b;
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
	SIFT_STAGE_COUNT(evictions);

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

	if (st->direct_spill)
		write_to_spill(st, &s, data, comp_len);
	else
	{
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

void
sift_f2_stage_flush_work(SiftF2Stage *st, SiftRowBuf *rb, const SiftPendDelRec *ended, int nended)
{
	MemoryContext old = MemoryContextSwitchTo(st->cx);
	StageDelHash dh = {0};
	int			cur_lo = 0;

	if (rb->n == 0)
	{
		MemoryContextSwitchTo(old);
		return;
	}
	if (st->p1 != NULL)
		sift_p1_summary_observe_rowbuf(st->p1, rb);
	if (rb->n > st->perm_cap)
	{
		MemoryContext old_p = MemoryContextSwitchTo(st->cx);

		st->perm_cap = Max(rb->n, st->perm_cap * 2);
		/* check-memory: allow bounded by working SiftRowBuf cap */
		st->perm = st->perm ? repalloc_huge(st->perm, (Size) st->perm_cap * sizeof(int)) : MemoryContextAllocHuge(st->cx, (Size) st->perm_cap * sizeof(int));
		MemoryContextSwitchTo(old_p);
	}
	sift_stage_sort_perm(rb, &st->f->spec, st->perm);
	if (nended > 0)
		dh = sift_stage_del_hash_build(ended, nended);

	for (int p = 0; p < st->nparts && cur_lo < rb->n; p++)
	{
		int			hi = (p + 1 < st->nparts) ? sift_stage_find_split_perm(rb, st->perm, cur_lo, rb->n, st->splits[p + 1].lo) : rb->n;
		int			ndels = 0;

		CHECK_FOR_INTERRUPTS();
		if (hi <= cur_lo)
			continue;
		if (nended > 0)
		{
			for (int k = cur_lo; k < hi; k++)
			{
				const SiftPendDelRec *d = sift_stage_del_hash_find(&dh, rb->tid[st->perm[k]]);

				if (d == NULL)
					continue;
				if (ndels == st->dels_cap)
				{
					st->dels_cap = Max(32, st->dels_cap * 2);
					st->dels_tmp = st->dels_tmp ? repalloc(st->dels_tmp, (Size) st->dels_cap * sizeof(SiftF2StageDel))
						: palloc((Size) st->dels_cap * sizeof(SiftF2StageDel));
				}
				st->dels_tmp[ndels++] = (SiftF2StageDel) {.row_idx = (uint32) (k - cur_lo),.xmax = d->xmax,.cmax = d->cmax};
			}
		}
		sift_f2_stage_encode_slice_perm(rb, st->perm, cur_lo, hi, &st->f->spec, st->dels_tmp, ndels, &st->slice_buf);
		store_slice(st, p, (uint32) (hi - cur_lo), (uint32) ndels, (uint32) st->slice_buf.len, st->slice_buf.data, (uint32) st->slice_buf.len);
		cur_lo = hi;
	}
	if (dh.slots != NULL)
		pfree(dh.slots);
	MemoryContextSwitchTo(old);
}

void
sift_f2_stage_scan_done(SiftF2Stage *st)
{
	if (st->perm != NULL)
	{
		pfree(st->perm);
		st->perm = NULL;
		st->perm_cap = 0;
	}
	if (st->slice_buf.data != NULL)
	{
		pfree(st->slice_buf.data);
		st->slice_buf = (StringInfoData) {0};
	}
	if (st->dels_tmp != NULL)
	{
		pfree(st->dels_tmp);
		st->dels_tmp = NULL;
		st->dels_cap = 0;
	}
	if (!st->parallel)
		return;
	st->slots[st->worker_id].nslices = (uint32) st->nlocal;
	st->slots[st->worker_id].nbuckets = (uint16) st->nbuckets;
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

	if (st->p1 != NULL && st->worker_id != 0)
	{
		Size		p1_len = 0;
		void	   *p1_blob = sift_p1_summary_serialize(st->p1, &p1_len);
		dsa_pointer dp = dsa_allocate(st->dsa, p1_len);

		memcpy(dsa_get_address(st->dsa, dp), p1_blob, p1_len);
		pfree(p1_blob);
		st->slots[st->worker_id].p1_dp = dp;
		st->slots[st->worker_id].p1_len = p1_len;
		sift_p1_summary_free(st->p1);
		st->p1 = NULL;
	}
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
	for (int b = 0; b < st->nbuckets; b++)
	{
		if (st->spill_buckets[b] != NULL)
		{
			BufFileExportFileSet(st->spill_buckets[b]);
			BufFileClose(st->spill_buckets[b]);
			st->spill_buckets[b] = NULL;
			st->slots[st->worker_id].spilled = true;
		}
	}
}

void
sift_f2_stage_set_shared_codecs(SiftF2Stage *st, SiftBuildSharedCodecs *sc)
{
	if (st->p1 != NULL)
	{
		sift_p1_summary_free(st->p1);
		st->p1 = NULL;
	}
	st->shared_codecs = sc;
}

dsa_area *
sift_f2_stage_dsa(const SiftF2Stage *st)
{
	return st->dsa;
}

SiftP1WorkerSummary *
sift_f2_stage_p1_summary(const SiftF2Stage *st)
{
	return st->p1;
}

/* ---- Phase 2: per-partition cache-resident loser-tree merge ---- */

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

typedef struct BatchSpillHandle
{
	uint32		worker_id;
	uint16		bucket_id;
	BufFile    *file;
} BatchSpillHandle;

static void
stage_merge_batch(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *batch, int k,
				  const bool *is_group_parent, int reduce_out_slot, BufFile *reduce_out,
				  SiftF2StageSlice *reduced_out, SiftPartStreamWriter *sw)
{
	MemoryContext batch_cx = sift_mem_allocset_create(merge_cx, "sift f2 stage batch");
	MemoryContext old_cx = MemoryContextSwitchTo(batch_cx);
	const SiftPartSpec *spec = &st->f->spec;
	StageSliceCursor **cursors = palloc((Size) k * sizeof(StageSliceCursor *));
	BatchSpillHandle *handles = palloc0((Size) Max(k, 1) * sizeof(BatchSpillHandle));
	int			nhandles = 0;
	StringInfoData shared_comp;
	SiftLoserTree *lt;
	SiftRowBuf *dst_rb = NULL;
	SiftF2StageDel *dels = NULL;
	int			ndels = 0;
	int			dels_cap = 0;
	uint32		io_cap = (uint32) Min((Size) SIFT_STAGE_CURSOR_READAHEAD,
									  Max((Size) 4096, st->budget / (8 * (Size) Max(k, 1))));
	Size		reduce_target = Min((Size) SIFT_STAGE_CHUNK_TARGET_RAW, Max((Size) 16384, st->budget / 12));
	Size		batch_freed;

	initStringInfo(&shared_comp);
	if (sw == NULL)
	{
		Size		hdr_written pg_attribute_unused() = sift_f2_stage_stream_begin(reduce_out, &reduced_out->fileno, &reduced_out->offset);

		stats_add_spill(st, hdr_written, 0, 0);
		/* check-memory: allow bounded by SIFT_STAGE_CHUNK_TARGET_RAW */
		dst_rb = sift_rowbuf_new(spec);
	}

	for (int i = 0; i < k; i++)
	{
		SiftF2StageSlice *s = &batch[i];
		const void *mem_base = NULL;
		BufFile    *sf = NULL;

		if (s->in_spill)
		{
			if (s->worker_id == UINT32_MAX)
				sf = st->reduce_files[s->bucket_id];
			else if (st->parallel)
			{
				for (int h = 0; h < nhandles; h++)
				{
					if (handles[h].worker_id == s->worker_id && handles[h].bucket_id == s->bucket_id)
					{
						sf = handles[h].file;
						break;
					}
				}
				if (sf == NULL)
				{
					char		name[32];

					spill_bucket_name(name, sizeof(name), (int) s->bucket_id, (int) s->worker_id);
					sf = BufFileOpenFileSet(&st->fileset->fs, name, O_RDONLY, false);
					handles[nhandles++] = (BatchSpillHandle) {
						.worker_id = s->worker_id,.bucket_id = s->bucket_id,.file = sf
					};
				}
			}
			else
				sf = st->spill_buckets[s->bucket_id];
		}
		else
			mem_base = st->parallel ? dsa_get_address(st->dsa, s->dp) : s->local_ptr;

		cursors[i] = sift_f2_stage_cursor_open(batch_cx, s, spec, is_group_parent, io_cap, mem_base, sf, false, &shared_comp);
	}
	lt = sift_loser_tree_create(batch_cx, cursors, k, st->keys_cover_order);

	for (;;)
	{
		StageSliceCursor *top = sift_loser_tree_winner(lt);
		SiftF2StageDel del;
		bool		has_del = false;
		int			exhausted = -1;

		if (top == NULL)
			break;
		CHECK_FOR_INTERRUPTS();
		if (sw != NULL)
			sift_part_stream_push_cursor_row(sw, top);
		else
		{
			sift_f2_stage_cursor_emit(top, dst_rb, &del, &has_del);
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
			if (dst_rb->n >= SIFT_STAGE_CHUNK_ROWS || stage_rowbuf_used(dst_rb) >= reduce_target || sift_rowbuf_at_cap(dst_rb, 0))
			{
				Size		freed = dst_rb->mem_bytes;
				Size		chunk_written pg_attribute_unused() = sift_f2_stage_stream_chunk(dst_rb, dels, ndels, reduce_out);

				stats_add_spill(st, chunk_written, 0, 0);
				sift_build_rowbuf_reset(dst_rb);
				if (freed > dst_rb->mem_bytes)
					sift_mem_release_os(freed - dst_rb->mem_bytes);
				ndels = 0;
			}
		}
		sift_loser_tree_advance(lt, &exhausted);
		if (exhausted >= 0)
		{
			const SiftF2StageSlice *done_slice = sift_f2_stage_cursor_slice(cursors[exhausted]);

			sift_f2_stage_cursor_close(cursors[exhausted]);
			cursors[exhausted] = NULL;
			free_consumed_slice(st, done_slice);
		}
	}

	if (sw == NULL)
	{
		Size		freed = dst_rb->mem_bytes;
		Size		chunk_written pg_attribute_unused() = sift_f2_stage_stream_chunk(dst_rb, dels, ndels, reduce_out);
		Size		end_written pg_attribute_unused() = sift_f2_stage_stream_end(reduce_out);

		stats_add_spill(st, chunk_written + end_written, 0, 1);
		*reduced_out = (SiftF2StageSlice) {
			.part_idx = batch[0].part_idx,
			.worker_id = UINT32_MAX,
			.bucket_id = (uint16) reduce_out_slot,
			.in_spill = true,
			.fileno = reduced_out->fileno,
			.offset = reduced_out->offset
		};
		sift_rowbuf_free(dst_rb);
		sift_mem_release_os(freed);
	}
	for (int h = 0; h < nhandles; h++)
		BufFileClose(handles[h].file);
	pfree(handles);
	if (shared_comp.data != NULL)
		pfree(shared_comp.data);
	pfree(cursors);
	if (dels != NULL)
		pfree(dels);
	/* check-complexity: allow mem-alloc-hot: called once at teardown of k-way merge batch, not per row */
	batch_freed = MemoryContextMemAllocated(batch_cx, true);
	MemoryContextSwitchTo(old_cx);
	MemoryContextDelete(batch_cx);
	sift_mem_release_os(batch_freed);
}

static int
collect_part_slices(const SiftF2Stage *st, int part_idx, SiftF2StageSlice **out, uint64 *total_rows_out, uint64 *est_bytes_out)
{
	int			cap = 16;
	int			n = 0;
	uint64		total_rows = 0;
	uint64		est_bytes = 0;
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
				total_rows += ws[i].nrows;
				est_bytes += ws[i].comp_len;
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
			total_rows += st->local[idx].s.nrows;
			est_bytes += st->local[idx].s.comp_len;
		}
	}
	*out = arr;
	*total_rows_out = total_rows;
	*est_bytes_out = est_bytes;
	return n;
}

static void
merge_partition(SiftF2Stage *st, SiftF2Build *bs, int part_idx)
{
	MemoryContext merge_cx = sift_mem_allocset_create(st->cx, "sift f2 stage merge");
	MemoryContext old = MemoryContextSwitchTo(merge_cx);
	SiftF2StageSlice *slices = NULL;
	uint64		total_rows = 0;
	uint64		est_bytes = 0;
	int			k = collect_part_slices(st, part_idx, &slices, &total_rows, &est_bytes);
	int			fanin;
	bool	   *is_group_parent;
	int			pass = 0;
	bool		any_spilled = false;
	SiftPartStreamWriter *sw;
	SiftPartDesc desc;
	const SiftPendDelRec *ended = NULL;
	int			nended = 0;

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
	fanin = any_spilled
		? (int) Min((Size) SIFT_STAGE_FANIN_CAP, Max((Size) 16, st->budget / (24 * 1024)))
		: SIFT_STAGE_FANIN_CAP;
	is_group_parent = sift_stage_group_parents(merge_cx, &st->f->spec);
	for (int r = 0; r < 2; r++)
	{
		st->reduce_end_fileno[r] = 0;
		st->reduce_end_offset[r] = 0;
	}
	if (!any_spilled && temp_file_limit == 0 && k > fanin)
		fanin = k;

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
		SIFT_STAGE_COUNT(reduce_passes);
		SIFT_STAGE_COUNT(buf_file_seeks);
		if (BufFileSeek(reduce_out, st->reduce_end_fileno[rslot], st->reduce_end_offset[rslot], SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: staged build reduce seek failed")));	/* check-errors: allow */

		for (int off = 0; off < k;)
		{
			int			take = off < batch_limit ? Min(fanin, batch_limit - off) : 1;

			if (take == 1)
				slices[next_k++] = slices[off];
			else
			{
				SiftF2StageSlice merged;

				stage_merge_batch(st, merge_cx, slices + off, take, is_group_parent, rslot, reduce_out, &merged, NULL);
				slices[next_k++] = merged;
			}
			off += take;
		}
		BufFileTell(reduce_out, &st->reduce_end_fileno[rslot], &st->reduce_end_offset[rslot]);
		k = next_k;
		pass++;
	}

	sw = sift_part_stream_begin(bs, part_idx, st->shared_codecs, total_rows, est_bytes);
	stage_merge_batch(st, merge_cx, slices, k, is_group_parent, 0, NULL, NULL, sw);
	desc = sift_part_stream_finish(sw, &ended, &nended);
	sift_f2_build_record_part(bs, part_idx, &desc, ended, nended);
	sift_part_stream_free(sw);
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
#ifdef SIFT_TESTING
	sift_f2_stage_stats_cur = NULL;
#endif
	if (st->spill_buckets != NULL)
	{
		for (int b = 0; b < st->nbuckets; b++)
		{
			if (st->spill_buckets[b] != NULL)
			{
				BufFileClose(st->spill_buckets[b]);
				st->spill_buckets[b] = NULL;
			}
		}
	}
	for (int r = 0; r < 2; r++)
	{
		if (st->reduce_files[r] != NULL)
		{
			BufFileClose(st->reduce_files[r]);
			st->reduce_files[r] = NULL;
		}
	}
	if (st->p1 != NULL)
	{
		sift_p1_summary_free(st->p1);
		st->p1 = NULL;
	}
	if (st->shared_codecs != NULL)
	{
		sift_shared_codecs_free(st->shared_codecs);
		st->shared_codecs = NULL;
	}
	freed = Max(st->pool_used, MemoryContextMemAllocated(st->cx, true));
	MemoryContextDelete(st->cx);
	sift_mem_release_os(freed);
}
