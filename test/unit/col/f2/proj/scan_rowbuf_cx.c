/*
 * test/unit/col/f2/proj/scan_rowbuf_cx.c - the rows of the window a projection cursor holds (col/f2/proj/scan.c) are a row buffer made in the context of the cursor's granule
 * (sift_rowbuf_new_in), not in whatever context the caller of sift_proj_cursor_next is in: a caller that resets its per-row context between calls would free the rows the cursor
 * goes on reading. The buffer's context is a child of the one given, and the caller's context is the current one again after.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/rowbuf/rowbuf.c"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

static MemoryContext parent_of_buffer;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	parent_of_buffer = parent;
	return parent;
}

int
main(void)
{
	static const SiftCellKind kinds[] = {SIFT_CELL_INT, SIFT_CELL_STR};
	const SiftPartSpec spec = {.ncols = 2,.kinds = kinds};
	MemoryContext caller = (MemoryContext) &parent_of_buffer;
	MemoryContext granule = (MemoryContext) &spec;
	SiftRowBuf *rb;

	MemoryContextSwitchTo(caller);
	rb = sift_rowbuf_new_in(granule, &spec);
	SIFT_CHECKF(parent_of_buffer == granule, "the buffer is made under the granule's context");
	SIFT_CHECKF(CurrentMemoryContext == caller, "the caller's context is current again");
	SIFT_CHECK(rb->ncols == 2 && rb->n == 0);
	rb = sift_rowbuf_new(&spec);
	SIFT_CHECKF(parent_of_buffer == caller, "sift_rowbuf_new makes it under the current context");
	return sift_check_summary();
}
