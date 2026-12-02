/*
 * col/f2/build/stage_merge.c - Phase 2 per-partition loser-tree merge, multi-pass reduce,
 * epoch-splitting streaming writers (time_slice), and abort extent cleanup.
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
#include "col/f2/compact/epoch.h"
#include "col/f2/part/format.h"
#include "core/f2/fsm/fsm.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/range.h"

#define STAGE_MERGE_FANIN_CAP	512
#define STAGE_EPOCH_OPEN_MIN	32
#define STAGE_EPOCH_OPEN_MAX	128

typedef struct BatchSpillHandle
{
	uint32		worker_id;
	uint16		bucket_id;
	BufFile    *file;
} BatchSpillHandle;

typedef struct StageEpochSlot
{
	int64		epoch_id;
	SiftPartStreamWriter *sw;
} StageEpochSlot;

typedef struct StageEpochSink
{
	SiftF2Build *bs;
	SiftF2Stage *st;
	int			part_idx;
	SiftCompactCut cut;
	uint64		est_rows;
	uint64		est_bytes;
	MemoryContext merge_cx;

	StageEpochSlot *open;
	int			nopen;
	int			open_max;
	int		   *ht;
	int			ht_mask;

	BufFile    *ovf_file;
	SiftRowBuf *ovf_rb;
	SiftF2StageDel *ovf_dels;
	int			ovf_ndels;
	int			ovf_dels_cap;
	SiftF2StageSlice ovf_slice;
	BufFile    *drain_file;

	SiftPartDesc *done;
	int			ndone;
	int			done_cap;

	SiftPendDelRec *ended;
	int			nended;
	int			ended_cap;
} StageEpochSink;

static void
free_consumed_slice(SiftF2Stage *st, const SiftF2StageSlice *s)
{
	if (s->in_spill)
		return;
	if (st->parallel && s->dp != InvalidDsaPointer)
	{
		dsa_free(st->dsa, s->dp);
		sift_stage_pool_used_add(st, -(int64) s->comp_len);
	}
	else if (!st->parallel && s->local_ptr != NULL)
	{
		pfree(s->local_ptr);
		sift_stage_pool_used_add(st, -(int64) s->comp_len);
	}
}

static void
open_batch_cursors(SiftF2Stage *st, MemoryContext batch_cx, SiftF2StageSlice *batch, int k,
				   const bool *is_group_parent, BufFile *reduce_out, uint32 io_cap,
				   StringInfo shared_comp, StageSliceCursor **cursors,
				   BatchSpillHandle *handles, int *nhandles_out)
{
	const SiftPartSpec *spec = &st->f->spec;
	int			nhandles = 0;
	int			own_fd_budget = (int) Min((Size) 128, Max((Size) 16, st->budget / (32 * 1024)));
	int			own_fds = 0;

	for (int i = 0; i < k; i++)
	{
		SiftF2StageSlice *s = &batch[i];
		const void *mem_base = NULL;
		BufFile    *sf = NULL;
		bool		owns_file = false;

		if (s->in_spill)
		{
			if (s->worker_id == UINT32_MAX)
				sf = st->reduce_files[s->bucket_id];
			else if (st->parallel)
			{
				char		name[32];

				sift_stage_spill_bucket_name(name, sizeof(name), (int) s->bucket_id, (int) s->worker_id);
				if (own_fds < own_fd_budget)
				{
					/* Dedicated read-only handle avoids BufFileSeek thrashing across concurrent cursors */
					sf = BufFileOpenFileSet(&st->fileset->fs, name, O_RDONLY, false);
					owns_file = true;
					own_fds++;
				}
				else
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
						sf = BufFileOpenFileSet(&st->fileset->fs, name, O_RDONLY, false);
						handles[nhandles++] = (BatchSpillHandle) {
							.worker_id = s->worker_id,.bucket_id = s->bucket_id,.file = sf
						};
					}
				}
			}
			else
				sf = st->spill_buckets[s->bucket_id];
		}
		else
			mem_base = st->parallel ? dsa_get_address(st->dsa, s->dp) : s->local_ptr;

		if (reduce_out != NULL && sf != NULL)
			SIFT_INVARIANT(sf != reduce_out, "sift: staged reduce input aliases output");
		cursors[i] = sift_f2_stage_cursor_open(batch_cx, s, spec, is_group_parent, io_cap, mem_base, sf, owns_file, shared_comp);
	}
	*nhandles_out = nhandles;
}

