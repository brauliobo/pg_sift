/*
 * test/unit/col/f2/wide_visit.c - top-level wide/tag visitors (sift_rowbuf_visit_top_tag and sift_granule_visit_wide) skip element child columns
 * (sift_rowbuf_is_child / SIFT_CHUNK_ELEMS), respect column/row bounds, and support early stop.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "col/f2/rowbuf/rowbuf.h"
#include "col/granule/granule.h"
#include "col/f2/store/store.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/unit/col/granule/fixture.h"

typedef struct Hit
{
	int			col;
	int			row;
	char		tag;
	char		pay[16];
} Hit;

typedef struct HitLog
{
	Hit			items[16];
	int			n;
	int			stop_after;
} HitLog;

static void
rb_visit_cb(const SiftRowBuf *rb, int col, int row, void *arg)
{
	HitLog	   *log = arg;

	if (log->n < (int) lengthof(log->items))
		log->items[log->n++] = (Hit) {.col = col,.row = row,.tag = (char) rb->tag[col][row]};
}

static void
test_rowbuf_visit_top_tag(void)
{
	enum { NROWS = 200 };
	uint8	   *c0_tag = calloc(NROWS, 1);
	uint8	   *child_tag = calloc(1, 1);	/* ecap=1 while n=200: any row-indexed read is OOB under ASan */
	uint8	   *c2_tag = calloc(NROWS, 1);
	uint8	   *tags[3] = {c0_tag, child_tag, c2_tag};
	int16		parent[3] = {-1, 0, -1};
	SiftRowBuf	rb = {.ncols = 3,.n = NROWS,.tag = tags,.parent = parent};
	SiftRowBuf	no_tags = {.ncols = 3,.n = NROWS,.tag = NULL,.parent = parent};
	HitLog		log = {0};

	c0_tag[5] = SIFT_COLTAG_WIDE_BLOB;
	c0_tag[10] = SIFT_F2_TAG_WIDE_RAW;
	c2_tag[199] = SIFT_COLTAG_WIDE_BLOB;

	sift_rowbuf_visit_top_tag(&rb, SIFT_COLTAG_WIDE_BLOB, 0, rb.n, rb_visit_cb, &log);
	SIFT_CHECKF(log.n == 2 && log.items[0].col == 0 && log.items[0].row == 5 && log.items[1].col == 2 && log.items[1].row == 199,
				"wide blob visitor skipped child column and found (0,5) and (2,199), got n=%d", log.n);

	log.n = 0;
	sift_rowbuf_visit_top_tag(&rb, SIFT_COLTAG_WIDE_BLOB, 5, 6, rb_visit_cb, &log);
	SIFT_CHECKF(log.n == 1 && log.items[0].col == 0 && log.items[0].row == 5, "row slice [5,6) found (0,5), got n=%d", log.n);

	log.n = 0;
	sift_rowbuf_visit_top_tag(&rb, SIFT_F2_TAG_WIDE_RAW, 0, rb.n, rb_visit_cb, &log);
	SIFT_CHECKF(log.n == 1 && log.items[0].col == 0 && log.items[0].row == 10, "wide raw visitor found (0,10), got n=%d", log.n);

	log.n = 0;
	sift_rowbuf_visit_top_tag(&no_tags, SIFT_COLTAG_WIDE_BLOB, 0, no_tags.n, rb_visit_cb, &log);
	SIFT_CHECKF(log.n == 0, "NULL tag table yields zero visits");

	free(c0_tag);
	free(child_tag);
	free(c2_tag);
}

static bool
gran_visit_cb(const SiftGranuleView *v pg_attribute_unused(), int col, uint16 row, const char *ref, uint32 len, void *arg)
{
	HitLog	   *log = arg;
	Hit		   *h;

	if (log->n < (int) lengthof(log->items))
	{
		h = &log->items[log->n++];
		*h = (Hit) {.col = col,.row = row};
		if (ref != NULL && len < sizeof(h->pay))
		{
			memcpy(h->pay, ref, len);
			h->pay[len] = '\0';
		}
	}
	return log->stop_after > 0 && log->n >= log->stop_after;
}

