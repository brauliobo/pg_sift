/*
 * test/unit/col/f2/proj/scan_rowbuf_cx.c - the rows of the window a projection cursor holds are a row buffer made in the context of the cursor's granule,
 * not in whatever context the caller of sift_proj_cursor_next is in: a caller that resets its per-row context between calls would free the rows the cursor goes on reading. The
 * caller's context is the current one again after each call, whole granule or window alike: a window of the point decode (add_window) or a granule too small for one.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "utils/rel.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/ffi.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/preagg/v2.h"
#include "col/granule/granule.h"
#include "postgres/ffi.h"

struct SiftProjRead
{
	Relation	rel;
	SiftPart   *part;
	SiftGranuleDesc *dir;
	struct SiftDv *dv;
	uint64		marks[5];
};

#define FEW_ROWS	3
#define PROJ_WIN_FIRST	64
#define WIN_ROWS	(PROJ_WIN_FIRST + 2)

static FormData_pg_class fake_class;
static RelationData fake_rel = {.rd_rel = &fake_class};

static MemoryContext granule_cx;
static MemoryContext made_in;
static int	nmade;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	MemoryContext cx = AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);

	if (strcmp(name, "sift proj granule") == 0)
		granule_cx = cx;
	if (strcmp(name, "sift f2 rowbuf") == 0)
	{
		made_in = CurrentMemoryContext;
		nmade++;
	}
	return cx;
}

MemoryContext
sift_mem_allocset_exact_create(MemoryContext parent, const char *name)
{
	return sift_mem_allocset_create(parent, name);
}

SiftStatus
sift_r3_host_alloc_exact_cx(MemoryContext parent, const char *name, MemoryContext *out, SiftErrBuf *err)
{
	*out = sift_mem_allocset_create(parent, name);
	return SIFT_STATUS_OK;
}

/* Reads the granule of one part through the cursor from caller, a context reset between calls, and checks where each buffer was made */
static void
read_from(const char *what, bool progressive, int nrows, int nbufs)
{
	static const SiftCellKind kinds[] = {SIFT_CELL_INT};
	const SiftPartSpec spec = {.ncols = 1,.kinds = kinds};
	uint64		tids[WIN_ROWS];
	int64		vals[WIN_ROWS];
	SiftColIn	col = {.kind = SIFT_CELL_INT,.i = vals};
	SiftGranuleIn gi = {.nrows = nrows,.ncols = 1,.tid = tids,.cols = &col,.compress_alg = -1};
	SiftPartBuf gbuf = {0};
	SiftGranuleDesc gd;
	SiftSecDirEntry sec;
	SiftPart	part = {0};
	SiftProjRead read = {0};
	MemoryContext old = CurrentMemoryContext;
	MemoryContext caller = AllocSetContextCreate(old, "caller", ALLOCSET_DEFAULT_SIZES);
	SiftProjCursor *c;
	const SiftRowBuf *rows;
	int			r,
				n = 0;

	for (int i = 0; i < nrows; i++)
	{
		tids[i] = (uint64) i;
		vals[i] = i;
	}
	gd = sift_granule_encode_buf(&gbuf, &gi);
	sec = (SiftSecDirEntry) {.tag = SEC_GRANULES,.flags = SIFT_SEC_FLAG_INLINE,.off = 0,.len = gbuf.len};
	part.hdr.ngranules = 1;
	part.hdr.ncols = 1;
	part.hdr.nsec = 1;
	part.secdir = &sec;
	part.inline_payload = gbuf.data;
	part.inline_len = gbuf.len;
	read.rel = &fake_rel;
	read.part = &part;
	read.dir = &gd;

	nmade = 0;
	granule_cx = NULL;
	made_in = NULL;
	c = sift_proj_cursor_on(&read, &spec, false);
	if (progressive)
		sift_proj_cursor_progressive(c);
	MemoryContextSwitchTo(caller);
	while (sift_proj_cursor_next(c, &rows, &r))
	{
		SIFT_CHECKF(made_in == granule_cx, "%s: the rows are a buffer in the granule's context", what);
		SIFT_CHECKF(CurrentMemoryContext == caller, "%s: the caller's context is current again", what);
		SIFT_CHECKF(rows->tid[r] == (uint64) n && rows->i[0][r] == n,
					"%s: row %d holds tid %llu value %lld", what, n,
					(unsigned long long) rows->tid[r], (long long) rows->i[0][r]);
		n++;
	}
	SIFT_CHECKF(n == nrows && nmade == nbufs, "%s: every row of %d buffers (%d rows, %d buffers)", what, nbufs, n, nmade);
	MemoryContextSwitchTo(old);
	sift_proj_cursor_close(c);
	MemoryContextDelete(caller);
	sift_part_buf_free(&gbuf);
}

int
main(void)
{
	pgshim_reset();
	read_from("whole granule", false, FEW_ROWS, 1);
	read_from("granule under a window", true, FEW_ROWS, 1);
	read_from("windows", true, WIN_ROWS, 2);
	return sift_check_summary();
}