static int64
cursor_epoch_id(const SiftCompactCut *cut, const SiftPartSpec *spec, const StageSliceCursor *cur)
{
	int			tc = spec->time_cols[cut->slot] - 1;
	const StageColView *cv;

	if (tc < 0)
		return SIFT_EPOCH_NULL;
	cv = &cur->cols[tc];
	if (cv->all_null || (cv->isnull != NULL && cv->isnull[cur->row]))
		return SIFT_EPOCH_NULL;
	return sift_epoch_of(cut, cv->i[cur->row]);
}

static void
epoch_sink_finish_slot(StageEpochSink *es, int idx)
{
	SiftPartStreamWriter *sw = es->open[idx].sw;
	const SiftPendDelRec *ended = NULL;
	int			nended = 0;
	SiftPartDesc desc;
	MemoryContext old;

	if (sw == NULL)
		return;
	desc = sift_part_stream_finish(sw, &ended, &nended);
	old = MemoryContextSwitchTo(es->merge_cx);
	if (es->ndone == es->done_cap)
	{
		es->done_cap = Max(8, es->done_cap * 2);
		es->done = es->done ? repalloc(es->done, (Size) es->done_cap * sizeof(SiftPartDesc))
			: palloc((Size) es->done_cap * sizeof(SiftPartDesc));
	}
	es->done[es->ndone++] = desc;
	if (nended > 0)
	{
		if (es->nended + nended > es->ended_cap)
		{
			es->ended_cap = Max(32, Max(es->ended_cap * 2, es->nended + nended));
			es->ended = es->ended ? repalloc(es->ended, (Size) es->ended_cap * sizeof(SiftPendDelRec))
				: palloc((Size) es->ended_cap * sizeof(SiftPendDelRec));
		}
		memcpy(es->ended + es->nended, ended, (Size) nended * sizeof(SiftPendDelRec));
		es->nended += nended;
	}
	MemoryContextSwitchTo(old);
	sift_part_stream_free(sw);
	es->open[idx].sw = NULL;
}

static void
epoch_sink_ht_rebuild(StageEpochSink *es)
{
	memset(es->ht, 0xFF, (Size) (es->ht_mask + 1) * sizeof(int));
	for (int i = 0; i < es->nopen; i++)
	{
		int			at;

		if (es->open[i].sw == NULL)
			continue;
		at = (int) (sift_fmix64((uint64) es->open[i].epoch_id) & (uint64) es->ht_mask);
		while (es->ht[at] >= 0)
			at = (at + 1) & es->ht_mask;
		es->ht[at] = i;
	}
}

static void
epoch_sink_init(StageEpochSink *es, SiftF2Build *bs, SiftF2Stage *st, int part_idx,
				SiftCompactCut cut, uint64 est_rows, uint64 est_bytes, MemoryContext merge_cx)
{
	MemoryContext old = MemoryContextSwitchTo(merge_cx);
	int			open_max = (int) Min((Size) STAGE_EPOCH_OPEN_MAX,
									 Max((Size) STAGE_EPOCH_OPEN_MIN, st->budget / (512 * 1024)));
	int			ht_cap = 64;

	while (ht_cap < open_max * 2)
		ht_cap <<= 1;
	*es = (StageEpochSink) {
		.bs = bs,.st = st,.part_idx = part_idx,.cut = cut,
		.est_rows = est_rows,.est_bytes = est_bytes,.merge_cx = merge_cx,
		.open = palloc0((Size) open_max * sizeof(StageEpochSlot)),
		.open_max = open_max,
		.ht = palloc((Size) ht_cap * sizeof(int)),
		.ht_mask = ht_cap - 1
	};
	memset(es->ht, 0xFF, (Size) ht_cap * sizeof(int));
	MemoryContextSwitchTo(old);
}

