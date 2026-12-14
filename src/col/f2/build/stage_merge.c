/*
 * col/f2/build/stage_merge.c - Phase 2 per-partition loser-tree merge, multi-pass reduce,
 * epoch-splitting streaming writers (time_slice), and abort extent cleanup.
 */
#include "postgres.h"
#include "core/progress.h"
#include "core/bounds.h"

#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/buffile.h"
#include "storage/fd.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"
#include "utils/memutils.h"

#include "col/f2/build/int.h"
#include "col/f2/build/stage_int.h"
#include "col/f2/build/stream_write.h"
#include "col/f2/compact/epoch.h"
#include "col/f2/part/format.h"
#include "core/f2/gate.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/range.h"
#include "core/tempfile.h"

#define STAGE_EPOCH_FANIN 8

typedef struct BatchSpillHandle
{
	uint32		worker_id;
	uint16		bucket_id;
	BufFile    *file;
} BatchSpillHandle;

typedef struct StagePartSink
{
	SiftF2Build *bs;
	SiftF2Stage *st;
	int			part_idx;
	uint64		est_rows;
	uint64		est_bytes;
	MemoryContext merge_cx;
	int64		epoch;
	SiftPartStreamWriter *writer;

	SiftPartDesc desc;
	bool		unrecorded;
} StagePartSink;

int
sift_f2_stage_own_fds(Size budget, int k)
{
	return (int) Min((Size) Max(k, 1), Min((Size) Max(1, max_safe_fds / 2), Max((Size) 16, budget / (32 * 1024))));
}

static void
open_batch_cursors(SiftF2Stage *st, MemoryContext batch_cx, SiftF2StageSlice *batch, int k,
				   const SiftPartSpec *spec, const bool *is_group_parent, BufFile *const *reduce, BufFile *reduce_out, uint32 io_cap,
				   StringInfo shared_comp, StageSliceCursor **cursors,
				   BatchSpillHandle *handles)
{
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
			mem_base = ((StageNode *) (st->parallel ? dsa_get_address(st->dsa, s->dp) : s->local_ptr))->data;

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

static void
part_sink_finish_part(StagePartSink *es)
{
	SiftPartStreamWriter *sw = es->writer;
	const SiftPendDelRec *ended = NULL;
	int			nended = 0;

	if (sw == NULL)
		return;
	es->desc = sift_part_stream_finish(sw, &ended, &nended);
	es->unrecorded = true;
	sift_f2_build_record_part(es->bs, es->part_idx, &es->desc, ended, nended);
	es->unrecorded = false;
	sift_part_stream_free(sw);
	es->writer = NULL;
	if (es->st->cut.epoch_kind != SIFT_EPOCH_NONE)
		SIFT_F2_GATE(SIFT_F2_GATE_BUILD_WRITE);
}

static void
part_sink_push_row(StagePartSink *es, StageSliceCursor *top, int64 epoch)
{
	if (es->writer == NULL || es->epoch != epoch)
	{
		MemoryContext old = MemoryContextSwitchTo(es->merge_cx);

		part_sink_finish_part(es);
		es->epoch = epoch;
		es->writer = sift_part_stream_begin(es->bs, es->part_idx, es->st->shared_codecs, es->est_rows, es->est_bytes);
		if (es->st->cut.epoch_kind != SIFT_EPOCH_NONE)
			sift_part_stream_set_epoch(es->writer, sift_epoch_part_flag(&es->st->cut, epoch));
		MemoryContextSwitchTo(old);
	}
	sift_part_stream_push_cursor_row(es->writer, top);
}

static void
part_sink_abort(StagePartSink *es)
{
	if (es->writer != NULL)
	{
		sift_part_stream_abort(es->writer);
		sift_part_stream_free(es->writer);
	}
	if (es->unrecorded)
		sift_part_stream_release_parts(sift_f2_build_index(es->bs), sift_f2_build_part_id(es->bs, es->part_idx), &es->desc, 1);
}

static void
stage_merge_batch(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *batch, int k,
				  const bool *is_group_parent, const StageReduce *rd, int reduce_out_slot,
				  SiftF2StageSlice *reduced_out, StagePartSink *es, SiftF2UniqueOrdered *unique)
{
	BufFile    *reduce_out = reduced_out != NULL ? rd->files[reduce_out_slot] : NULL;
	MemoryContext batch_cx = sift_mem_allocset_create(merge_cx, "sift f2 stage batch");
	MemoryContext old_cx = MemoryContextSwitchTo(batch_cx);
	bool		validate = batch[0].keys_only;
	const SiftPartSpec *spec = validate ? &st->key_spec : &st->f->spec;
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
	int			reduce_rows = st->cut.epoch_kind != SIFT_EPOCH_NONE ? st->epoch_rows : SIFT_STAGE_CHUNK_ROWS;
	Size		batch_freed;

	initStringInfo(&shared_comp);
	if (reduced_out != NULL)
	{
		Size		hdr_written pg_attribute_unused() = sift_f2_stage_stream_begin(reduce_out, &reduced_out->fileno, &reduced_out->offset);

		sift_stage_stats_add_spill(st, hdr_written, 0, 0);
		/* check-memory: allow bounded by SIFT_STAGE_CHUNK_TARGET_RAW */
		dst_rb = sift_rowbuf_new(spec);
	}

	PG_TRY();
	{
		open_batch_cursors(st, batch_cx, batch, k, spec, is_group_parent, rd->files, reduce_out, io_cap, &shared_comp, cursors, handles);
		lt = sift_loser_tree_create(batch_cx, cursors, k, !validate && st->keys_cover_order,
									validate || st->cut.epoch_kind == SIFT_EPOCH_NONE ? NULL : &st->cut);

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
				SIFT_STAGE_COUNT(write_payload_rows);
			if (unique != NULL)
				sift_f2_unique_order_visit(unique, top);
			else if (es != NULL)
				part_sink_push_row(es, top, lt->tree[0].epoch);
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
				if (dst_rb->n >= reduce_rows || sift_stage_rowbuf_used(dst_rb) >= reduce_target || sift_rowbuf_at_cap(dst_rb, 0))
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
				if (!validate && !done_slice->in_spill)
					sift_stage_free_slice(st, done_slice);
			}
		}

		if (reduced_out != NULL)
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
				.keys_only = validate,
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
	/* check-complexity: allow mem-alloc-hot: called once at teardown of k-way merge batch, not per row */
	batch_freed = MemoryContextMemAllocated(batch_cx, true);
	MemoryContextSwitchTo(old_cx);
	MemoryContextDelete(batch_cx);
	sift_mem_release_os(batch_freed);
}

