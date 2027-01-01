/*
 * test/unit/bm25/bitmap_seek_lim.c - an AND or an AND NOT whose limited seek (sift_seek_eq) gives up on a group that comes out empty answers the
 * next seek of that group with nothing, not with the empty group it left behind, and an OR over it (one that seeks its kids by a heap) never
 * reads that group as one of its own.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/query/query.h"

void
sift_codec_corrupt(const char *what)
{
	ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED), errmsg("corrupt codec: %s", what)));
}

static uint8_t *
encode(const sift_tid *tids, int n, size_t *len)
{
	sift_enc_opts opts = {.kind = SIFT_GROUPED, .ctype = SIFT_CT_BITMAP};
	uint8_t    *blob;

	*len = sift_encode(tids, NULL, NULL, n, &opts, NULL);
	blob = palloc0(*len + 64);
	sift_encode(tids, NULL, NULL, n, &opts, blob);
	return blob;
}

/* a holds offsets 1 of groups 0 and 1; b holds offset b_off1 of group 0's page and offset b_off2 of group 1's page */
static void
seek_twice(bool andnot, uint16 b_off0, uint16 b_off1)
{
	sift_tid	ta[2] = {SIFT_TID(0, 1), SIFT_TID(SIFT_GROUP_PAGES, 1)},
				tb[2] = {SIFT_TID(0, b_off0), SIFT_TID(SIFT_GROUP_PAGES, b_off1)};
	size_t		la,
				lb;
	uint8_t    *ba = encode(ta, 2, &la),
			   *bb = encode(tb, 2, &lb);
	sift_cur	ka,
				kb,
				op;
	sift_cur   *kids[2] = {&ka, &kb};

	sift_cur_blob(&ka, ba, la, palloc0(SIFT_CUR_BUF));
	sift_cur_blob(&kb, bb, lb, palloc0(SIFT_CUR_BUF));
	if (andnot)
		sift_cur_andnot(&op, kids, palloc0(SIFT_CUR_BUF));
	else
		sift_cur_and(&op, kids, 2, palloc0(SIFT_CUR_BUF));
	SIFT_CHECKF(sift_seek_eq(&op, 0) != NULL, "%s: group 0 has a posting", andnot ? "andnot" : "and");
	SIFT_CHECKF(sift_seek_eq(&op, 1) == NULL, "%s: group 1 is empty", andnot ? "andnot" : "and");
	SIFT_CHECKF(sift_seek_eq(&op, 1) == NULL, "%s: group 1 is empty on a second seek", andnot ? "andnot" : "and");
	SIFT_CHECKF(sift_next(&op) == NULL, "%s: nothing follows group 0", andnot ? "andnot" : "and");
}

/* Past SIFT_OR_HEAP_MIN kids an OR keeps them in a heap on the group each holds */
#define FILLERS		SIFT_OR_HEAP_MIN

/* The OR of the AND (or AND NOT) of seek_twice and FILLERS terms of group 3 only: group 1 is empty, on every seek */
static void
or_wrapped(bool andnot, uint16 b_off0, uint16 b_off1)
{
	const char *what = andnot ? "or(andnot)" : "or(and)";
	sift_tid	ta[2] = {SIFT_TID(0, 1), SIFT_TID(SIFT_GROUP_PAGES, 1)},
				tb[2] = {SIFT_TID(0, b_off0), SIFT_TID(SIFT_GROUP_PAGES, b_off1)},
				tf = SIFT_TID(3 * SIFT_GROUP_PAGES, 1);
	size_t		la,
				lb,
				lf;
	uint8_t    *ba = encode(ta, 2, &la),
			   *bb = encode(tb, 2, &lb),
			   *bf = encode(&tf, 1, &lf);
	sift_cur	ka,
				kb,
				op,
				fill[FILLERS],
				or;
	sift_cur   *kids[2] = {&ka, &kb},
			   *orkids[FILLERS + 1] = {&op},
			   *heap[FILLERS + 1];
	const sift_grp *g;

	sift_cur_blob(&ka, ba, la, palloc0(SIFT_CUR_BUF));
	sift_cur_blob(&kb, bb, lb, palloc0(SIFT_CUR_BUF));
	if (andnot)
		sift_cur_andnot(&op, kids, palloc0(SIFT_CUR_BUF));
	else
		sift_cur_and(&op, kids, 2, palloc0(SIFT_CUR_BUF));
	for (int i = 0; i < FILLERS; i++)
	{
		sift_cur_blob(&fill[i], bf, lf, palloc0(SIFT_CUR_BUF));
		orkids[i + 1] = &fill[i];
	}
	sift_cur_or(&or, orkids, FILLERS + 1, palloc0(SIFT_CUR_BUF));
	sift_cur_or_heap(&or, heap);
	SIFT_CHECKF(sift_seek_eq(&or, 0) != NULL, "%s: group 0 has a posting", what);
	SIFT_CHECKF(sift_seek_eq(&or, 1) == NULL, "%s: group 1 is empty", what);
	SIFT_CHECKF(sift_seek_eq(&or, 1) == NULL, "%s: group 1 is empty on a second seek", what);
	g = sift_seek_eq(&or, 3);
	SIFT_CHECKF(g != NULL && sift_kern_scalar.count_mask(g, NULL) == 1, "%s: group 3 holds the one posting of the terms", what);
	SIFT_CHECKF(sift_next(&or) == NULL, "%s: nothing follows group 3", what);
}

static void
check_seek_lim(void *arg)
{
	seek_twice(false, 1, 2);
	seek_twice(true, 2, 1);
	or_wrapped(false, 1, 2);
	or_wrapped(true, 2, 1);
}

int
main(void)
{
	sift_init();
	SIFT_CHECKF(pgshim_try(check_seek_lim, NULL), "seek failed: %s", pgshim_errmsg);
	return sift_check_summary();
}
