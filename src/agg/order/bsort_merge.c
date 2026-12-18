/*
 * agg/order/bsort_merge.c - external run tapes, bounded-memory k-way merge,
 * random-access materialized tape, and cursor operations for SiftBlockSort.
 */
#include "agg/order/bsort_int.h"
#include "core/bounds.h"

static BsTape
tape_create(void)
{
	BsTape		tape = {.data = BufFileCreateTemp(false), .headers = BufFileCreateTemp(false)};

	return tape;
}

void
bsort_tape_close(BsTape *tape)
{
	BufFileClose(tape->data);
	BufFileClose(tape->headers);
	tape->data = tape->headers = NULL;
}

static void
tape_rewind(const BsTape *tape)
{
	if (BufFileSeek(tape->headers, 0, 0, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind external block sort directory")));
}

static void
start_run(SiftBlockSort *s, const BsTape *tape)
{
	s->output = (BsRun) {0};
	BufFileTell(tape->data, &s->output.fileno, &s->output.offset);
}

static void
finish_run(SiftBlockSort *s, BsTape *tape)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, finish_run_visits, count));
	const BsRun *run = &s->output;

	BufFileWrite(tape->headers, run, sizeof(*run));
	tape->nruns++;
	s->stats.written += sizeof(*run) + run->bytes;
	s->spilled_bytes += run->bytes;
}

static void
write_run_record(const SiftBlockSort *s, BsTape *tape, BsRun *run, uint32 len_flags, uint64 k0, const uint8 *data)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, write_run_record_visits, count));
	uint32		len = len_flags & BSORT_LEN_MASK;

	if (!s->is_tuple && k0 == 0 && (len_flags & BSORT_K0_NULL_FLAG) == 0 && len < 128)
	{
		uint8		tag = (uint8) len;

		BufFileWrite(tape->data, &tag, sizeof(tag));
		run->bytes += sizeof(tag) + len;
	}
	else
	{
		uint8		hdr[1 + BSORT_RUN_HDR_BYTES];
		uint32		hlen = 0;

		if (!s->is_tuple)
			hdr[hlen++] = 0x80;
		memcpy(hdr + hlen, &len_flags, sizeof(len_flags));
		hlen += sizeof(len_flags);
		memcpy(hdr + hlen, &k0, sizeof(k0));
		hlen += sizeof(k0);
		BufFileWrite(tape->data, hdr, hlen);
		run->bytes += hlen + len;
	}
	if (len > 0)
		BufFileWrite(tape->data, data, len);
	run->nrows++;
}

void
bsort_spill_current_run(SiftBlockSort *s)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, bsort_spill_current_run_visits, count));
	MemoryContext old;
	uint64		emit_n;

	bsort_sort_in_memory(s);
	emit_n = s->bound > 0 ? Min(s->nrows, (uint64) s->bound) : s->nrows;
	old = MemoryContextSwitchTo(s->cx);
	if (s->tape.data == NULL)
		s->tape = tape_create();
	start_run(s, &s->tape);
	for (uint64 i = 0; i < emit_n; i++)
	{
		const BsEntry *e = &s->entries[i];

		write_run_record(s, &s->tape, &s->output, e->len_flags, e->k0, s->arena + e->off);
	}
	finish_run(s, &s->tape);
	bsort_memory(s);
	s->nrows = 0;
	s->arena_used = 0;
	MemoryContextSwitchTo(old);
}

/* Try in-memory Top-K compaction before spilling to disk */
bool
bsort_try_prune_bound(SiftBlockSort *s)
{
	uint64		keep;
	uint64		need = 0;
	uint8	   *new_arena;
	uint64		off = 0;

	if (s->bound <= 0 || s->tape.nruns > 0 || s->nrows < (uint64) s->bound * 2 || (uint64) s->bound > 2000000)
		return false;
	bsort_sort_in_memory(s);
	keep = (uint64) s->bound;
	for (uint64 i = 0; i < keep; i++)
		need += MAXALIGN(s->entries[i].len_flags & BSORT_LEN_MASK);
	if (!bsort_fits(s, Max(need, (uint64) BSORT_INIT_ARENA)))
		return false;
	/* MEM[MEM-AGG-25]: compacted Top-K block buffer admitted alongside the original */
	new_arena = MemoryContextAlloc(s->cx, Max(need, (uint64) BSORT_INIT_ARENA));
	bsort_memory(s);
	for (uint64 i = 0; i < keep; i++)
	{
		uint32		len = s->entries[i].len_flags & BSORT_LEN_MASK;

		if (len > 0)
			memcpy(new_arena + off, s->arena + s->entries[i].off, len);
		s->entries[i].off = off;
		off += MAXALIGN(len);
	}
	pfree(s->arena);
	s->arena = new_arena;
	s->arena_cap = Max(need, (uint64) BSORT_INIT_ARENA);
	s->arena_used = off;
	s->nrows = keep;
	return true;
}

