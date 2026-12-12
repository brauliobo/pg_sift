/*
 * bm25/runs/reader.c - the reader of a run: terms, documents and postings in order
 * the byte reader of a run file
 * the heap that orders the readers
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/cmp.h"
#include "core/limits.h"
#include "core/varint.h"
#include "bm25/runs/int.h"
#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#endif

/* Compressed readers hold one complete frame each and share the decompression input. */
int
sift_merge_fanin(Size budget)
{
	Size		available = sift_merge_reader_bytes(budget);
	Size		reader = sizeof(RunReader) + BLCKSZ;

#ifdef SIFT_HAVE_LZ4
	available -= Min(available, (Size) LZ4_compressBound(IO_BUF));
	reader += IO_BUF;
#else
	reader += BLCKSZ;
#endif
	return Max(2, TEST_KNOB(sift_test_fanin, Min(MAX_MERGE_FANIN, available / reader)));
}

Size
sift_runs_reader_mem(int nruns)
{
	return (Size) nruns * (sizeof(RunReader) + IO_BUF) + 2 * IO_BUF;
}

/* Read buffer of each of nruns readers: what the readers' share leaves after their file buffers, at most IO_BUF */
static int
reader_buf(Size budget, int nruns)
{
	return Min(IO_BUF, Max(BLCKSZ, (int) Min(sift_merge_reader_bytes(budget) / nruns, INT_MAX) - BLCKSZ - (int) sizeof(RunReader)));
}

void
io_init_write(RunIO *io, SiftRun *run, Size budget)
{
	memset(io, 0, sizeof(*io));
#ifdef SIFT_TESTING
	if (run->fileset)
		run->resident_limit = Min(run->resident_limit, (Size) sift_limit_or(run_resident_bytes, run->resident_limit));
#endif
	io->spool = run_open_write(run);
	io->cap = Min(IO_BUF, Max((Size) BLCKSZ, budget / 16));
	io->buf = palloc(io->cap);
#ifdef SIFT_HAVE_LZ4
	uint32		header[] = {RUN_LZ4_MAGIC, io->cap};

	io->lz4 = true;
	io->cbuf = palloc(LZ4_compressBound(io->cap));
	io_write(io, header, sizeof(header));
#endif
}

void
io_write(RunIO *io, const void *src, Size bytes)
{
	sift_spool_write(io->spool, src, bytes);
	io->phys_off += bytes;
}

static Size
io_read(RunIO *io, void *dst, Size bytes)
{
	Size		got = Min(bytes, sift_spool_len(io->spool) - io->phys_off);

	sift_spool_read(io->spool, dst, got);
	io->phys_off += got;
	return got;
}

#ifdef SIFT_HAVE_LZ4
static void
read_exact(RunIO *io, void *dst, Size bytes)
{
	SIFT_INVARIANT(io_read(io, dst, bytes) == bytes, "sift: truncated build run");
}
#endif

void
io_flush(RunIO *io)
{
	if (io->len == 0)
		return;
#ifdef SIFT_HAVE_LZ4
	if (io->lz4)
	{
		uint32		hdr[2];
		int			clen = LZ4_compress_default((const char *) io->buf, (char *) io->cbuf,
												  io->len, LZ4_compressBound(io->cap));

		hdr[0] = (uint32) io->len;
		if (clen > 0 && clen < io->len)
		{
			hdr[1] = (uint32) clen;
			io_write(io, hdr, sizeof(hdr));
			io_write(io, io->cbuf, clen);
		}
		else
		{
			hdr[1] = 0;			/* stored uncompressed */
			io_write(io, hdr, sizeof(hdr));
			io_write(io, io->buf, io->len);
		}
		io->off += io->len;
		io->len = 0;
		return;
	}
#endif
	io_write(io, io->buf, io->len);
	io->off += io->len;
	io->len = 0;
}

void
io_seek_phys(RunIO *io, uint64 phys_off)
{
	sift_spool_seek(io->spool, phys_off);
	io->pos = io->len = 0;
	io->phys_off = phys_off;
}

uint8
io_refill(RunIO *io)
{
#ifdef SIFT_HAVE_LZ4
	if (io->lz4)
	{
		uint32		hdr[2];
		size_t		got = io_read(io, hdr, sizeof(hdr));

		SIFT_INVARIANT(got == sizeof(hdr) && hdr[0] > 0 && hdr[0] <= (uint32) io->cap,
					   "sift: unexpected end or corrupt chunk in compressed build run");
		if (hdr[1] == 0)
		{
			read_exact(io, io->buf, hdr[0]);
		}
		else
		{
			int			dec;

			SIFT_INVARIANT(hdr[1] <= (uint32) LZ4_compressBound(io->cap), "sift: corrupt compressed build run chunk");
			read_exact(io, io->cbuf, hdr[1]);
			dec = LZ4_decompress_safe((const char *) io->cbuf, (char *) io->buf, (int) hdr[1], (int) hdr[0]);
			SIFT_INVARIANT(dec == (int) hdr[0], "sift: LZ4 decompression failed in build run");
		}
		io->len = (int) hdr[0];
		io->pos = 1;
		return io->buf[0];
	}
#endif
	if (io->slice_end)
	{
		sift_spool_seek(io->spool, io->phys_off);
		io->len = io_read(io, io->buf, Min((uint64) io->cap, io->slice_end - io->phys_off));
	}
	else
		io->len = io_read(io, io->buf, io->cap);
	io->pos = 0;
	SIFT_INVARIANT(io->len != 0, "sift: unexpected end of a build run");
	return io->buf[io->pos++];
}

