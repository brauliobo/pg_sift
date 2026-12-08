/*
 * agg/order/bsort_merge.c - external single-BufFile run I/O, bounded-memory k-way merge,
 * random-access materialized tape, and cursor operations for SiftBlockSort.
 */
#include "agg/order/bsort_int.h"

/* ---- Buffered single-BufFile run I/O ---- */

static void
wbuf_flush(SiftBlockSort *s, BufFile *f)
{
	if (s->wbuf_used == 0)
		return;
	BufFileWrite(f, s->wbuf, s->wbuf_used);
	s->wbuf_used = 0;
}

static void
wbuf_write(SiftBlockSort *s, BufFile *f, const void *data, uint32 len)
{
	if (s->wbuf == NULL)
		s->wbuf = MemoryContextAlloc(s->cx, BSORT_WRITE_BUF);
	if (len > BSORT_WRITE_BUF)
	{
		wbuf_flush(s, f);
		BufFileWrite(f, data, len);
		return;
	}
	if (s->wbuf_used + len > BSORT_WRITE_BUF)
		wbuf_flush(s, f);
	memcpy(s->wbuf + s->wbuf_used, data, len);
	s->wbuf_used += len;
}

static void
write_run_record(SiftBlockSort *s, BufFile *f, uint32 len_flags, uint64 k0, const uint8 *data)
{
	uint32		len = len_flags & BSORT_LEN_MASK;

	wbuf_write(s, f, &len_flags, sizeof(len_flags));
	wbuf_write(s, f, &k0, sizeof(k0));
	if (len > 0)
		wbuf_write(s, f, data, len);
}

