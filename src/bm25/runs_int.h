/*
 * bm25/runs_int.h - shared by runs.c (the sorted runs and their merge) and inv.c (the inverted buffer).
 */
#ifndef SIFT_RUNS_INT_H
#define SIFT_RUNS_INT_H

#include "core/host.h"
#include "core/varint.h"

#include "bm25/runs.h"

#define BATCH			1024
#define IO_BUF			65536
/* Format 2.1 LZ4-compressed temp run framing: each flushed chunk is [u32 raw_len][u32 comp_len][payload] */
#define RUN_LZ4_MAGIC	0x53525A31U	/* "SRZ1" */

/*
 * What a term takes of a segment, at most: a posting 8 bytes of its blob besides its position record, a
 * dictionary entry 32 bytes besides the term (lengths, df, flags, bound; front coding is ignored).
 */
#define BLOB_POSTING_BYTES	8
#define DICT_ENTRY_BYTES	32

/* Buffered sequential IO on a run file */
typedef struct RunIO
{
	BufFile    *file;
	const uint8 *data;
	uint8	   *dest;
	Size		capacity;
	SiftRun    *out;
	uint8	   *buf;
	uint8	   *cbuf;			/* LZ4 compression/decompression staging buffer */
	int			cap;			/* of buf when reading */
	int			pos;
	int			len;
	bool		lz4;			/* true when run uses LZ4 chunk framing */
	uint64		off;			/* logical uncompressed bytes before buf (or raw file bytes when !lz4) */
	uint64		phys_off;		/* physical BufFile byte offset of current chunk */
	/* the samples of the terms of the run being written (see run_sample) */
	uint8	   *smp;
	Size		smp_len;
	Size		smp_cap;
	uint32		nsmp;
	uint64		smp_at;
} RunIO;

/* Feeds postings of one term to the posting writer in batches */
typedef struct Batch
{
	SiftPostingWriter *pw;
	RunIO	   *run;			/* a run (see spill_to) to write the postings to, instead of pw */
	SiftKey		prev;			/* ... the key of its last posting */
	int			n;
	SiftKey		keys[BATCH];
	uint8		tf[BATCH];
	uint16		dl[BATCH];
	bool		haspos;			/* the term's postings carry position records */
	uint64		termpos;		/* bytes of the position records of the term's postings so far */
	uint8	   *pos;			/* of the n postings, back to back */
	Size		poslen;
	Size		poscap;
	uint32		plen[BATCH];
} Batch;

extern SIFT_INTERNAL void io_flush(RunIO *io);
extern SIFT_INTERNAL void io_init_write(RunIO *io, SiftRun *run, uint8 *dest, Size capacity);
extern SIFT_INTERNAL void io_write(RunIO *io, const void *src, Size bytes);
extern SIFT_INTERNAL void io_seek_phys(RunIO *io, uint64 phys_off);
extern SIFT_INTERNAL uint8 io_refill(RunIO *io);

static inline void
io_put(RunIO *io, const void *p, int n)
{
	const uint8 *src = (const uint8 *) p;

	while (n > 0)
	{
		if (io->len == IO_BUF)
			io_flush(io);
		if (!io->lz4 && io->len == 0 && n > IO_BUF)
		{
			io_write(io, src, n);
			io->off += n;
			return;
		}
		{
			int			take = Min(n, IO_BUF - io->len);

			memcpy(io->buf + io->len, src, take);
			io->len += take;
			src += take;
			n -= take;
		}
	}
}

static inline void
io_varint(RunIO *io, uint64 x)
{
	if (io->len > IO_BUF - 10)
		io_flush(io);
	io->len = sift_put_varint(io->buf + io->len, x) - io->buf;
}

static inline void
io_put_attrs(RunIO *io, uint16 layout, const int64 *values, uint8 nulls)
{
	uint8		present = SIFT_ATTR_INTLIKE(layout) & ~nulls;

	io_varint(io, nulls);
	for (; present; present &= present - 1)
		io_varint(io, sift_zigzag(values[__builtin_ctz(present)]));
}

/* The offset of the next byte of a run being written */
static inline uint64
io_tell(const RunIO *io)
{
	return io->off + io->len;
}

/* runs.c */
extern SIFT_INTERNAL void run_sample(RunIO *io, const char *term, int len);
extern SIFT_INTERNAL void run_finish(SiftRun *run, RunIO *io);
extern SIFT_INTERNAL SiftRun *run_new(MemoryContext mcxt, SharedFileSet *fileset, int worker, int id);
extern SIFT_INTERNAL BufFile *run_create_file(SiftRun *run);
extern SIFT_INTERNAL void batch_flush(Batch *bt);
extern SIFT_INTERNAL void batch_put(Batch *bt, SiftKey key, uint8 tf, uint16 dl, const uint8 *rec, uint32 len);

#endif							/* SIFT_RUNS_INT_H */