static SiftPartStreamWriter *
epoch_sink_writer(StageEpochSink *es, int64 ep, bool allow_evict)
{
	int			at = (int) (sift_fmix64((uint64) ep) & (uint64) es->ht_mask);
	int			slot = -1;
	uint64		part_rows;
	uint64		part_bytes;
	bool		evicted = false;

	while (es->ht[at] >= 0)
	{
		int			idx = es->ht[at];

		if (es->open[idx].epoch_id == ep && es->open[idx].sw != NULL)
			return es->open[idx].sw;
		at = (at + 1) & es->ht_mask;
	}

	if (es->nopen < es->open_max)
		slot = es->nopen++;
	else if (!allow_evict)
		return NULL;
	else
	{
		uint64		best_bytes = 0;

		slot = 0;
		for (int i = 0; i < es->nopen; i++)
		{
			uint64		b = sift_part_stream_bytes(es->open[i].sw);

			if (b >= best_bytes)
			{
				best_bytes = b;
				slot = i;
			}
		}
		epoch_sink_finish_slot(es, slot);
		evicted = true;
	}
	part_rows = Max(es->est_rows / 4, UINT64CONST(1));
	part_bytes = Max(es->est_bytes / 4, UINT64CONST(1));
	es->open[slot].epoch_id = ep;
	{
		MemoryContext old = MemoryContextSwitchTo(es->merge_cx);

		es->open[slot].sw = sift_part_stream_begin(es->bs, es->part_idx, es->st->shared_codecs, part_rows, part_bytes);
		MemoryContextSwitchTo(old);
	}
	sift_part_stream_set_flags(es->open[slot].sw, sift_epoch_part_flag(&es->cut, ep));
	if (evicted)
		epoch_sink_ht_rebuild(es);
	else
		es->ht[at] = slot;
	return es->open[slot].sw;
}

static void
epoch_sink_flush_ovf(StageEpochSink *es)
{
	Size		freed;
	Size		chunk_written;

	if (es->ovf_rb == NULL || es->ovf_rb->n == 0)
		return;
	freed = es->ovf_rb->mem_bytes;
	chunk_written = sift_f2_stage_stream_chunk(es->ovf_rb, es->ovf_dels, es->ovf_ndels, es->ovf_file);
	sift_stage_stats_add_spill(es->st, chunk_written, 0, 0);
	sift_build_rowbuf_reset(es->ovf_rb);
	if (freed > es->ovf_rb->mem_bytes)
		sift_mem_release_os(freed - es->ovf_rb->mem_bytes);
	es->ovf_ndels = 0;
}

static void
epoch_sink_push_row(StageEpochSink *es, StageSliceCursor *top)
{
	int64		ep = cursor_epoch_id(&es->cut, &es->st->f->spec, top);
	SiftPartStreamWriter *ew = epoch_sink_writer(es, ep, temp_file_limit == 0);
	SiftF2StageDel del;
	bool		has_del = false;

	if (ew != NULL)
	{
		sift_part_stream_push_cursor_row(ew, top);
		return;
	}
	/* Spill overflow epochs (> open_max) in key_order to avoid thrashing tiny parts */
	if (es->ovf_file == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(es->merge_cx);
		Size		hdr_written;

		es->ovf_file = BufFileCreateTemp(false);
		sift_stage_stats_add_spill(es->st, 0, 1, 0);
		es->ovf_slice = (SiftF2StageSlice) {.part_idx = (uint32) es->part_idx,.in_spill = true};
		hdr_written = sift_f2_stage_stream_begin(es->ovf_file, &es->ovf_slice.fileno, &es->ovf_slice.offset);
		sift_stage_stats_add_spill(es->st, hdr_written, 0, 0);
		if (es->ovf_rb == NULL)
			/* check-memory: allow bounded by SIFT_STAGE_CHUNK_TARGET_RAW */
			es->ovf_rb = sift_rowbuf_new(&es->st->f->spec);
		MemoryContextSwitchTo(old);
	}
	sift_f2_stage_cursor_emit(top, es->ovf_rb, &del, &has_del);
	if (has_del)
	{
		if (es->ovf_ndels == es->ovf_dels_cap)
		{
			MemoryContext old = MemoryContextSwitchTo(es->merge_cx);

			es->ovf_dels_cap = Max(32, es->ovf_dels_cap * 2);
			es->ovf_dels = es->ovf_dels ? repalloc(es->ovf_dels, (Size) es->ovf_dels_cap * sizeof(SiftF2StageDel))
				: palloc((Size) es->ovf_dels_cap * sizeof(SiftF2StageDel));
			MemoryContextSwitchTo(old);
		}
		es->ovf_dels[es->ovf_ndels++] = del;
	}
	if (es->ovf_rb->n >= SIFT_STAGE_CHUNK_ROWS ||
		sift_stage_rowbuf_used(es->ovf_rb) >= SIFT_STAGE_CHUNK_TARGET_RAW ||
		sift_rowbuf_at_cap(es->ovf_rb, 0))
		epoch_sink_flush_ovf(es);
}