void
bsort_spill_current_run(SiftBlockSort *s)
{
	MemoryContext old;
	BsRun		run;
	uint64		emit_n;

	if (s->nrows == 0)
		return;
	bsort_sort_in_memory(s);
	emit_n = (s->bound > 0 && s->nrows > (uint64) s->bound) ? (uint64) s->bound : s->nrows;

	old = MemoryContextSwitchTo(s->cx);
	if (s->spill_file == NULL)
		s->spill_file = BufFileCreateTemp(false);
	wbuf_flush(s, s->spill_file);
	BufFileTell(s->spill_file, &run.fileno, &run.offset);
	run.nrows = emit_n;
	run.bytes = 0;
	for (uint64 i = 0; i < emit_n; i++)
	{
		const BsEntry *e = &s->entries[i];
		uint32		len = e->len_flags & BSORT_LEN_MASK;

		write_run_record(s, s->spill_file, e->len_flags, e->k0, s->arena + e->off);
		run.bytes += BSORT_RUN_HDR_BYTES + len;
	}
	wbuf_flush(s, s->spill_file);
	if (s->nruns == s->runs_cap)
	{
		const Size bytes = sift_alloc_grow(s->runs_cap * sizeof(BsRun), Max(s->nruns + 1, 16U) * sizeof(BsRun),
										  "block sort run directory");

		s->runs = s->runs ? repalloc(s->runs, bytes) : palloc(bytes);
		s->runs_cap = bytes / sizeof(BsRun);
	}
	s->runs[s->nruns++] = run;
	s->spilled_bytes += run.bytes;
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

	if (s->bound <= 0 || s->nruns > 0 || s->nrows < (uint64) s->bound * 2 || (uint64) s->bound > 2000000)
		return false;
	bsort_sort_in_memory(s);
	keep = (uint64) s->bound;
	for (uint64 i = 0; i < keep; i++)
		need += MAXALIGN(s->entries[i].len_flags & BSORT_LEN_MASK);
	if (need + keep * sizeof(BsEntry) > (s->budget * 3) / 4)
		return false;
	/* MEM[MEM-AGG-25]: compacted Top-K block buffer strictly within 3/4 of budget */
	new_arena = MemoryContextAlloc(s->cx, Max(need, (uint64) BSORT_INIT_ARENA));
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
mrun_fill(BsMergeRun *r)
{
	uint32		want = (uint32) Min((uint64) r->buf_cap, r->rem_bytes);

	r->buf_pos = 0;
	if (want == 0)
	{
		r->buf_len = 0;
		return;
	}
	if (BufFileSeek(r->file, r->fileno, r->pos, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek external block sort run")));
	BufFileReadExact(r->file, r->buf, want);
	BufFileTell(r->file, &r->fileno, &r->pos);
	r->rem_bytes -= want;
	r->buf_len = want;
}

static void
mrun_read_bytes(BsMergeRun *r, void *dst, uint32 n)
{
	uint8	   *out = dst;

	while (n > 0)
	{
		uint32		avail = r->buf_len - r->buf_pos;

		if (avail == 0)
		{
			mrun_fill(r);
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

static bool
mrun_advance(SiftBlockSort *s, BsMergeRun *r)
{
	uint32		len;

	if (r->rem_rows == 0)
	{
		r->active = false;
		return false;
	}
	r->rem_rows--;
	mrun_read_bytes(r, &r->cur_len_flags, sizeof(r->cur_len_flags));
	mrun_read_bytes(r, &r->cur_k0, sizeof(r->cur_k0));
	len = r->cur_len_flags & BSORT_LEN_MASK;
	if (len > r->cur_cap)
	{
		uint32		ncap = Max(len, 256);

		/* check-memory: allow single external-merge row buffer bounded by row length */
		r->cur_row = r->cur_row ? repalloc(r->cur_row, ncap) : MemoryContextAlloc(s->cx, ncap);
		r->cur_cap = ncap;
	}
	if (len > 0)
		mrun_read_bytes(r, r->cur_row, len);
	r->active = true;
	return true;
}

static inline int
mrun_cmp(SiftBlockSort *s, uint32 ia, uint32 ib)
{
	const BsMergeRun *a = &s->mruns[ia];
	const BsMergeRun *b = &s->mruns[ib];
	int			c = bsort_compare_rows(s, a->cur_row, a->cur_len_flags, a->cur_k0,
									   b->cur_row, b->cur_len_flags, b->cur_k0);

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

void
bsort_heap_init_runs(SiftBlockSort *s, BufFile *file, const BsRun *runs, uint32 nruns)
{
	uint32		rbuf_sz = (uint32) Min((uint64) BSORT_READ_BUF_MAX,
									   Max((uint64) BSORT_READ_BUF_MIN, s->budget / Max(nruns * 2, 1)));
	MemoryContext old = MemoryContextSwitchTo(s->cx);

	s->mruns = palloc0(nruns * sizeof(BsMergeRun));
	s->nmruns = nruns;
	s->heap = palloc(nruns * sizeof(uint32));
	s->heap_n = 0;
	s->heap_pop_pending = false;
	for (uint32 i = 0; i < nruns; i++)
	{
		BsMergeRun *r = &s->mruns[i];

		r->file = file;
		r->start_fileno = runs[i].fileno;
		r->start_offset = runs[i].offset;
		r->fileno = runs[i].fileno;
		r->pos = runs[i].offset;
		r->rem_rows = runs[i].nrows;
		r->rem_bytes = runs[i].bytes;
		r->buf_cap = rbuf_sz;
		r->buf = palloc(rbuf_sz);
		if (mrun_advance(s, r))
			s->heap[s->heap_n++] = i;
	}
	for (uint32 i = s->heap_n / 2; i > 0; i--)
		heap_sift_down(s, i - 1);
	MemoryContextSwitchTo(old);
}

void
bsort_heap_free_runs(SiftBlockSort *s)
{
	if (s->mruns == NULL)
		return;
	for (uint32 i = 0; i < s->nmruns; i++)
	{
		if (s->mruns[i].buf != NULL)
			pfree(s->mruns[i].buf);
		if (s->mruns[i].cur_row != NULL)
			pfree(s->mruns[i].cur_row);
	}
	pfree(s->mruns);
	pfree(s->heap);
	s->mruns = NULL;
	s->nmruns = 0;
	s->heap = NULL;
	s->heap_n = 0;
	s->heap_pop_pending = false;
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
	s->heap_top_run = s->heap[0];
	s->heap_pop_pending = true;
	*out = s->mruns[s->heap_top_run].cur_row;
	*out_len_flags = s->mruns[s->heap_top_run].cur_len_flags;
	*out_k0 = s->mruns[s->heap_top_run].cur_k0;
	return true;
}

/* Collapse runs into fewer runs when fan-in would exceed budget */
void
bsort_multipass_reduce_runs(SiftBlockSort *s)
{
	uint32		max_fan = (uint32) Max(4, Min((uint64) 256, s->budget / (BSORT_READ_BUF_MIN * 2)));

	while (s->nruns > max_fan)
	{
		MemoryContext old = MemoryContextSwitchTo(s->cx);
		BufFile    *dst_file = BufFileCreateTemp(false);
		uint32		new_cap = (s->nruns + max_fan - 1) / max_fan;
		BsRun	   *new_runs = palloc(new_cap * sizeof(BsRun));
		uint32		new_n = 0;

		for (uint32 base = 0; base < s->nruns; base += max_fan)
		{
			uint32		batch = Min(max_fan, s->nruns - base);
			BsRun		out_run;
			const uint8 *row;
			uint32		lf;
			uint64		k0;

			wbuf_flush(s, dst_file);
			BufFileTell(dst_file, &out_run.fileno, &out_run.offset);
			out_run.nrows = 0;
			out_run.bytes = 0;
			bsort_heap_init_runs(s, s->spill_file, &s->runs[base], batch);
			while (heap_next_row(s, &row, &lf, &k0))
			{
				if (s->bound > 0 && out_run.nrows >= (uint64) s->bound)
					break;
				CHECK_FOR_INTERRUPTS();
				write_run_record(s, dst_file, lf, k0, row);
				out_run.nrows++;
				out_run.bytes += BSORT_RUN_HDR_BYTES + (lf & BSORT_LEN_MASK);
			}
			wbuf_flush(s, dst_file);
			bsort_heap_free_runs(s);
			new_runs[new_n++] = out_run;
			s->spilled_bytes += out_run.bytes;
		}
		BufFileClose(s->spill_file);
		pfree(s->runs);
		s->spill_file = dst_file;
		s->runs = new_runs;
		s->nruns = new_n;
		s->runs_cap = new_cap;
		MemoryContextSwitchTo(old);
	}
}

/* Materialize merged stream into a bidirectional random-access BufFile: [prev_fn][prev_off][len][data] */
void
bsort_materialize_random_file(SiftBlockSort *s)
{
	MemoryContext old = MemoryContextSwitchTo(s->cx);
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
		wbuf_flush(s, rf);
		BufFileTell(rf, &cur_fn, &cur_off);
		hdr.prev_fileno = (int32) prev_fn;
		hdr.len = len;
		hdr.prev_offset = (int64) prev_off;
		wbuf_write(s, rf, &hdr, sizeof(hdr));
		if (len > 0)
			wbuf_write(s, rf, row, len);
		prev_fn = cur_fn;
		prev_off = cur_off;
		count++;
	}
	wbuf_flush(s, rf);
	bsort_heap_free_runs(s);
	BufFileClose(s->spill_file);
	s->spill_file = NULL;
	s->rand_file = rf;
	s->total_rows = count;
	s->rpos = (BsRandPos) {0};
	s->rmark = (BsRandPos) {0};
	MemoryContextSwitchTo(old);
}

/* ---- Read, Skip, Rescan, Mark/Restore ---- */

static uint8 *
ensure_out_buf(SiftBlockSort *s, uint32 len)
{
	if (len > s->out_cap)
	{
		uint32		ncap = Max(len, 256);

		/* check-memory: allow single aligned output row copy buffer bounded by row length */
		s->out_buf = s->out_buf ? repalloc(s->out_buf, ncap) : MemoryContextAlloc(s->cx, ncap);
		s->out_cap = ncap;
	}
	return s->out_buf;
}

static bool
read_rand_at(SiftBlockSort *s, int fileno, off_t offset, BsRandHdr *hdr, uint32 *out_len)
{
	uint8	   *buf;

	if (BufFileSeek(s->rand_file, fileno, offset, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek random-access block sort file")));
	BufFileReadExact(s->rand_file, hdr, sizeof(*hdr));
	buf = ensure_out_buf(s, hdr->len);
	if (hdr->len > 0)
		BufFileReadExact(s->rand_file, buf, hdr->len);
	*out_len = hdr->len;
	return true;
}

static bool
next_row_dir(SiftBlockSort *s, bool forward, const uint8 **out, uint32 *out_len)
{
	Assert(s->finished);
	if (s->bound == 0 || s->total_rows == 0)
		return false;

	/* Fast path: sorted entirely in memory */
	if (s->nruns == 0)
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
		BsRandHdr	hdr;

		if (forward)
		{
			if (s->rpos.idx >= s->total_rows)
			{
				s->rpos.eof = true;
				return false;
			}
			s->rpos.last_fileno = s->rpos.next_fileno;
			s->rpos.last_offset = s->rpos.next_offset;
			read_rand_at(s, s->rpos.next_fileno, s->rpos.next_offset, &hdr, out_len);
			BufFileTell(s->rand_file, &s->rpos.next_fileno, &s->rpos.next_offset);
			s->rpos.idx++;
			*out = s->out_buf;
			return true;
		}
		if (s->rpos.idx == 0)
			return false;
		if (s->rpos.eof)
		{
			s->rpos.eof = false;
			read_rand_at(s, s->rpos.last_fileno, s->rpos.last_offset, &hdr, out_len);
			BufFileTell(s->rand_file, &s->rpos.next_fileno, &s->rpos.next_offset);
			*out = s->out_buf;
			return true;
		}
		if (--s->rpos.idx == 0)
		{
			s->rpos.next_fileno = 0;
			s->rpos.next_offset = 0;
			return false;
		}
		if (BufFileSeek(s->rand_file, s->rpos.last_fileno, s->rpos.last_offset, SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek backward in block sort file")));
		BufFileReadExact(s->rand_file, &hdr, sizeof(hdr));
		s->rpos.last_fileno = hdr.prev_fileno;
		s->rpos.last_offset = (off_t) hdr.prev_offset;
		read_rand_at(s, s->rpos.last_fileno, s->rpos.last_offset, &hdr, out_len);
		BufFileTell(s->rand_file, &s->rpos.next_fileno, &s->rpos.next_offset);
		*out = s->out_buf;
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
		uint8	   *dst = ensure_out_buf(s, len);

		memcpy(dst, row, len);
		row = dst;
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
	if (s->nruns == 0)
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
	if (s->nruns == 0 || s->rand_file != NULL)
		return;
	bsort_heap_free_runs(s);
	bsort_heap_init_runs(s, s->spill_file, s->runs, s->nruns);
}

void
sift_bsort_mark(SiftBlockSort *s)
{
	Assert(s->finished && (s->nruns == 0 || s->rand_file != NULL));
	s->rmark = s->rpos;
}

void
sift_bsort_restore(SiftBlockSort *s)
{
	Assert(s->finished && (s->nruns == 0 || s->rand_file != NULL));
	s->rpos = s->rmark;
}