static void
reduce_into(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *in, int n, const bool *is_group_parent, const StageReduce *rd,
			int rslot, SiftF2StageSlice *out)
{
	SiftF2StageSlice merged;

	stage_merge_batch(st, merge_cx, in, n, is_group_parent, rd, rslot, &merged, NULL, NULL);
	*out = merged;
}

static void
reduce_append(SiftF2Stage *st, StageReduce *rd, int rslot)
{
	if (rd->files[rslot] == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(st->cx);

		rd->files[rslot] = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
		sift_stage_stats_add_spill(st, 0, 1, 0);
	}
	SIFT_STAGE_COUNT(buf_file_seeks);
	if (BufFileSeek(rd->files[rslot], rd->end_fileno[rslot], rd->end_offset[rslot], SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("sift: staged build reduce seek failed")));	/* check-errors: allow */
}

int
sift_f2_stage_reduce(SiftF2Stage *st, MemoryContext merge_cx, SiftF2StageSlice *slices, int k, int fanin, const bool *is_group_parent,
					 StageReduce *rd)
{
	for (int pass = 0; k > fanin; pass++)
	{
		int			rslot = pass & 1;
		int			next_k = 0;
		int			batch_limit = k < 2 * fanin ? (k - fanin + 1) : k;

		SIFT_STAGE_COUNT(reduce_passes);
		reduce_append(st, rd, rslot);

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
merge_parts(SiftF2Stage *st, SiftF2Build *bs, int part_idx, MemoryContext caller, MemoryContext merge_cx, SiftF2StageSlice *slices, int k,
			 const bool *is_group_parent, const StageReduce *rd, uint64 total_rows, uint64 est_bytes)
{
	StagePartSink *es = MemoryContextAlloc(merge_cx, sizeof(StagePartSink));

	sift_phase_visit(sift_resource_id(col_build_stage, merge_parts_visits, count));
	if (st->cut.epoch_kind != SIFT_EPOCH_NONE)
	{
		total_rows = Max(total_rows / 4, UINT64CONST(1));
		est_bytes = Max(est_bytes / 4, UINT64CONST(1));
	}

	*es = (StagePartSink) {
		.bs = bs,.st = st,.part_idx = part_idx,.merge_cx = merge_cx,.est_rows = total_rows,.est_bytes = est_bytes
	};
	PG_TRY();
	{
		stage_merge_batch(st, merge_cx, slices, k, is_group_parent, rd, 0, NULL, es, NULL);
		part_sink_finish_part(es);
	}
	PG_CATCH();
	{
		ErrorData  *edata = sift_error_take(caller);

		part_sink_abort(es);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
}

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
		bytes += cursor_bytes(slices[i].keys_only ? &st->key_spec : &st->f->spec, &slices[i]);
	cursor = Max((Size) 24 * 1024, (Size) (bytes / (uint64) Max(k, 1)));
	return (int) Min((Size) k, Max(st->budget / cursor, (Size) (any_spilled ? 16 : sift_limit(stage_fanin_cap, SIFT_STAGE_FANIN_CAP))));
}

/* The projection borrows the wide slice until the write pass releases it. */
static void
project_key_slices(SiftF2StageSlice *slices, int count)
{
	for (int i = 0; i < count; i++)
	{
		SiftF2StageSlice *s = &slices[i];

		s->offset += s->comp_len;
		s->comp_len = s->key_comp_len;
		s->raw_len = s->key_raw_len;
		s->keys_only = true;
	}
}

typedef struct StageRunStream
{
	StageSliceIter input;
	SiftF2Stage *st;
	StageReduce *rd;
	MemoryContext cx;
	const bool *parents;
	bool		validate;
	int			fanin;
} StageRunStream;

/* Each level consumes consecutive groups of the level below. Its file alternates
 * with its inputs, and the directory holds at most fanin descriptors per level. */
static int
read_runs(StageRunStream *stream, int level, uint64 span, int n, SiftF2StageSlice *batch)
{
	int			k = 0;

	sift_phase_visit(sift_resource_id(col_build_stage, read_runs_visits, count));
	if (level == 0)
	{
		for (int i = 0; i < n; i++)
			batch[i] = *sift_stage_next(stream->st, &stream->input);
		if (stream->validate)
			project_key_slices(batch, n);
		return n;
	}
	while (n > 0)
	{
		SiftF2StageSlice inputs[SIFT_STAGE_FANIN_CAP];
		int			take = (int) Min((uint64) n, span);
		int			count = read_runs(stream, level - 1, span / stream->fanin, take, inputs);
		int			slot = (level - 1) & 1;
		StageReduce *rd = stream->rd;

		if (take == 1)
			batch[k] = inputs[0];
		else
		{
			reduce_append(stream->st, rd, slot);
			reduce_into(stream->st, stream->cx, inputs, count, stream->parents, rd, slot, &batch[k]);
			BufFileTell(rd->files[slot], &rd->end_fileno[slot], &rd->end_offset[slot]);
		}
		k++;
		n -= take;
	}
	return k;
}

static int
epoch_runs(SiftF2Stage *st, int part, MemoryContext cx, const bool *parents, StageReduce *rd, bool validate,
		   SiftF2StageSlice *batch, uint64 *rows, uint64 *bytes)
{
	StageRunStream stream = {.input = {.part = part},.st = st,.rd = rd,.cx = cx,.parents = parents,.validate = validate};
	StageSliceIter it = stream.input;
	const SiftF2StageSlice *s;
	Size		cursor = 24 * 1024;
	Size		reserved = sift_epoch_stream_target(st->budget) + st->budget / 4;
	bool		epoch = st->cut.epoch_kind != SIFT_EPOCH_NONE;
	int			cap = sift_limit(stage_fanin_cap, SIFT_STAGE_FANIN_CAP);
	uint64		total_cursor = 0;
	int			n = 0;
	int			level = 0;
	uint64		span = 1;

	sift_phase_visit(sift_resource_id(col_build_stage, epoch_runs_visits, count));
	while ((s = sift_stage_next(st, &it)) != NULL)
	{
		SiftF2StageSlice run = *s;
		Size		need;

		if (validate)
			project_key_slices(&run, 1);
		need = cursor_bytes(validate ? &st->key_spec : &st->f->spec, &run);
		cursor = Max(cursor, need);
		total_cursor += need;
		*rows += s->nrows;
		*bytes += s->comp_len;
		n++;
	}
	if (epoch)
		stream.fanin = Max(2, Min(Min(cap, STAGE_EPOCH_FANIN), (int) ((st->budget - reserved) / cursor)));
	else
	{
		Size		mean = Max((Size) 24 * 1024, total_cursor / Max(n, 1));

		stream.fanin = Max(2, Min(cap, Max(16, (int) (st->budget / mean))));
		if (n <= SIFT_STAGE_FANIN_CAP)
		{
			read_runs(&stream, 0, 1, n, batch);
			return sift_f2_stage_reduce(st, cx, batch, n, stream.fanin, parents, rd);
		}
	}
	while (span * stream.fanin < (uint64) n)
	{
		span *= stream.fanin;
		level++;
	}
	SIFT_STAGE_ADD(reduce_passes, level);
	return read_runs(&stream, level, span, n, batch);
}

static void
merge_slices(SiftF2Stage *st, SiftF2Build *bs, int part_idx, MemoryContext caller, MemoryContext merge_cx, StageReduce *rd, SiftF2UniqueOrdered *unique)
{
	SiftF2StageSlice batch[SIFT_STAGE_FANIN_CAP];
	SiftF2StageSlice *slices = batch;
	uint64		total_rows = 0;
	uint64		est_bytes = 0;
	bool		validate = unique != NULL;
	bool	   *is_group_parent = sift_stage_group_parents(merge_cx, validate ? &st->key_spec : &st->f->spec);
	int			k;

	if (sift_stage_spilled(st, part_idx) || (st->cut.epoch_kind != SIFT_EPOCH_NONE && temp_file_limit != 0))
		k = epoch_runs(st, part_idx, merge_cx, is_group_parent, rd, validate, slices, &total_rows, &est_bytes);
	else
	{
		int			fanin;

		k = sift_f2_stage_collect_slices(st, part_idx, &slices, &total_rows, &est_bytes);
		if (validate)
			project_key_slices(slices, k);
		fanin = temp_file_limit == 0 ? k : sift_f2_stage_merge_fanin(st, slices, k, false);
		if (k > fanin)
			k = sift_f2_stage_reduce(st, merge_cx, slices, k, fanin, is_group_parent, rd);
	}
	if (k == 0)
		return;
	if (validate)
		stage_merge_batch(st, merge_cx, slices, k, is_group_parent, rd, 0, NULL, NULL, unique);
	else
		merge_parts(st, bs, part_idx, caller, merge_cx, slices, k, is_group_parent, rd, total_rows, est_bytes);
}

static void
close_reduce(StageReduce *rd, void (*close_file) (BufFile *volatile *), int64 keep_below)
{
	for (int r = 0; r < 2; r++)
		if (keep_below == 0 || rd->end_fileno[r] > 0 || rd->end_offset[r] > keep_below)
			close_file(&rd->files[r]);
}

void
sift_f2_stage_merge_partition(SiftF2Stage *st, SiftF2Build *bs, int part_idx, SiftF2UniqueOrdered *unique)
{
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext merge_cx = sift_mem_allocset_create(st->cx, "sift f2 stage merge");
	StageReduce *rd = &st->reduce;

	*rd = (StageReduce) {.files = {rd->files[0], rd->files[1]}};
	MemoryContextSwitchTo(merge_cx);
	PG_TRY();
	{
		merge_slices(st, bs, part_idx, caller, merge_cx, rd, unique);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(caller);

		close_reduce(rd, sift_buffile_close_unwind, 0);
		sift_mem_delete_release(merge_cx);
		sift_error_rethrow(e);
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

		sift_f2_stage_merge_partition(st, bs, p, NULL);
		sift_progress_build_unit();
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
		sift_f2_stage_merge_partition(st, bs, p, NULL);
		sift_progress_build_unit();
		if (pg_atomic_sub_fetch_u32(&claims->bucket_rem[p % st->nbuckets], 1) == 0)
			sift_stage_drop_bucket(st, p % st->nbuckets);
	}
	close_reduce(&st->reduce, sift_buffile_close, 0);
}