static void
epoch_sink_finish_all(StageEpochSink *es, const bool *is_group_parent)
{
	StringInfoData shared_comp;

	initStringInfo(&shared_comp);
	for (;;)
	{
		BufFile    *drain_file = NULL;
		SiftF2StageSlice drain_slice = {0};

		if (es->ovf_file != NULL)
		{
			Size		end_written;

			epoch_sink_flush_ovf(es);
			end_written = sift_f2_stage_stream_end(es->ovf_file);
			sift_stage_stats_add_spill(es->st, end_written, 0, 1);
			drain_file = es->ovf_file;
			drain_slice = es->ovf_slice;
			es->ovf_file = NULL;
		}
		for (int i = 0; i < es->nopen; i++)
			epoch_sink_finish_slot(es, i);
		es->nopen = 0;
		memset(es->ht, 0xFF, (Size) (es->ht_mask + 1) * sizeof(int));
		if (drain_file == NULL)
			break;
		es->drain_file = drain_file;
		{
			StageSliceCursor *cur = sift_f2_stage_cursor_open(es->merge_cx, &drain_slice, &es->st->f->spec,
															  is_group_parent, SIFT_STAGE_CURSOR_READAHEAD,
															  NULL, drain_file, false, &shared_comp);

			while (!cur->done)
			{
				CHECK_FOR_INTERRUPTS();
				epoch_sink_push_row(es, cur);
				(void) sift_f2_stage_cursor_advance(cur);
			}
			sift_f2_stage_cursor_close(cur);
		}
		BufFileClose(drain_file);
		es->drain_file = NULL;
	}
	if (es->ovf_rb != NULL)
	{
		Size		freed = es->ovf_rb->mem_bytes;

		sift_rowbuf_free(es->ovf_rb);
		es->ovf_rb = NULL;
		sift_mem_release_os(freed);
	}
	if (shared_comp.data != NULL)
		pfree(shared_comp.data);
}

static void
release_finished_parts(Relation rel, uint64 part_id, const SiftPartDesc *parts, int nparts)
{
	for (int i = 0; i < nparts; i++)
	{
		MemoryContext volatile old = CurrentMemoryContext;

		if (parts[i].header_blk == InvalidBlockNumber)
			continue;
		PG_TRY();
		{
			int			nb = 0;
			SiftPart   *part = sift_part_open(rel, parts[i].header_blk, parts[i].part_gen, (uint32) part_id);
			SiftExtent *blocks = sift_part_blocks(part, &nb);

			if (nb > 0)
				sift_fsm_release(rel, blocks, nb, InvalidFullTransactionId);
			pfree(blocks);
		}
		PG_CATCH();
		{
			MemoryContextSwitchTo(old);
			FlushErrorState();
		}
		PG_END_TRY();
	}
}

