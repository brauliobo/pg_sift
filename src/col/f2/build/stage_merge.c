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
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "col/f2/build/stage_int.h"
#include "col/f2/build/stream_write.h"
#include "col/f2/compact/epoch.h"
#include "col/f2/part/format.h"
#include "core/f2/fsm/fsm.h"
#include "core/hash.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/range.h"
#include "core/tempfile.h"

#define STAGE_EPOCH_OPEN_MIN	2
#define STAGE_EPOCH_WRITER_MEM	(512 * 1024)
#define STAGE_EPOCH_OPEN_MAX	128
#define STAGE_EPOCH_OVF_FILES	8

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

/* The rows of the epochs that found no open writer, in key order: the file of an epoch is the pass that opens its writer (its first row's rank among them by open_max), the last file holding the rest */
typedef struct StageOvfFile
{
	BufFile    *file;
	SiftRowBuf *rb;
	SiftF2StageDel *dels;
	int			ndels;
	int			dels_cap;
	SiftF2StageSlice slice;
} StageOvfFile;

typedef struct StageOvfRank
{
	int64		epoch_id;
	int			file;
} StageOvfRank;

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

	StageOvfFile ovf[STAGE_EPOCH_OVF_FILES];
	HTAB	   *ovf_rank;
	int			novf_epochs;
	BufFile    *drain[STAGE_EPOCH_OVF_FILES];
	int			ndrain;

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
				   const bool *is_group_parent, BufFile *const *reduce, BufFile *reduce_out, uint32 io_cap,
				   StringInfo shared_comp, StageSliceCursor **cursors,
				   BatchSpillHandle *handles)
{
	const SiftPartSpec *spec = &st->f->spec;
	int			nhandles = 0;
	int			own_fd_budget = sift_f2_stage_own_fds(st->budget, k);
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
				sf = reduce[s->bucket_id];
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
		PG_TRY();
		{
			cursors[i] = sift_f2_stage_cursor_open(batch_cx, s, spec, is_group_parent, io_cap, mem_base, sf, owns_file, shared_comp);
		}
		PG_CATCH();
		{
			if (owns_file)
				BufFileClose(sf);
			PG_RE_THROW();
		}
		PG_END_TRY();
	}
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
									 Max((Size) STAGE_EPOCH_OPEN_MIN, st->budget / STAGE_EPOCH_WRITER_MEM));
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
epoch_sink_flush_ovf(StageEpochSink *es, StageOvfFile *f)
{
	Size		freed;
	Size		chunk_written;

	if (f->rb == NULL || f->rb->n == 0)
		return;
	freed = f->rb->mem_bytes;
	chunk_written = sift_f2_stage_stream_chunk(f->rb, f->dels, f->ndels, f->file);
	sift_stage_stats_add_spill(es->st, chunk_written, 0, 0);
	sift_build_rowbuf_reset(f->rb);
	if (freed > f->rb->mem_bytes)
		sift_mem_release_os(freed - f->rb->mem_bytes);
	f->ndels = 0;
}