/* Each sample starts a seekable frame. Only logical offsets measure how much work it represents. */
#define SAMPLE_BYTES	TEST_KNOB(sift_test_range_bytes, 65536)

void
run_sample(RunIO *io, const char *term, int len)
{
	uint64		at = io_tell(io);
	uint8		record[SIFT_MAX_TERM_BYTES + 30];
	uint8	   *p;

	if (io->nsmp > 0 && at - io->smp_at < SAMPLE_BYTES)
		return;
	if (io->lz4)
		io_flush(io);
	if (!io->samples)
		io->samples = sift_spool_budget(io->cap);
	p = sift_put_varint(record, len);
	memcpy(p, term, len);
	p = sift_put_varint(p + len, io->lz4 ? io->phys_off : at);
	p = sift_put_varint(p, at);
	sift_spool_write(io->samples, record, p - record);
	io->smp_at = at;
	io->nsmp++;
}

/* The trailer is unframed so a merge cursor can read it in small windows independent of the posting frame size. */
void
run_finish(SiftRun *run, RunIO *io)
{
	sift_phase_visit(sift_resource_id(bm25_build_partition, run_finish_visits, count));
	uint64		end = io_tell(io);

	io_varint(io, 0);
	io_flush(io);
	run->trailer = io->phys_off;
	io->lz4 = false;
	io_varint(io, io->nsmp);
	io_varint(io, end);
	io_flush(io);
	if (io->samples)
	{
		uint64		left = sift_spool_len(io->samples);

		sift_spool_rewind(io->samples);
		while (left)
		{
			Size		n = Min(left, (uint64) io->cap);

			sift_spool_read(io->samples, io->buf, n);
			io_write(io, io->buf, n);
			left -= n;
			CHECK_FOR_INTERRUPTS();
		}
		sift_spool_close(io->samples);
	}
	if (run->fileset)
	{
		run->storage = sift_spool_export(run->spool);
		run->spool = NULL;
	}
	else
		sift_spool_rewind(run->spool);
}

void
runs_reader_next_term(RunReader *rd)
{
	if (rd->sc)
	{
		const char *term;
		SiftTermInfo info;

		if (!sift_seg_cursor_term(rd->sc, &term, &rd->len, &info))
		{
			rd->len = 0;
			return;
		}
		memcpy(rd->term, term, rd->len);
		rd->df = info.df;
		rd->thaspos = (info.flags & SIFT_TERM_POS) != 0;
		return;
	}
	rd->len = io_get_varint(&rd->io);
	if (rd->len == 0)
		return;
	SIFT_INVARIANT(rd->len <= SIFT_MAX_TERM_BYTES, "sift: corrupt build run (term of %d bytes)", rd->len);
	for (int i = 0; i < rd->len; i++)
		rd->term[i] = io_byte(&rd->io);
	rd->df = io_get_varint(&rd->io);
	rd->thaspos = io_get_varint(&rd->io);
	SIFT_INVARIANT(!rd->thaspos || rd->haspos, "sift: corrupt build run (positions in a run without)");
}

int
runs_reader_cmp(Datum a, Datum b, void *arg)
{
	const RunReader *x = (const RunReader *) DatumGetPointer(a),
			   *y = (const RunReader *) DatumGetPointer(b);
	int			c = sift_term_cmp(x->term, x->len, y->term, y->len);

	/* binaryheap keeps the largest on top */
	return c ? -c : y->idx - x->idx;
}

int
runs_doc_heap_cmp(Datum a, Datum b, void *arg)
{
	const RunReader *x = (const RunReader *) DatumGetPointer(a),
			   *y = (const RunReader *) DatumGetPointer(b);

	return pg_cmp_u64(y->dkey, x->dkey);
}

/* Moves to the next doc of the run; false when it has none */
bool
runs_reader_next_doc(RunReader *rd)
{
	if (rd->sc)
	{
		const uint16 *fdl;

		if (!sift_seg_cursor_doc(rd->sc, &rd->dkey, &rd->ddl, &fdl))
			return false;
		if (fdl)
			memcpy(rd->dfdl, fdl, rd->nf * sizeof(uint16));
		return true;
	}
	if (rd->dleft == 0)
		return false;
	rd->dkey += io_get_varint(&rd->io);
	rd->ddl = io_get_varint(&rd->io);
	for (int f = 0; f < rd->nf; f++)
		rd->dfdl[f] = io_get_varint(&rd->io);
	if (rd->attr_layout)
	{
		uint8		present;

		rd->nulls = io_get_varint(&rd->io);
		present = SIFT_ATTR_INTLIKE(rd->attr_layout) & ~rd->nulls;
		for (; present; present &= present - 1)
			rd->attrs[__builtin_ctz(present)] = sift_unzigzag(io_get_varint(&rd->io));
	}
	rd->dleft--;
	return true;
}

