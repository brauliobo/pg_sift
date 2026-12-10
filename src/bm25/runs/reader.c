/*
 * bm25/runs/reader.c - the reader of a run: terms, documents and postings in order
 * the byte reader of a run file
 * the heap that orders the readers
 */
#include "core/host.h"
#include "core/cmp.h"
#include "core/varint.h"
#include "bm25/runs/int.h"
#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#endif

/* Compressed readers hold one complete frame each and share the decompression input. */
int
sift_merge_fanin(Size budget)
{
	Size		available = budget / 2;
	Size		reader = sizeof(RunReader) + BLCKSZ;

#ifdef SIFT_HAVE_LZ4
	available -= Min(available, (Size) LZ4_compressBound(IO_BUF));
	reader += IO_BUF;
#else
	reader += BLCKSZ;
#endif
	return Max(2, TEST_KNOB(sift_test_fanin, Min(MAX_MERGE_FANIN, available / reader)));
}

/* Read buffer of each of nruns readers: what half the budget leaves after their file buffers, at most IO_BUF */
static int
reader_buf(Size budget, int nruns)
{
	return Min(IO_BUF, Max(BLCKSZ, (int) Min(budget / 2 / nruns, INT_MAX) - BLCKSZ - (int) sizeof(RunReader)));
}

void
io_init_write(RunIO *io, SiftRun *run, uint8 *dest, Size capacity)
{
	memset(io, 0, sizeof(*io));
	io->out = run;
	io->dest = dest;
	io->capacity = capacity;
	io->buf = palloc(IO_BUF);
#ifdef SIFT_HAVE_LZ4
	uint32		magic = RUN_LZ4_MAGIC;

	io->lz4 = true;
	io->cbuf = palloc(LZ4_compressBound(IO_BUF));
	io_write(io, &magic, sizeof(magic));
#endif
}

void
io_write(RunIO *io, const void *src, Size bytes)
{
	if (io->file == NULL && bytes <= io->capacity - io->phys_off)
		memcpy(io->dest + io->phys_off, src, bytes);
	else
	{
		if (io->file == NULL)
		{
			io->file = run_create_file(io->out);
			if (io->phys_off)
				BufFileWrite(io->file, io->dest, io->phys_off);
		}
		BufFileWrite(io->file, (void *) src, bytes);
	}
	io->phys_off += bytes;
}

static Size
io_read(RunIO *io, void *dst, Size bytes)
{
	Size		got;

	if (io->data)
	{
		got = Min(bytes, io->capacity - io->phys_off);
		memcpy(dst, io->data + io->phys_off, got);
	}
	else
		got = BufFileRead(io->file, dst, bytes);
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
												  io->len, LZ4_compressBound(IO_BUF));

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
	SIFT_INVARIANT(io->data ? phys_off <= io->capacity : BufFileSeek(io->file, 0, (off_t) phys_off, SEEK_SET) == 0,
				   "sift: could not seek in a build run");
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

		SIFT_INVARIANT(got == sizeof(hdr) && hdr[0] > 0 && hdr[0] <= IO_BUF,
					   "sift: unexpected end or corrupt chunk in compressed build run");
		if (hdr[1] == 0)
		{
			read_exact(io, io->buf, hdr[0]);
		}
		else
		{
			int			dec;

			SIFT_INVARIANT(hdr[1] <= (uint32) LZ4_compressBound(IO_BUF), "sift: corrupt compressed build run chunk");
			read_exact(io, io->cbuf, hdr[1]);
			dec = LZ4_decompress_safe((const char *) io->cbuf, (char *) io->buf, (int) hdr[1], (int) hdr[0]);
			SIFT_INVARIANT(dec == (int) hdr[0], "sift: LZ4 decompression failed in build run");
		}
		io->len = (int) hdr[0];
		io->pos = 1;
		return io->buf[0];
	}
#endif
	io->len = io_read(io, io->buf, io->cap);
	io->pos = 0;
	SIFT_INVARIANT(io->len != 0, "sift: unexpected end of a build run");
	return io->buf[io->pos++];
}

/*
 * A run ends with a varint 0 (no more terms), then the samples of its terms: varint number of samples, varint offset of the 0, and
 * for each sample varint length, the term, varint offset of its record (plus logical offset when compressed). A sample is taken at the
 * first term and once SAMPLE_BYTES of the run passed since the last one.
 */
