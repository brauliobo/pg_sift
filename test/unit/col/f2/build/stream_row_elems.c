/*
 * test/unit/col/f2/build/stream_row_elems.c - col/f2/build/stream_write.c: a staged row whose array holds more elements than a granule is refused as a program limit before the writer
 * takes it, the first row of a granule included.
 */
#include "postgres.h"

#include "col/f2/build/stage_int.h"
#include "col/f2/build/stream_int.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static void
push_wide_row(void *arg)
{
	const SiftCellKind kinds[2] = {SIFT_CELL_INT, SIFT_CELL_INT};
	const int16 parent[2] = {-1, 0};
	SiftPartSpec spec = {.ncols = 2,.kinds = kinds,.parent = parent};
	uint32		estart[2] = {0, SIFT_GRANULE_ROWS + 1};
	StageColView cols[2] = {{.estart = estart}, {0}};
	StageSliceCursor cur = {.spec = &spec,.cols = cols};
	int16		groups[1] = {0};
	uint32		nelem[2] = {0};
	SiftRowBuf	rb = {.ngroups = 1,.groups = groups,.nelem = nelem};
	SiftPartStreamWriter w = {.gbuf = &rb};

	sift_part_stream_push_cursor_row(&w, &cur);
}

int
main(void)
{
	SIFT_CHECKF(!pgshim_try(push_wide_row, NULL) && pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED &&
				strstr(pgshim_errmsg, "more than 8192 elements") != NULL, "a row of 8193 elements is refused: %s", pgshim_errmsg);
	return sift_check_summary();
}