Size
runs_post_read(void *arg, uint8 *dst, Size cap)
{
	RunReader *rd = arg;
	Size n = 0;

	while (rd->pos_left && n < cap)
	{
		uint8 c = io_byte(&rd->io);

		if (dst)
			dst[n] = c;
		n++;
		if (rd->pos_header || rd->pos_count)
			rd->pos_value |= (uint64) (c & 0x7f) << rd->pos_shift;
		if (c & 0x80)
		{
			rd->pos_shift += 7;
			SIFT_INVARIANT(rd->pos_shift < 35, "sift: invalid build run position");
			continue;
		}
		rd->pos_shift = 0;
		rd->pos_left--;
		if (rd->pos_header)
		{
			rd->pos_header = false;
			rd->pos_count = (rd->pos_value & 1) != 0;
			rd->pos_left = rd->pos_count;
		}
		else if (rd->pos_count)
		{
			rd->pos_count = false;
			rd->pos_left = rd->pos_value + 1;
		}
		rd->pos_value = 0;
	}
	return n;
}

/* A run's postings of the current term: df of a run, a segment's until its cursor ends the term (and gives back what reading it held) */
bool
runs_post_next(RunReader *rd)
{
	uint64		v;

	if (rd->sc)
	{
		const uint8 *rec;

		if (!sift_seg_cursor_posting(rd->sc, &rd->pkey, &rd->ptf, &rd->pdl, &rec, &rd->prlen))
			return false;
		rd->prec = (uint8 *) rec;
		return true;
	}
	while (rd->pos_left)
	{
		runs_post_read(rd, NULL, BLCKSZ);
		CHECK_FOR_INTERRUPTS();
	}
	if (rd->pleft == 0)
		return false;
	v = io_get_varint(&rd->io);
	rd->ptf = (v & 1) ? io_byte(&rd->io) : 1;
	rd->pkey += v >> 1;
	rd->pdl = io_get_varint(&rd->io);
	rd->prlen = 0;
	rd->pos_left = rd->pos_header = rd->thaspos;
	rd->pleft--;
	return true;
}

/* Opens the runs for reading; the docs and the positions of every run are known by then */
RunReader *
runs_open_readers(SiftRun **runs, int nruns, Size budget, bool *positions, uint64 *ndocs)
{
	RunReader  *rd = palloc0(nruns * sizeof(RunReader));
#ifdef SIFT_HAVE_LZ4
	uint8	   *compressed = NULL;
	uint32		frame_max = 0;
#endif

	*positions = true;
	*ndocs = 0;
	for (int i = 0; i < nruns; i++)
	{
		rd[i].idx = i;
		rd[i].khi = PG_UINT64_MAX;
		rd[i].io.spool = runs_run_open(runs[i]);
		io_seek_phys(&rd[i].io, 0);
#ifdef SIFT_HAVE_LZ4
		{
			uint32		magic = 0;
			size_t		got = io_read(&rd[i].io, &magic, sizeof(magic));

			if (got == sizeof(magic) && magic == RUN_LZ4_MAGIC)
			{
				uint32 frame;

				read_exact(&rd[i].io, &frame, sizeof(frame));
				SIFT_INVARIANT(frame >= BLCKSZ && frame <= IO_BUF, "sift: invalid compressed build run frame size");
				rd[i].io.lz4 = true;
				rd[i].io.cap = frame;
				rd[i].io.buf = palloc(frame);
				if (frame > frame_max)
				{
					frame_max = frame;
					SIFT_REGROW_IN(CurrentMemoryContext, compressed, LZ4_compressBound(frame_max));
				}
				rd[i].io.cbuf = compressed;
			}
			else
			{
				io_seek_phys(&rd[i].io, 0);
				rd[i].io.cap = reader_buf(budget, nruns);
				rd[i].io.buf = palloc(rd[i].io.cap);
			}
		}
#else
		rd[i].io.cap = reader_buf(budget, nruns);
		rd[i].io.buf = palloc(rd[i].io.cap);
#endif
		rd[i].dleft = io_get_varint(&rd[i].io);
		rd[i].haspos = io_get_varint(&rd[i].io);
		rd[i].nf = io_get_varint(&rd[i].io);
		rd[i].attr_layout = io_get_varint(&rd[i].io);
		SIFT_INVARIANT(rd[i].attr_layout == rd[0].attr_layout, "sift: inconsistent captured attributes in build runs");
		SIFT_INVARIANT(rd[i].nf == rd[0].nf, "sift: runs of %d and %d fields merge", rd[0].nf, rd[i].nf);
		*ndocs += rd[i].dleft;
		*positions &= rd[i].haspos;
	}
#ifdef SIFT_HAVE_LZ4
	for (int i = 0; i < nruns; i++)
		if (rd[i].io.lz4)
			rd[i].io.cbuf = compressed;
#endif
	return rd;
}