/* ---- k-way Merge Engine ---- */

static void
mrun_fill(SiftBlockSort *s, BsMergeRun *r)
{
	uint32		want = (uint32) Min((uint64) r->buf_cap, r->run.bytes);

	r->buf_pos = 0;
	if (want == 0)
	{
		r->buf_len = 0;
		return;
	}
	if (BufFileSeek(s->tape.data, r->run.fileno, r->run.offset, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek external block sort run")));
	BufFileReadExact(s->tape.data, r->buf, want);
	BufFileTell(s->tape.data, &r->run.fileno, &r->run.offset);
	r->run.bytes -= want;
	s->stats.read += want;
	r->buf_len = want;
}

static void
mrun_read_bytes(SiftBlockSort *s, BsMergeRun *r, void *dst, uint32 n)
{
	uint8	   *out = dst;

	while (n > 0)
	{
		uint32		avail = r->buf_len - r->buf_pos;

		if (avail == 0)
		{
			mrun_fill(s, r);
			avail = r->buf_len - r->buf_pos;
			if (avail == 0)
				ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("unexpected EOF in external block sort run")));
		}
		{
			uint32		take = Min(n, avail);

			memcpy(out, r->buf + r->buf_pos, take);
			r->buf_pos += take;
			out += take;
			n -= take;
		}
	}
}

static uint8 *
row_buffer(SiftBlockSort *s, uint8 *buf, uint32 *cap, uint32 len)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, row_buffer_visits, count));
	if (len > *cap)
	{
		/* check-memory: allow one aligned record for each admitted reader and the output */
		uint8	   *next = MemoryContextAlloc(s->cx, len);

		bsort_memory(s);
		if (buf != NULL)
			pfree(buf);
		*cap = len;
		return next;
	}
	return buf;
}

static bool
mrun_advance(SiftBlockSort *s, BsMergeRun *r)
{
	uint32		len;

	if (r->run.nrows == 0)
		return false;
	r->run.nrows--;
	if (!s->is_tuple)
	{
		uint8		tag;

		mrun_read_bytes(s, r, &tag, sizeof(tag));
		if ((tag & 0x80) == 0)
		{
			r->cur_len_flags = tag;
			r->cur_k0 = 0;
		}
		else
		{
			mrun_read_bytes(s, r, &r->cur_len_flags, sizeof(r->cur_len_flags));
			mrun_read_bytes(s, r, &r->cur_k0, sizeof(r->cur_k0));
		}
	}
	else
	{
		mrun_read_bytes(s, r, &r->cur_len_flags, sizeof(r->cur_len_flags));
		mrun_read_bytes(s, r, &r->cur_k0, sizeof(r->cur_k0));
	}
	len = r->cur_len_flags & BSORT_LEN_MASK;
	r->cur_row = row_buffer(s, r->cur_row, &r->cur_cap, len);
	if (len > 0)
		mrun_read_bytes(s, r, r->cur_row, len);
	return true;
}

static inline int
mrun_cmp(SiftBlockSort *s, uint32 ia, uint32 ib)
{
	const BsMergeRun *a = &s->mruns[ia];
	const BsMergeRun *b = &s->mruns[ib];
	int			c = bsort_compare_rows(s, a->cur_row, a->cur_len_flags, a->cur_k0,
									   b->cur_row, b->cur_len_flags, b->cur_k0);

	s->stats.merge_comparisons++;
	if (c != 0)
		return c;
	return ia < ib ? -1 : (ia > ib ? 1 : 0);
}

