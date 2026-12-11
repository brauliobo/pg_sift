/*
 * A position record past 512 MB grows the inverted buffer's chunk and is read from a run in bounded pieces.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/inv.c"
#include "bm25/runs/reader.c"

#define FULL	(MaxAllocSize / 2 + 1)

static PosChunk pc;

static void
chunk(void *arg)
{
	chunk_put(&pc, 7);
}

static void
record(void *arg)
{
	uint8 bytes[BLCKSZ] = {1};
	uint8 out[3];
	RunReader rd = {.io = {.buf = bytes, .len = sizeof(bytes)}, .pos_left = 1, .pos_header = true};

	sift_put_varint(bytes + 1, FULL);
	SIFT_CHECKF(runs_post_read(&rd, out, sizeof(out)) == sizeof(out), "the first chunk holds its header");
	SIFT_CHECKF(runs_post_read(&rd, out, sizeof(out)) == sizeof(out), "the next chunk finishes the count");
	SIFT_CHECKF(rd.pos_left > FULL - sizeof(out), "the reader keeps the remaining position count");
	SIFT_CHECKF(runs_post_read(&rd, NULL, sizeof(out)) == sizeof(out), "the reader can skip bounded chunks");
}

int
main(void)
{
	pc = (PosChunk) {.buf = palloc(FULL),.len = FULL,.cap = FULL};
	SIFT_CHECKF(pgshim_try(chunk, NULL), "a chunk of %zu bytes failed to grow: %s", (size_t) FULL, pgshim_errmsg);
	SIFT_CHECKF(pc.len == FULL + 1 && pc.buf[FULL] == 7, "the chunk holds %zu bytes", pc.len);
	pfree(pc.buf);
	SIFT_CHECKF(pgshim_try(record, NULL), "the position stream failed: %s", pgshim_errmsg);
	return sift_check_summary();
}