static void
test_granule_visit_wide(void)
{
	enum { NROWS = 128 };
	uint64		tids[NROWS];
	int64		list_len[NROWS] = {1};
	bool		list_null[NROWS] = {false};
	uint32		eoff[NROWS + 1];
	const char *child_s[1] = {NULL};
	uint32		child_slen[1] = {0};
	bool		child_null[1] = {true};
	uint8		child_tag[1] = {SIFT_COLTAG_WIDE_BLOB};
	const char *child_xpay[1] = {"child-ref"};
	uint32		child_xplen[1] = {9};
	const char *top_s[NROWS];
	uint32		top_slen[NROWS];
	bool		top_null[NROWS];
	uint8		top_tag[NROWS];
	const char *top_xpay[NROWS];
	uint32		top_xplen[NROWS];
	SiftColIn	cols[3];
	SiftGranuleIn in;
	StringInfoData out;
	SiftGranuleDesc desc;
	SiftGranuleView v;
	HitLog		log = {0};
	bool		filter[3] = {true, true, false};

	for (int r = 0; r < NROWS; r++)
	{
		tids[r] = ((uint64) 1 << 16) | (r + 1);
		eoff[r] = r == 0 ? 0 : 1;
		top_s[r] = "plain";
		top_slen[r] = 5;
		top_null[r] = false;
		top_tag[r] = 0;
		top_xpay[r] = NULL;
		top_xplen[r] = 0;
	}
	eoff[NROWS] = 1;
	top_null[3] = true;
	top_tag[3] = SIFT_COLTAG_WIDE_BLOB;
	top_xpay[3] = "ref-a";
	top_xplen[3] = 5;
	top_null[100] = true;
	top_tag[100] = SIFT_COLTAG_WIDE_BLOB;
	top_xpay[100] = "ref-b";
	top_xplen[100] = 5;

	cols[0] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = list_len,.isnull = list_null,.hint = SIFT_CHINT_LIST,.eoff = eoff};
	cols[1] = (SiftColIn) {.kind = SIFT_CELL_STR,.s = child_s,.slen = child_slen,.isnull = child_null,.tag = child_tag,
		.xpay = child_xpay,.xplen = child_xplen,.group1 = 1};
	cols[2] = (SiftColIn) {.kind = SIFT_CELL_STR,.s = top_s,.slen = top_slen,.isnull = top_null,.tag = top_tag,
		.xpay = top_xpay,.xplen = top_xplen};
	in = (SiftGranuleIn) {.nrows = NROWS,.ncols = 3,.tid = tids,.cols = cols,.tier = SIFT_TIER_HOT_L0};

	initStringInfo(&out);
	desc = sift_granule_encode(&out, &in);
	v = sift_granule_open(granule_fixture_rel(), out.data, out.len, &desc);
	SIFT_CHECK((v.hdr->chunks[2].flags & SIFT_CHUNK_ELEMS) != 0);

	SIFT_CHECK(!sift_granule_visit_wide(&v, 0, 3, NULL, 0, NROWS, gran_visit_cb, &log));
	SIFT_CHECKF(log.n == 2 && log.items[0].col == 2 && log.items[0].row == 3 && strcmp(log.items[0].pay, "ref-a") == 0 &&
				log.items[1].col == 2 && log.items[1].row == 100 && strcmp(log.items[1].pay, "ref-b") == 0,
				"granule visitor skipped SIFT_CHUNK_ELEMS and found top-level wide cells, got n=%d", log.n);

	log = (HitLog) {0};
	SIFT_CHECK(!sift_granule_visit_wide(&v, 0, 3, filter, 0, NROWS, gran_visit_cb, &log));
	SIFT_CHECKF(log.n == 0, "column filter skips col 2 and SIFT_CHUNK_ELEMS skips col 1 even when filter[1]=true, got n=%d", log.n);

	log = (HitLog) {0};
	SIFT_CHECK(!sift_granule_visit_wide(&v, 0, 3, NULL, 4, 101, gran_visit_cb, &log));
	SIFT_CHECKF(log.n == 1 && log.items[0].col == 2 && log.items[0].row == 100, "row slice [4,101) found (2,100), got n=%d", log.n);

	log = (HitLog) {.stop_after = 1};
	SIFT_CHECK(sift_granule_visit_wide(&v, 0, 3, NULL, 0, NROWS, gran_visit_cb, &log));
	SIFT_CHECKF(log.n == 1 && log.items[0].col == 2 && log.items[0].row == 3, "early stop returned true at (2,3), got n=%d", log.n);
}

int
main(void)
{
	granule_fixture_init();
	test_rowbuf_visit_top_tag();
	test_granule_visit_wide();
	return sift_check_summary();
}