static void
heap_sift_down(SiftBlockSort *s, uint32 i)
{
	while (2 * i + 1 < s->heap_n)
	{
		uint32		l = 2 * i + 1;
		uint32		r = l + 1;
		uint32		best = l;

		if (r < s->heap_n && mrun_cmp(s, s->heap[r], s->heap[l]) < 0)
			best = r;
		if (mrun_cmp(s, s->heap[i], s->heap[best]) <= 0)
			break;
		{
			uint32		tmp = s->heap[i];

			s->heap[i] = s->heap[best];
			s->heap[best] = tmp;
		}
		i = best;
	}
}

static void
heap_init_runs(SiftBlockSort *s, uint32 nruns)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, heap_init_runs_visits, count));
	uint32		stride = s->stats.input_buffer;
	Size		size = nruns * (sizeof(BsMergeRun) + stride + sizeof(uint32));
	uint8	   *buf;

	/* MEM[MEM-AGG-25]: one admitted merge group, including the heap and input buffers */
	s->mruns = MemoryContextAllocZero(s->cx, size);
	s->nmruns = nruns;
	s->stats.peak_headers = Max(s->stats.peak_headers, nruns + 1);
	buf = (uint8 *) (s->mruns + nruns);
	s->heap = (uint32 *) (buf + nruns * stride);
	s->heap_n = 0;
	s->heap_pop_pending = false;
	for (uint32 i = 0; i < nruns; i++)
	{
		BsMergeRun *r = &s->mruns[i];

		BufFileReadExact(s->tape.headers, &r->run, sizeof(BsRun));
		s->stats.read += sizeof(BsRun);
		r->buf_cap = s->stats.input_buffer;
		r->buf = buf + i * stride;
		if (mrun_advance(s, r))
			s->heap[s->heap_n++] = i;
	}
	for (uint32 i = s->heap_n / 2; i > 0; i--)
		heap_sift_down(s, i - 1);
	bsort_memory(s);
}

void
bsort_heap_free_runs(SiftBlockSort *s)
{
	for (uint32 i = 0; i < s->nmruns; i++)
		if (s->mruns[i].cur_row != NULL)
			pfree(s->mruns[i].cur_row);
	if (s->mruns != NULL)
		pfree(s->mruns);
	s->mruns = NULL;
	s->nmruns = 0;
}

static bool
heap_next_row(SiftBlockSort *s, const uint8 **out, uint32 *out_len_flags, uint64 *out_k0)
{
	if (s->heap_pop_pending)
	{
		uint32		r = s->heap_top_run;

		s->heap_pop_pending = false;
		if (mrun_advance(s, &s->mruns[r]))
			heap_sift_down(s, 0);
		else
		{
			s->heap_n--;
			if (s->heap_n > 0)
			{
				s->heap[0] = s->heap[s->heap_n];
				heap_sift_down(s, 0);
			}
		}
	}
	if (s->heap_n == 0)
		return false;
	s->stats.merge_rows++;
	s->heap_top_run = s->heap[0];
	s->heap_pop_pending = true;
	*out = s->mruns[s->heap_top_run].cur_row;
	*out_len_flags = s->mruns[s->heap_top_run].cur_len_flags;
	*out_k0 = s->mruns[s->heap_top_run].cur_k0;
	return true;
}

static void
merge_group(SiftBlockSort *s, BsTape *dst, uint32 count)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, merge_group_visits, count));
	const uint8 *row;
	uint32		lf;
	uint64		k0;

	start_run(s, dst);
	heap_init_runs(s, count);
	while ((s->bound < 0 || s->output.nrows < (uint64) s->bound) && heap_next_row(s, &row, &lf, &k0))
	{
		CHECK_FOR_INTERRUPTS();
		write_run_record(s, dst, &s->output, lf, k0, row);
	}
	finish_run(s, dst);
	bsort_heap_free_runs(s);
}