/* The overflow file of epoch ep: the epochs get them in the order their first rows come, open_max to a file, so that each file but the last is drained by one pass of open writers */
static StageOvfFile *
epoch_sink_ovf_file(StageEpochSink *es, int64 ep)
{
	StageOvfRank *r;
	StageOvfFile *f;
	bool		found;

	if (es->ovf_rank == NULL)
	{
		HASHCTL		hc = {.keysize = sizeof(int64),.entrysize = sizeof(StageOvfRank),.hcxt = es->merge_cx};

		es->ovf_rank = hash_create("sift f2 stage overflow epochs", 256, &hc, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	r = hash_search(es->ovf_rank, &ep, HASH_ENTER, &found);
	if (!found)
		r->file = Min(es->novf_epochs++ / es->open_max, STAGE_EPOCH_OVF_FILES - 1);
	f = &es->ovf[r->file];
	if (f->file == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(es->merge_cx);
		Size		hdr_written;

		f->file = BufFileCreateTemp(false);
		sift_stage_stats_add_spill(es->st, 0, 1, 0);
		f->slice = (SiftF2StageSlice) {.part_idx = (uint32) es->part_idx,.in_spill = true};
		hdr_written = sift_f2_stage_stream_begin(f->file, &f->slice.fileno, &f->slice.offset);
		sift_stage_stats_add_spill(es->st, hdr_written, 0, 0);
		if (f->rb == NULL)
			/* check-memory: allow bounded by SIFT_STAGE_CHUNK_TARGET_RAW for each of STAGE_EPOCH_OVF_FILES */
			f->rb = sift_rowbuf_new(&es->st->f->spec);
		MemoryContextSwitchTo(old);
	}
	return f;
}

static void
epoch_sink_push_row(StageEpochSink *es, StageSliceCursor *top)
{
	int64		ep = cursor_epoch_id(&es->cut, &es->st->f->spec, top);
	SiftPartStreamWriter *ew = epoch_sink_writer(es, ep, temp_file_limit == 0);
	StageOvfFile *f;
	SiftF2StageDel del;
	bool		has_del = false;

	if (ew != NULL)
	{
		sift_part_stream_push_cursor_row(ew, top);
		return;
	}
	/* Spill overflow epochs (> open_max) in key_order to avoid thrashing tiny parts */
	f = epoch_sink_ovf_file(es, ep);
	sift_f2_stage_cursor_emit(top, f->rb, &del, &has_del);
	if (has_del)
	{
		if (f->ndels == f->dels_cap)
		{
			MemoryContext old = MemoryContextSwitchTo(es->merge_cx);

			f->dels_cap = Max(32, f->dels_cap * 2);
			f->dels = f->dels ? repalloc(f->dels, (Size) f->dels_cap * sizeof(SiftF2StageDel))
				: palloc((Size) f->dels_cap * sizeof(SiftF2StageDel));
			MemoryContextSwitchTo(old);
		}
		f->dels[f->ndels++] = del;
	}
	if (f->rb->n >= SIFT_STAGE_CHUNK_ROWS ||
		sift_stage_rowbuf_used(f->rb) >= SIFT_STAGE_CHUNK_TARGET_RAW ||
		sift_rowbuf_at_cap(f->rb, 0))
		epoch_sink_flush_ovf(es, f);
}

static void
epoch_sink_close_open(StageEpochSink *es)
{
	for (int i = 0; i < es->nopen; i++)
		epoch_sink_finish_slot(es, i);
	es->nopen = 0;
	memset(es->ht, 0xFF, (Size) (es->ht_mask + 1) * sizeof(int));
}

/* The overflow files become the files to drain, in the order of their passes: a file is opened only after the one before it, so they are a prefix of ovf. The next overflow ranks its epochs anew */
static void
epoch_sink_take_ovf(StageEpochSink *es, SiftF2StageSlice *drained)
{
	int			b;

	for (b = 0; b < STAGE_EPOCH_OVF_FILES && es->ovf[b].file != NULL; b++)
	{
		StageOvfFile *f = &es->ovf[b];
		Size		end_written;

		epoch_sink_flush_ovf(es, f);
		end_written = sift_f2_stage_stream_end(f->file);
		sift_stage_stats_add_spill(es->st, end_written, 0, 1);
		drained[b] = f->slice;
		es->drain[b] = f->file;
		f->file = NULL;
	}
	es->ndrain = b;
	if (es->ovf_rank != NULL)
		hash_destroy(es->ovf_rank);
	es->ovf_rank = NULL;
	es->novf_epochs = 0;
}

static void
epoch_sink_free_ovf(StageEpochSink *es)
{
	for (int b = 0; b < STAGE_EPOCH_OVF_FILES; b++)
		if (es->ovf[b].rb != NULL)
		{
			Size		freed = es->ovf[b].rb->mem_bytes;

			sift_rowbuf_free(es->ovf[b].rb);
			es->ovf[b].rb = NULL;
			sift_mem_release_os(freed);
		}
}

static void
epoch_sink_finish_all(StageEpochSink *es, const bool *is_group_parent)
{
	StringInfoData shared_comp;
	SiftF2StageSlice drained[STAGE_EPOCH_OVF_FILES];

	initStringInfo(&shared_comp);
	for (;;)
	{
		epoch_sink_take_ovf(es, drained);
		epoch_sink_close_open(es);
		if (es->ndrain == 0)
			break;
		for (int d = 0; d < es->ndrain; d++)
		{
			StageSliceCursor *cur = sift_f2_stage_cursor_open(es->merge_cx, &drained[d], &es->st->f->spec,
															  is_group_parent, SIFT_STAGE_CURSOR_READAHEAD,
															  NULL, es->drain[d], false, &shared_comp);

			while (!cur->done)
			{
				CHECK_FOR_INTERRUPTS();
				epoch_sink_push_row(es, cur);
				(void) sift_f2_stage_cursor_advance(cur);
			}
			sift_f2_stage_cursor_close(cur);
			BufFileClose(es->drain[d]);
			es->drain[d] = NULL;
			if (d + 1 < es->ndrain)
				epoch_sink_close_open(es);
		}
	}
	epoch_sink_free_ovf(es);
	if (shared_comp.data != NULL)
		pfree(shared_comp.data);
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
	for (int b = 0; b < STAGE_EPOCH_OVF_FILES; b++)
		sift_buffile_close_unwind(&es->ovf[b].file);
	for (int d = 0; d < es->ndrain; d++)
		sift_buffile_close_unwind(&es->drain[d]);
	for (int b = 0; b < STAGE_EPOCH_OVF_FILES; b++)
		if (es->ovf[b].rb != NULL)
		{
			sift_rowbuf_free(es->ovf[b].rb);
			es->ovf[b].rb = NULL;
		}
	if (es->ndone > 0)
	{
		sift_part_stream_release_parts(sift_f2_build_index(es->bs), sift_f2_build_part_id(es->bs, es->part_idx), es->done, es->ndone);
		es->ndone = 0;
	}
}

static void
stage_merge_batch(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *batch, int k,
				  const bool *is_group_parent, const StageReduce *rd, int reduce_out_slot,
				  SiftF2StageSlice *reduced_out, SiftPartStreamWriter *sw, StageEpochSink *es)
{
	BufFile    *reduce_out = sw == NULL && es == NULL ? rd->files[reduce_out_slot] : NULL;
	MemoryContext batch_cx = sift_mem_allocset_create(merge_cx, "sift f2 stage batch");
	MemoryContext old_cx = MemoryContextSwitchTo(batch_cx);
	const SiftPartSpec *spec = &st->f->spec;
	StageSliceCursor **cursors = palloc0((Size) k * sizeof(StageSliceCursor *));
	BatchSpillHandle *handles = palloc0((Size) Max(k, 1) * sizeof(BatchSpillHandle));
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

	PG_TRY();
	{
		open_batch_cursors(st, batch_cx, batch, k, is_group_parent, rd->files, reduce_out, io_cap, &shared_comp, cursors, handles);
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
			for (int i = 0; i < k; i++)
			{
				reduced_out->nrows = (uint32) Min((uint64) reduced_out->nrows + batch[i].nrows, (uint64) PG_UINT32_MAX);
				reduced_out->ndels = (uint32) Min((uint64) reduced_out->ndels + batch[i].ndels, (uint64) PG_UINT32_MAX);
				reduced_out->raw_len = (uint32) Min((uint64) reduced_out->raw_len + batch[i].raw_len, (uint64) PG_UINT32_MAX);
			}
			sift_rowbuf_free(dst_rb);
			sift_mem_release_os(freed);
		}
	}
	PG_FINALLY();
	{
		for (int i = 0; i < k; i++)
			if (cursors[i] != NULL)
				sift_f2_stage_cursor_close(cursors[i]);
		for (int h = 0; h < k && handles[h].file != NULL; h++)
			BufFileClose(handles[h].file);
	}
	PG_END_TRY();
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
reduce_into(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *in, int n, const bool *is_group_parent, const StageReduce *rd,
			int rslot, SiftF2StageSlice *out)
{
	SiftF2StageSlice merged;

	stage_merge_batch(st, merge_cx, in, n, is_group_parent, rd, rslot, &merged, NULL, NULL);
	*out = merged;
}

/* Merges slices[0 .. k) into at most fanin slices of the reduce files, each pass into the slot the previous one did not write; the fan-in narrows to what the cursors of the merged slices fit */
int
sift_f2_stage_reduce(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *slices, int k, int fanin, const bool *is_group_parent,
					 StageReduce *rd)
{
	for (int pass = 0; k > fanin; pass++)
	{
		int			rslot = pass & 1;
		int			next_k = 0;
		int			batch_limit = k < 2 * fanin ? (k - fanin + 1) : k;

		if (rd->files[rslot] == NULL)
		{
			MemoryContext old = MemoryContextSwitchTo(st->cx);

			rd->files[rslot] = BufFileCreateTemp(false);
			MemoryContextSwitchTo(old);
			sift_stage_stats_add_spill(st, 0, 1, 0);
		}
		SIFT_STAGE_COUNT(reduce_passes);
		SIFT_STAGE_COUNT(buf_file_seeks);
		if (BufFileSeek(rd->files[rslot], rd->end_fileno[rslot], rd->end_offset[rslot], SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: staged build reduce seek failed")));	/* check-errors: allow */

		for (int off = 0; off < k;)
		{
			int			take = off < batch_limit ? Min(fanin, batch_limit - off) : 1;

			if (take == 1)
				slices[next_k++] = slices[off];
			else
				reduce_into(st, merge_cx, slices + off, take, is_group_parent, rd, rslot, &slices[next_k++]);
			off += take;
		}
		k = next_k;
		fanin = Min(fanin, sift_f2_stage_merge_fanin(st, slices, k, true));
		/* The next pass writes the other slot: slices carried there move into this one so no input aliases its output */
		for (int i = 0; i < k && k > fanin; i++)
			if (slices[i].in_spill && slices[i].worker_id == UINT32_MAX && slices[i].bucket_id != (uint16) rslot)
				reduce_into(st, merge_cx, slices + i, 1, is_group_parent, rd, rslot, &slices[i]);
		BufFileTell(rd->files[rslot], &rd->end_fileno[rslot], &rd->end_offset[rslot]);
	}
	return k;
}

static void
merge_epochs(SiftF2Stage *st, SiftF2Build *bs, int part_idx, MemoryContext caller, MemoryContext merge_cx, SiftF2StageSlice *slices, int k,
			 const bool *is_group_parent, const StageReduce *rd, uint64 total_rows, uint64 est_bytes)
{
	StageEpochSink *es = MemoryContextAllocZero(merge_cx, sizeof(StageEpochSink));
	bool volatile recorded = false;

	epoch_sink_init(es, bs, st, part_idx, sift_f2_rel_cut(st->f), total_rows, est_bytes, merge_cx);
	PG_TRY();
	{
		stage_merge_batch(st, merge_cx, slices, k, is_group_parent, rd, 0, NULL, NULL, es);
		epoch_sink_finish_all(es, is_group_parent);
		if (es->ndone > 0)
		{
			sift_f2_build_record_parts(bs, part_idx, es->done, es->ndone, es->ended, es->nended);
			recorded = true;
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata = sift_error_take(caller);

		if (!recorded)
			epoch_sink_abort(es);
		ReThrowError(edata);
	}
	PG_END_TRY();
}

static void
merge_one(SiftF2Stage *st, SiftF2Build *bs, int part_idx, MemoryContext caller, MemoryContext merge_cx, SiftF2StageSlice *slices, int k,
		  const bool *is_group_parent, const StageReduce *rd, uint64 total_rows, uint64 est_bytes)
{
	SiftPartStreamWriter *volatile sw = NULL;
	SiftPartDesc *desc = MemoryContextAlloc(merge_cx, sizeof(SiftPartDesc));
	bool volatile unrecorded = false;

	PG_TRY();
	{
		const SiftPendDelRec *ended = NULL;
		int			nended = 0;

		sw = sift_part_stream_begin(bs, part_idx, st->shared_codecs, total_rows, est_bytes);
		stage_merge_batch(st, merge_cx, slices, k, is_group_parent, rd, 0, NULL, sw, NULL);
		*desc = sift_part_stream_finish(sw, &ended, &nended);
		unrecorded = true;
		sift_f2_build_record_parts(bs, part_idx, desc, 1, ended, nended);
		unrecorded = false;
		sift_part_stream_free(sw);
		sw = NULL;
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(caller);
		edata = CopyErrorData();
		FlushErrorState();
		if (unrecorded)
			sift_part_stream_release_parts(sift_f2_build_index(bs), sift_f2_build_part_id(bs, part_idx), desc, 1);
		if (sw != NULL)
		{
			sift_part_stream_abort(sw);
			sift_part_stream_free(sw);
			sw = NULL;
		}
		ReThrowError(edata);
	}
	PG_END_TRY();
}

/* Spill handles a merge of k cursors opens for its own: one file descriptor and buffer each, at most half the descriptors PostgreSQL keeps open */
int
sift_f2_stage_own_fds(Size budget, int k)
{
	return (int) Min((Size) Max(k, 1), Min((Size) Max(1, max_safe_fds / 2), Max((Size) 16, budget / (32 * 1024))));
}

/* The memory a cursor of a slice holds: one decoded chunk, the scratch that decodes it and a block of readahead */
static Size
cursor_bytes(const SiftPartSpec *spec, const SiftF2StageSlice *s)
{
	uint32		rows = Min(s->nrows, (uint32) SIFT_STAGE_CHUNK_ROWS);
	uint32		raw = Min(s->raw_len, (uint32) SIFT_STAGE_CHUNK_TARGET_RAW);

	return raw + sift_f2_stage_chunk_scratch(spec, rows, Min(s->ndels, rows), raw) + BLCKSZ;
}

/*
 * The cursors one merge pass opens: as many as the budget holds at their mean cursor_bytes (24 kB at least), and at least 16 over spill files
 * (SIFT_STAGE_FANIN_CAP in memory); all k, with no reduce pass, when they fit. Cursors of one spill file beyond sift_f2_stage_own_fds share a
 * handle, so the descriptors a pass opens do not grow with k
 */
int
sift_f2_stage_merge_fanin(const SiftF2Stage *st, const SiftF2StageSlice *slices, int k, bool any_spilled)
{
	uint64		bytes = 0;
	Size		cursor;

	for (int i = 0; i < k; i++)
		bytes += cursor_bytes(&st->f->spec, &slices[i]);
	cursor = Max((Size) 24 * 1024, (Size) (bytes / (uint64) Max(k, 1)));
	return (int) Min((Size) k, Max(st->budget / cursor, (Size) (any_spilled ? 16 : sift_limit(stage_fanin_cap, SIFT_STAGE_FANIN_CAP))));
}

static void
merge_slices(SiftF2Stage *st, SiftF2Build *bs, int part_idx, MemoryContext caller, MemoryContext merge_cx, StageReduce *rd)
{
	SiftF2StageSlice *slices = NULL;
	uint64		total_rows = 0;
	uint64		est_bytes = 0;
	int			k = collect_part_slices(st, part_idx, &slices, &total_rows, &est_bytes);
	int			fanin;
	bool	   *is_group_parent;
	bool		any_spilled = false;
	SiftCompactCut cut = sift_f2_rel_cut(st->f);
	bool		split_epochs = cut.epoch_kind != SIFT_EPOCH_NONE && sift_epoch_cut_splits(&cut, &st->f->spec);

	if (k == 0)
		return;
	for (int i = 0; i < k && !any_spilled; i++)
		any_spilled = slices[i].in_spill;
	fanin = !any_spilled && temp_file_limit == 0 ? k : sift_f2_stage_merge_fanin(st, slices, k, any_spilled);
	is_group_parent = sift_stage_group_parents(merge_cx, &st->f->spec);
	if (k > fanin)
		k = sift_f2_stage_reduce(st, merge_cx, slices, k, fanin, is_group_parent, rd);
	if (split_epochs)
		merge_epochs(st, bs, part_idx, caller, merge_cx, slices, k, is_group_parent, rd, total_rows, est_bytes);
	else
		merge_one(st, bs, part_idx, caller, merge_cx, slices, k, is_group_parent, rd, total_rows, est_bytes);
}

/* Closes the reduce files, or with a keep_below only those a skewed partition grew past it, so they do not hold temp_file_limit */
static void
close_reduce(StageReduce *rd, void (*close_file) (BufFile *volatile *), int64 keep_below)
{
	for (int r = 0; r < 2; r++)
		if (keep_below == 0 || rd->end_fileno[r] > 0 || rd->end_offset[r] > keep_below)
			close_file(&rd->files[r]);
}

/* The memory of the merge of a partition goes with it, on an error too; its reduce passes write from the start of the participant's reduce files */
static void
merge_partition(SiftF2Stage *st, SiftF2Build *bs, int part_idx)
{
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext merge_cx = sift_mem_allocset_create(st->cx, "sift f2 stage merge");
	StageReduce *rd = &st->reduce;

	*rd = (StageReduce) {.files = {rd->files[0], rd->files[1]}};
	MemoryContextSwitchTo(merge_cx);
	PG_TRY();
	{
		merge_slices(st, bs, part_idx, caller, merge_cx, rd);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(caller);

		close_reduce(rd, sift_buffile_close_unwind, 0);
		sift_mem_delete_release(merge_cx);
		ReThrowError(e);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(caller);
	sift_mem_delete_release(merge_cx);
	close_reduce(rd, sift_buffile_close, (int64) Max(st->budget, (Size) 64 * 1024 * 1024));
}

void
sift_f2_stage_merge_serial(SiftF2Stage *st, SiftF2Build *bs)
{
	uint32	   *order = palloc((Size) st->nparts * sizeof(uint32));
	uint32		rem[SIFT_STAGE_DIRECT_BUCKETS];

	sift_f2_stage_claim_order(st, order, rem);
	for (int i = 0; i < st->nparts; i++)
	{
		int			p = (int) order[i];

		merge_partition(st, bs, p);
		if (--rem[p % st->nbuckets] == 0)
			sift_stage_drop_bucket(st, p % st->nbuckets);
	}
	close_reduce(&st->reduce, sift_buffile_close, 0);
	pfree(order);
}

void
sift_f2_stage_merge_parallel(SiftF2Stage *st, SiftF2Build *bs, SiftF2StageClaims *claims)
{
	const uint32 *order = dsa_get_address(st->dsa, claims->order);

	for (uint32 i; (i = pg_atomic_fetch_add_u32(&claims->next, 1)) < (uint32) st->nparts;)
	{
		int			p = (int) order[i];

		SIFT_INVARIANT(p < st->nparts, "sift: staged merge claimed partition %d of %d", p, st->nparts);
		merge_partition(st, bs, p);
		if (pg_atomic_sub_fetch_u32(&claims->bucket_rem[p % st->nbuckets], 1) == 0)
			sift_stage_drop_bucket(st, p % st->nbuckets);
	}
	close_reduce(&st->reduce, sift_buffile_close, 0);
}
