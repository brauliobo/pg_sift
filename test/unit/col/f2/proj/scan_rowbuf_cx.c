/*
 * test/unit/col/f2/proj/scan_rowbuf_cx.c - the rows of the window a projection cursor holds (col/f2/proj/scan.c) are a row buffer made in the context of the cursor's granule,
 * not in whatever context the caller of sift_proj_cursor_next is in: a caller that resets its per-row context between calls would free the rows the cursor goes on reading. The
 * caller's context is the current one again after each call, whole granule or window alike: a window of the point decode (add_window) or a granule too small for one.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/proj/scan.c"

#define FEW_ROWS	3
#define WIN_ROWS	(PROJ_WIN_FIRST + 2)

static char cx_tokens[8];
static SiftGranuleHeader ghdr;
static int	ncx;
static MemoryContext made_in;
static int	nmade;
static int	nwinrows;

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
sift_rowbuf_add_granule_cols(SiftRowBuf *rb, const SiftGranuleView *v, const SiftPartSpec *spec, const SiftColRemap *remap, int r0, int r1, const bool *want)
{
	rb->n = r1 - r0;
}

void
sift_rowbuf_add(SiftRowBuf *rb, uint64 tid, uint32 xmin, uint32 cmin, SubTransactionId subxid, const uint8 *key, const SiftCell *cells, const SiftCell *const *elem)
{
	SIFT_CHECKF(tid == (uint64) nwinrows && cells[0].i == nwinrows, "window row %d holds tid %llu value %lld", nwinrows, (unsigned long long) tid, (long long) cells[0].i);
	nwinrows++;
	rb->n++;
}

void
sift_granule_tids_head(const SiftGranuleView *v, int w, uint64 *out)
{
	for (int i = 0; i < w; i++)
		out[i] = i;
}

int
sift_granule_tags(const SiftGranuleView *v, int col, uint8 *tag)
{
	memset(tag, 0, v->hdr->nrows);
	return 0;
}

void
sift_granule_point_ints(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull)
{
	for (int i = 0; i < nrows; i++)
	{
		out[i] = rows[i];
		isnull[i] = false;
	}
}

void
sift_row_key(const SiftPartSpec *spec, const SiftCell *cells, uint64 tid, uint8 *key)
{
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
	ghdr.nrows = gd->nrows;
	return (SiftGranuleView) {.hdr = &ghdr};
}

/* Reads the granule of one part through the cursor from caller, a context reset between calls, and checks where each buffer was made */
static void
read_from(const char *what, bool progressive, int nrows, int nbufs)
{
	static const SiftCellKind kinds[] = {SIFT_CELL_INT};
	const SiftPartSpec spec = {.ncols = 1,.kinds = kinds};
	SiftGranuleDesc dir = {.nrows = nrows,.data_len = 8};
	SiftPart	part = {.hdr.ngranules = 1};
	SiftProjRead read = {.part = &part,.dir = &dir};
	MemoryContext caller = (MemoryContext) &made_in;
	SiftProjCursor *c;
	const SiftRowBuf *rows;
	int			r,
				n = 0;

	ncx = nmade = nwinrows = 0;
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
	SIFT_CHECKF(nwinrows == (nbufs > 1 ? nrows : 0), "%s: %d rows decoded by the windows", what, nwinrows);
	SIFT_CHECKF(n == nrows && nmade == nbufs, "%s: every row of %d buffers (%d rows, %d buffers)", what, nbufs, n, nmade);
	sift_proj_cursor_close(c);
}

int
main(void)
{
	read_from("whole granule", false, FEW_ROWS, 1);
	read_from("granule under a window", true, FEW_ROWS, 1);
	read_from("windows", true, WIN_ROWS, 2);
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
const SiftDvXmaxEntry * sift_dv_find(const SiftDvGran *g, uint16 row, bool *dead) { pgshim_unreached("sift_dv_find"); }
const SiftDvGran * sift_dv_granule(const SiftDv *dv, uint32 granule) { pgshim_unreached("sift_dv_granule"); }
int sift_granule_chunk_len(const SiftGranuleView *v, int col) { pgshim_unreached("sift_granule_chunk_len"); }
const char * sift_granule_exc_payload(const SiftGranuleView *v, int col, int i, uint32 *len) { pgshim_unreached("sift_granule_exc_payload"); }
void sift_granule_ints(const SiftGranuleView *v, int col, int64 *out, bool *isnull) { pgshim_unreached("sift_granule_ints"); }
void sift_granule_point_f8(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, double *out, bool *isnull) { pgshim_unreached("sift_granule_point_f8"); }
void sift_granule_point_strs(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out) { pgshim_unreached("sift_granule_point_strs"); }