/* Materialize merged stream into a bidirectional random-access BufFile: [prev_fn][prev_off][len][data] */
static void
bsort_materialize_random_file(SiftBlockSort *s)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, bsort_materialize_random_file_visits, count));
	BufFile    *rf = BufFileCreateTemp(false);
	int			prev_fn = 0;
	off_t		prev_off = 0;
	uint64		count = 0;
	const uint8 *row;
	uint32		lf;
	uint64		k0;

	while (heap_next_row(s, &row, &lf, &k0))
	{
		BsRandHdr	hdr;
		int			cur_fn;
		off_t		cur_off;
		uint32		len = lf & BSORT_LEN_MASK;

		if (s->bound > 0 && count >= (uint64) s->bound)
			break;
		CHECK_FOR_INTERRUPTS();
		BufFileTell(rf, &cur_fn, &cur_off);
		hdr.prev_fileno = (int32) prev_fn;
		hdr.len = len;
		hdr.prev_offset = (int64) prev_off;
		BufFileWrite(rf, &hdr, sizeof(hdr));
		if (len > 0)
			BufFileWrite(rf, row, len);
		s->stats.written += sizeof(hdr) + len;
		prev_fn = cur_fn;
		prev_off = cur_off;
		count++;
	}
	bsort_memory(s);
	bsort_heap_free_runs(s);
	bsort_tape_close(&s->tape);
	s->rand_file = rf;
	s->total_rows = count;
	s->rpos = (BsRandPos) {0};
	s->rmark = (BsRandPos) {0};
}

void
bsort_merge_runs(SiftBlockSort *s)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, bsort_merge_runs_visits, count));
	MemoryContext old = MemoryContextSwitchTo(s->cx);
	uint64		fixed = bsort_memory(s) + BSORT_TAPE_BYTES + SIFT_MEM_EXACT_BLOCK + 2 * (uint64) s->row_bytes;
	uint64		room = s->budget > fixed ? s->budget - fixed : 0;
	uint32		reader = sizeof(BsMergeRun) + sizeof(uint32) + Max(s->row_bytes, 256);
	uint32		fan;

	s->stats.input_buffer = Min(BSORT_READ_BUF, MAXALIGN_DOWN(s->budget / 64));
	fan = Min(256, s->budget / 8 / s->stats.input_buffer);
	fan = Max(2, Min(fan, room / (reader + s->stats.input_buffer)));
	s->stats.fan = fan;
	tape_rewind(&s->tape);
	while (s->tape.nruns > fan)
	{
		BsTape		dst = tape_create();

		for (uint64 left = s->tape.nruns; left > 0;)
		{
			uint32		count = Min(left, fan);

			merge_group(s, &dst, count);
			left -= count;
		}
		tape_rewind(&dst);
		bsort_tape_close(&s->tape);
		s->tape = dst;
	}
	heap_init_runs(s, s->tape.nruns);
	if (s->random_access)
		bsort_materialize_random_file(s);
	MemoryContextSwitchTo(old);
}

/* ---- Read, Skip, Rescan, Mark/Restore ---- */

