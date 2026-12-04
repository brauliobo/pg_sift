/*
 * test/unit/col/f2/proj/scan_rowbuf_cx.c - the rows of the window a projection cursor holds (col/f2/proj/scan.c) are a row buffer made in the context of the cursor's granule,
 * not in whatever context the caller of sift_proj_cursor_next is in: a caller that resets its per-row context between calls would free the rows the cursor goes on reading. The
 * caller's context is the current one again after each call, whole granule or window alike.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/proj/scan.c"

#define NROWS	3

static char cx_tokens[8];
static int	ncx;
static MemoryContext made_in;
static int	nmade;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	SIFT_CHECK(ncx < (int) sizeof(cx_tokens));
	return (MemoryContext) &cx_tokens[ncx++];
}

SiftRowBuf *
sift_rowbuf_new(const SiftPartSpec *spec)
{
	made_in = CurrentMemoryContext;
	nmade++;
	return palloc0(sizeof(SiftRowBuf));
}

void
sift_rowbuf_add_granule_rows(SiftRowBuf *rb, const SiftGranuleView *v, const SiftPartSpec *spec, int r0, int r1, const bool *want)
{
	rb->n = r1 - r0;
}

void
sift_rowbuf_free(SiftRowBuf *rb)
{
	pfree(rb);
}

void
sift_part_read_granule_into(Relation rel, const SiftPart *part, uint32 g, const bool *want, const SiftGranuleDesc *gd, char *rec)
{
}

SiftGranuleView
sift_granule_open_part(Relation rel, const SiftPart *part, const char *rec, uint32 len, const SiftGranuleDesc *gd)
{
	return (SiftGranuleView) {0};
}

/* Reads the granule of one part through the cursor from caller, a context reset between calls, and checks where each buffer was made */
static void
read_from(const char *what, bool progressive)
{
	static const SiftCellKind kinds[] = {SIFT_CELL_INT};
	const SiftPartSpec spec = {.ncols = 1,.kinds = kinds};
	SiftGranuleDesc dir = {.nrows = NROWS,.data_len = 8};
	SiftPart	part = {.hdr.ngranules = 1};
	SiftProjRead read = {.part = &part,.dir = &dir};
	MemoryContext caller = (MemoryContext) &made_in;
	SiftProjCursor *c;
	const SiftRowBuf *rows;
	int			r,
				n = 0;

	ncx = nmade = 0;
	c = sift_proj_cursor_on(&read, &spec, false);
	if (progressive)
		sift_proj_cursor_progressive(c);
	MemoryContextSwitchTo(caller);
	while (sift_proj_cursor_next(c, &rows, &r))
	{
		SIFT_CHECKF(made_in == c->gcx, "%s: the rows are a buffer in the granule's context", what);
		SIFT_CHECKF(CurrentMemoryContext == caller, "%s: the caller's context is current again", what);
		n++;
	}
	SIFT_CHECKF(n == NROWS && nmade == 1, "%s: every row of one buffer (%d rows, %d buffers)", what, n, nmade);
	sift_proj_cursor_close(c);
}

int
main(void)
{
	read_from("whole granule", false);
	read_from("window", true);
	return sift_check_summary();
}