#define SAMPLE_BYTES	TEST_KNOB(sift_test_range_bytes, 65536)

void
run_sample(RunIO *io, const char *term, int len)
{
	uint64		at = io_tell(io),
				phys;
	uint8	   *p;

	if (io->nsmp > 0 && at - io->smp_at < SAMPLE_BYTES)
		return;
	if (io->lz4)
		io_flush(io);
	phys = io->lz4 ? io->phys_off : at;
	if (io->smp_len + len + 3 * 10 > io->smp_cap)
	{
		io->smp_cap = Max(4096, io->smp_cap * 2);
		SIFT_REGROW(io->smp, io->smp_cap);
	}
	p = sift_put_varint(io->smp + io->smp_len, len);
	memcpy(p, term, len);
	p = sift_put_varint(p + len, phys);
	if (io->lz4)
		p = sift_put_varint(p, at);
	io->smp_len = p - io->smp;
	io->smp_at = at;
	io->nsmp++;
}

/* Writes the end of the run: no more terms, the samples */
void
run_finish(SiftRun *run, RunIO *io)
{
	uint64		end = io_tell(io);

	io_varint(io, 0);
	if (io->lz4)
		io_flush(io);
	run->trailer = io->lz4 ? io->phys_off : io_tell(io);
	io_varint(io, io->nsmp);
	io_varint(io, end);
	if (io->smp_len > 0)
		io_put(io, io->smp, io->smp_len);
	io_flush(io);
	if (io->file == NULL)
	{
		run->data = io->dest;
		run->bytes = io->phys_off;
	}
	if (io->smp)
		pfree(io->smp);
	io->smp = NULL;
	io->smp_len = io->smp_cap = 0;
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

static inline void
record_put(RunReader *rd, uint8 c)
{
	if (rd->prlen == rd->prcap)
	{
		rd->prcap = Max(256, rd->prcap * 2);
		SIFT_REGROW_HUGE_IN(CurrentMemoryContext, rd->prec, rd->prcap);
	}
	rd->prec[rd->prlen++] = c;
}

static inline uint32
record_varint(RunReader *rd)
{
	uint32		x = 0;

	for (int s = 0;; s += 7)
	{
		uint8		c = io_byte(&rd->io);

		record_put(rd, c);
		x |= (uint32) (c & 0x7f) << s;
		if (!(c & 0x80))
			return x;
	}
}

/* The position record of the current posting (see bm25/analyze/analyze.h) into rd->prec */
static void
read_record(RunReader *rd)
{
	if (record_varint(rd) & 1)
	{
		uint32		n = record_varint(rd);

		for (uint32 i = 0; i <= n; i++)
			record_varint(rd);
	}
}

/* A run's postings of the current term */
bool
runs_post_next(RunReader *rd)
{
	uint64		v;

	if (rd->pleft == 0)
		return false;
	if (rd->sc)
	{
		const uint8 *rec;

		if (!sift_seg_cursor_posting(rd->sc, &rd->pkey, &rd->ptf, &rd->pdl, &rec, &rd->prlen))
			return false;
		rd->prec = (uint8 *) rec;
		rd->pleft--;
		return true;
	}
	v = io_get_varint(&rd->io);
	rd->ptf = (v & 1) ? io_byte(&rd->io) : 1;
	rd->pkey += v >> 1;
	rd->pdl = io_get_varint(&rd->io);
	rd->prlen = 0;
	if (rd->thaspos)
		read_record(rd);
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
#endif

	*positions = true;
	*ndocs = 0;
	for (int i = 0; i < nruns; i++)
	{
		rd[i].idx = i;
		rd[i].io.data = runs[i]->data;
		rd[i].io.capacity = runs[i]->bytes;
		if (runs[i]->data == NULL)
			rd[i].io.file = runs_run_open(runs[i]);
		io_seek_phys(&rd[i].io, 0);
#ifdef SIFT_HAVE_LZ4
		{
			uint32		magic = 0;
			size_t		got = io_read(&rd[i].io, &magic, sizeof(magic));

			if (got == sizeof(magic) && magic == RUN_LZ4_MAGIC)
			{
				rd[i].io.lz4 = true;
				rd[i].io.cap = IO_BUF;
				rd[i].io.buf = palloc(IO_BUF);
				if (compressed == NULL)
					compressed = palloc(LZ4_compressBound(IO_BUF));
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
	return rd;
}