static void
read_random_row(SiftBlockSort *s, const uint8 **out, uint32 *out_len)
{
	sift_phase_visit(sift_resource_id(agg_order_merge, read_random_row_visits, count));
	BsRandPos  *p = &s->rpos;
	BsRandHdr	hdr;

	if (BufFileSeek(s->rand_file, p->last_fileno, p->last_offset, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek random-access block sort file")));
	BufFileReadExact(s->rand_file, &hdr, sizeof(hdr));
	p->prev_fileno = hdr.prev_fileno;
	p->prev_offset = hdr.prev_offset;
	s->out_buf = row_buffer(s, s->out_buf, &s->out_cap, hdr.len);
	*out = s->out_buf;
	*out_len = hdr.len;
	if (hdr.len > 0)
		BufFileReadExact(s->rand_file, s->out_buf, hdr.len);
	s->stats.read += sizeof(hdr) + hdr.len;
	BufFileTell(s->rand_file, &p->next_fileno, &p->next_offset);
}

static bool
next_row_dir(SiftBlockSort *s, bool forward, const uint8 **out, uint32 *out_len)
{
	Assert(s->finished);
	if (s->bound == 0 || s->total_rows == 0)
		return false;

	/* Fast path: sorted entirely in memory */
	if (s->tape.nruns == 0)
	{
		if (forward)
		{
			const BsEntry *e;

			if (s->rpos.idx >= s->nrows)
			{
				s->rpos.eof = true;
				return false;
			}
			e = &s->entries[s->rpos.idx++];
			*out = s->arena + e->off;
			*out_len = e->len_flags & BSORT_LEN_MASK;
			return true;
		}
		if (s->rpos.idx == 0)
			return false;
		if (s->rpos.eof)
			s->rpos.eof = false;
		else if (--s->rpos.idx == 0)
			return false;
		{
			const BsEntry *e = &s->entries[s->rpos.idx - 1];

			*out = s->arena + e->off;
			*out_len = e->len_flags & BSORT_LEN_MASK;
			return true;
		}
	}

	/* Spilled with random-access materialized file */
	if (s->rand_file != NULL)
	{
		BsRandPos  *p = &s->rpos;

		if (forward)
		{
			if (p->idx >= s->total_rows)
			{
				p->eof = true;
				return false;
			}
			p->last_fileno = p->next_fileno;
			p->last_offset = p->next_offset;
			p->idx++;
		}
		else if (p->idx == 0)
			return false;
		else if (p->eof)
			p->eof = false;
		else if (--p->idx == 0)
		{
			p->next_fileno = 0;
			p->next_offset = 0;
			return false;
		}
		else
		{
			p->last_fileno = p->prev_fileno;
			p->last_offset = p->prev_offset;
		}
		read_random_row(s, out, out_len);
		return true;
	}

	/* Spilled sequential streaming k-way merge */
	Assert(forward);
	if (s->bound > 0 && s->emitted >= (uint64) s->bound)
		return false;
	{
		const uint8 *row;
		uint32		lf;
		uint64		k0;

		if (!heap_next_row(s, &row, &lf, &k0))
			return false;
		s->emitted++;
		*out = row;
		*out_len = lf & BSORT_LEN_MASK;
		return true;
	}
}

bool
sift_bsort_next_raw(SiftBlockSort *s, const uint8 **out, uint32 *out_len)
{
	Assert(!s->is_tuple);
	return next_row_dir(s, true, out, out_len);
}

bool
sift_bsort_get_slot(SiftBlockSort *s, bool forward, TupleTableSlot *slot)
{
	const uint8 *row;
	uint32		len;

	Assert(s->is_tuple);
	ExecClearTuple(slot);
	if (!next_row_dir(s, forward, &row, &len))
		return false;
	if (row != s->out_buf)
	{
		s->out_buf = row_buffer(s, s->out_buf, &s->out_cap, len);
		memcpy(s->out_buf, row, len);
		row = s->out_buf;
	}
	ExecStoreMinimalTuple((MinimalTuple) unconstify(uint8 *, row), slot, false);
	return true;
}

bool
sift_bsort_skip(SiftBlockSort *s, int64 n)
{
	if (n <= 0)
		return true;
	Assert(s->finished);
	if (s->tape.nruns == 0)
	{
		if (s->rpos.idx + (uint64) n > s->nrows)
		{
			s->rpos.idx = s->nrows;
			s->rpos.eof = true;
			return false;
		}
		s->rpos.idx += (uint64) n;
		return true;
	}
	for (int64 i = 0; i < n; i++)
	{
		const uint8 *row;
		uint32		len;

		CHECK_FOR_INTERRUPTS();
		if (!next_row_dir(s, true, &row, &len))
			return false;
	}
	return true;
}

void
sift_bsort_rescan(SiftBlockSort *s)
{
	Assert(s->finished);
	s->emitted = 0;
	s->rpos = (BsRandPos) {0};
	if (s->tape.nruns == 0 || s->rand_file != NULL)
		return;
	bsort_heap_free_runs(s);
	tape_rewind(&s->tape);
	heap_init_runs(s, s->tape.nruns);
}

void
sift_bsort_mark(SiftBlockSort *s)
{
	Assert(s->finished && (s->tape.nruns == 0 || s->rand_file != NULL));
	s->rmark = s->rpos;
}

void
sift_bsort_restore(SiftBlockSort *s)
{
	Assert(s->finished && (s->tape.nruns == 0 || s->rand_file != NULL));
	s->rpos = s->rmark;
}