static void
epoch_sink_abort(StageEpochSink *es)
{
	if (es->open != NULL)
		for (int i = 0; i < es->nopen; i++)
			if (es->open[i].sw != NULL)
			{
				sift_part_stream_abort(es->open[i].sw);
				sift_part_stream_free(es->open[i].sw);
				es->open[i].sw = NULL;
			}
	es->nopen = 0;
	if (es->ovf_file != NULL)
	{
		BufFileClose(es->ovf_file);
		es->ovf_file = NULL;
	}
	if (es->drain_file != NULL)
	{
		BufFileClose(es->drain_file);
		es->drain_file = NULL;
	}
	if (es->ovf_rb != NULL)
	{
		sift_rowbuf_free(es->ovf_rb);
		es->ovf_rb = NULL;
	}
	if (es->ndone > 0)
	{
		release_finished_parts(sift_f2_build_index(es->bs), sift_f2_build_part_id(es->bs, es->part_idx), es->done, es->ndone);
		es->ndone = 0;
	}
}

static void
stage_merge_batch(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *batch, int k,
				  const bool *is_group_parent, int reduce_out_slot, BufFile *reduce_out,
				  SiftF2StageSlice *reduced_out, SiftPartStreamWriter *sw, StageEpochSink *es)
{
	MemoryContext batch_cx = sift_mem_allocset_create(merge_cx, "sift f2 stage batch");
	MemoryContext old_cx = MemoryContextSwitchTo(batch_cx);
	const SiftPartSpec *spec = &st->f->spec;
	StageSliceCursor **cursors = palloc0((Size) k * sizeof(StageSliceCursor *));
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
	if (sw == NULL && es == NULL)
	{
		Size		hdr_written pg_attribute_unused() = sift_f2_stage_stream_begin(reduce_out, &reduced_out->fileno, &reduced_out->offset);

		sift_stage_stats_add_spill(st, hdr_written, 0, 0);
		/* check-memory: allow bounded by SIFT_STAGE_CHUNK_TARGET_RAW */
		dst_rb = sift_rowbuf_new(spec);
	}

	open_batch_cursors(st, batch_cx, batch, k, is_group_parent, reduce_out, io_cap, &shared_comp, cursors, handles, &nhandles);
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
		if (es != NULL)
			epoch_sink_push_row(es, top);
		else if (sw != NULL)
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
			if (dst_rb->n >= SIFT_STAGE_CHUNK_ROWS || sift_stage_rowbuf_used(dst_rb) >= reduce_target || sift_rowbuf_at_cap(dst_rb, 0))
			{
				Size		freed = dst_rb->mem_bytes;
				Size		chunk_written pg_attribute_unused() = sift_f2_stage_stream_chunk(dst_rb, dels, ndels, reduce_out);

				sift_stage_stats_add_spill(st, chunk_written, 0, 0);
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

	if (sw == NULL && es == NULL)
	{
		Size		freed = dst_rb->mem_bytes;
		Size		chunk_written pg_attribute_unused() = sift_f2_stage_stream_chunk(dst_rb, dels, ndels, reduce_out);
		Size		end_written pg_attribute_unused() = sift_f2_stage_stream_end(reduce_out);

		sift_stage_stats_add_spill(st, chunk_written + end_written, 0, 1);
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
			const uint32 *part_off;
			uint32		lo,
						hi,
						add;

			if (slot->nslices == 0)
				continue;
			ws = dsa_get_address(st->dsa, slot->slices_dp);
			part_off = (const uint32 *) (ws + slot->nslices);
			lo = part_off[part_idx];
			hi = part_off[part_idx + 1];
			add = hi - lo;
			if (add == 0)
				continue;
			if (n + (int) add > cap)
			{
				Size		bytes = sift_alloc_grow((Size) cap * sizeof(SiftF2StageSlice),
													(Size) (n + (int) add) * sizeof(SiftF2StageSlice),
													"staged partition slices");

				cap = (int) (bytes / sizeof(SiftF2StageSlice));
				arr = repalloc(arr, (Size) cap * sizeof(SiftF2StageSlice));
			}
			for (uint32 i = lo; i < hi; i++)
			{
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
	MemoryContext volatile old = MemoryContextSwitchTo(merge_cx);
	SiftF2StageSlice *slices = NULL;
	uint64		total_rows = 0;
	uint64		est_bytes = 0;
	int			k = collect_part_slices(st, part_idx, &slices, &total_rows, &est_bytes);
	int			fanin;
	bool	   *is_group_parent;
	int			pass = 0;
	bool		any_spilled = false;
	SiftCompactCut cut = sift_f2_rel_cut(st->f);
	bool		split_epochs = cut.epoch_kind != SIFT_EPOCH_NONE && sift_epoch_cut_splits(&cut, &st->f->spec);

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
		? (int) Min((Size) STAGE_MERGE_FANIN_CAP, Max((Size) 16, st->budget / (24 * 1024)))
		: (int) Min((Size) STAGE_MERGE_FANIN_CAP, Max((Size) SIFT_STAGE_FANIN_CAP, st->budget / (24 * 1024)));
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
			sift_stage_stats_add_spill(st, 0, 1, 0);
		}
		reduce_out = st->reduce_files[rslot];
		SIFT_STAGE_COUNT(reduce_passes);
		SIFT_STAGE_COUNT(buf_file_seeks);
		if (BufFileSeek(reduce_out, st->reduce_end_fileno[rslot], st->reduce_end_offset[rslot], SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: staged build reduce seek failed")));	/* check-errors: allow */

		for (int off = 0; off < k;)
		{
			int			take = off < batch_limit ? Min(fanin, batch_limit - off) : 1;
			/*
			 * Never carry a reduce-slot slice across a pass when another reduce pass will follow:
			 * pass+1 writes to the opposite slot (the slot this carried slice still lives in), which
			 * would alias input and output cursors on the same BufFile.
			 */
			bool		force_copy = take == 1 && slices[off].in_spill &&
				slices[off].worker_id == UINT32_MAX &&
				slices[off].bucket_id != (uint16) rslot &&
				(next_k + (k - off)) > fanin;

			if (take == 1 && !force_copy)
				slices[next_k++] = slices[off];
			else
			{
				SiftF2StageSlice merged;

				stage_merge_batch(st, merge_cx, slices + off, take, is_group_parent, rslot, reduce_out, &merged, NULL, NULL);
				slices[next_k++] = merged;
			}
			off += take;
		}
		BufFileTell(reduce_out, &st->reduce_end_fileno[rslot], &st->reduce_end_offset[rslot]);
		k = next_k;
		pass++;
	}

	if (split_epochs)
	{
		StageEpochSink es = {0};
		bool volatile recorded = false;

		epoch_sink_init(&es, bs, st, part_idx, cut, total_rows, est_bytes, merge_cx);
		PG_TRY();
		{
			stage_merge_batch(st, merge_cx, slices, k, is_group_parent, 0, NULL, NULL, NULL, &es);
			epoch_sink_finish_all(&es, is_group_parent);
			if (es.ndone > 0)
			{
				sift_f2_build_record_parts(bs, part_idx, es.done, es.ndone, es.ended, es.nended);
				recorded = true;
			}
		}
		PG_CATCH();
		{
			ErrorData  *edata;

			MemoryContextSwitchTo(old);
			edata = CopyErrorData();
			FlushErrorState();
			if (!recorded)
				epoch_sink_abort(&es);
			MemoryContextDelete(merge_cx);
			ReThrowError(edata);
		}
		PG_END_TRY();
	}
	else
	{
		SiftPartStreamWriter *volatile sw = NULL;

		PG_TRY();
		{
			SiftPartDesc desc;
			const SiftPendDelRec *ended = NULL;
			int			nended = 0;

			sw = sift_part_stream_begin(bs, part_idx, st->shared_codecs, total_rows, est_bytes);
			stage_merge_batch(st, merge_cx, slices, k, is_group_parent, 0, NULL, NULL, sw, NULL);
			desc = sift_part_stream_finish(sw, &ended, &nended);
			sift_f2_build_record_parts(bs, part_idx, &desc, 1, ended, nended);
			sift_part_stream_free(sw);
			sw = NULL;
		}
		PG_CATCH();
		{
			ErrorData  *edata;

			MemoryContextSwitchTo(old);
			edata = CopyErrorData();
			FlushErrorState();
			if (sw != NULL)
			{
				sift_part_stream_abort(sw);
				sift_part_stream_free(sw);
				sw = NULL;
			}
			MemoryContextDelete(merge_cx);
			ReThrowError(edata);
		}
		PG_END_TRY();
	}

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
