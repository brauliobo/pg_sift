/*
 * test/unit/col/f2/check_aux.c - the validators sift.check() runs on the auxiliary sections of a part (col/f2/check_aux.c): each accepts a well formed section and names
 * what is wrong with one corrupted in a length, an offset, a count or a granule, a row or a column it names; under ASan/UBSan none reads past the bytes it is given.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/check_aux.c"

static SiftGranuleDesc dir[2] = {{.nrows = 3,.data_len = 100}, {.nrows = 2,.data_len = 100,.flags = SIFT_GDESC_ALL_FROZEN}};
static const SiftKeySpec km_spec = {.ncols = 1,.key_bytes = 16,.cols = {{.kind = SIFT_KK_INT8}}};
static const SiftAuxPart part = {.ngranules = 2,.ncols = 2,.dir = dir,.km_spec = &km_spec};

/* The section is accepted as it is, and refused once mutate has changed a copy of it (of its len, or len - shrink bytes) */
static void
expect(uint16 tag, const char *what, const void *sec, uint64 len, void (*mutate) (uint8 *buf), uint64 shrink)
{
	/* an exact-size heap copy, so that a read past the section is a sanitizer finding */
	uint8	   *buf = malloc(Max(len, 1));
	const char *err;

	memcpy(buf, sec, len);
	err = sift_aux_check(&part, tag, buf, len);
	SIFT_CHECKF(err == NULL, "%s: a well formed section is refused: %s", what, err);
	if (mutate != NULL)
		mutate(buf);
	err = sift_aux_check(&part, tag, buf, len - shrink);
	SIFT_CHECKF(err != NULL, "%s: the corrupted section is accepted", what);
	free(buf);
}

static void
put32(uint8 *b, uint64 off, uint32 v)
{
	memcpy(b + off, &v, 4);
}

static void
tid_min_above_max(uint8 *b)
{
	memset(b, 0xFF, 8);
}

static void
tid_end_past(uint8 *b)
{
	put32(b, 4, 101);
}

static void
exc_granule_out(uint8 *b)
{
	put32(b, 16, 2);
}

static void
exc_descending(uint8 *b)
{
	put32(b, 0, 1);
	put32(b, 16, 0);
}

static void
tstride_desc(uint8 *b)
{
	put32(b, 8 + 4, 4);
}

static void
stats_other_ng(uint8 *b)
{
	put32(b, 8, 3);
}

static void
marks_descending(uint8 *b)
{
	b[sizeof(SiftKeyMarksHdr) + 32] = 0;
}

static void
dict_past_end(uint8 *b)
{
	memset(b + 8 + 8, 0xFF, 8);
}

static void
dict_count_huge(uint8 *b)
{
	put32(b, 0, 0xFFFFFFFFU);
}

static void
point_row_out(uint8 *b)
{
	put32(b, sizeof(SiftPointHdr) + sizeof(SiftPointCol) + 12, 3);
}

static void
point_version(uint8 *b)
{
	b[4] = 9;
}

/* The section of test_preagg: header, one cube, first[3], one cell, a set of 4 bytes */
#define PA_CUBE		sizeof(SiftPreaggSecHdr)
#define PA_DIR		MAXALIGN(PA_CUBE + sizeof(SiftPreaggCubeDesc))
#define PA_CELLS	(PA_DIR + 16)
#define PA_DIST		(PA_CELLS + sizeof(SiftPreaggGroupHdr) + sizeof(SiftPreaggDistRef))
#define PA_LEN		(PA_DIST + 4)

static void
preagg_dist_past(uint8 *b)
{
	SiftPreaggDistRef ref = {.off = 2,.len = 40,.mode = SIFT_PDIST_U32_LIST};

	memcpy(b + PA_CELLS + sizeof(SiftPreaggGroupHdr), &ref, sizeof(ref));
}

static void
preagg_first_desc(uint8 *b)
{
	put32(b, PA_DIR + 4, 2);
}

static void
test_tables(void)
{
	SiftZone	zones[4];
	SiftTidIndexEntry tix[2] = {{1, 3, 0}, {4, 5, 0}};
	uint32		ends[2] = {50, 100};
	SiftRowVer	vers[3] = {{0}};
	SiftVariantExcSummary excs[2] = {{.granule = 0,.col = 1}, {.granule = 1,.col = 0}};
	SiftRangeZone rz[2] = {{.granule = 0,.col = 0}, {.granule = 1,.col = 1}};

	memset(zones, 0, sizeof(zones));
	expect(SEC_ZONES, "zones", zones, sizeof(zones), NULL, sizeof(SiftZone));
	expect(SEC_TID_INDEX, "tid index", tix, sizeof(tix), tid_min_above_max, 0);
	expect(SEC_TID_OFFSETS, "tid offsets", ends, sizeof(ends), tid_end_past, 0);
	expect(SEC_VERS, "versions", vers, sizeof(vers), NULL, sizeof(SiftRowVer));
	expect(SEC_VARIANT_EXC, "variant exceptions", excs, sizeof(excs), exc_granule_out, 0);
	expect(SEC_VARIANT_EXC, "variant exceptions order", excs, sizeof(excs), exc_descending, 0);
	expect(SEC_RANGE_ZONES, "range zones", rz, sizeof(rz), NULL, 1);
}

static void
test_headers(void)
{
	uint8		ts[8 + 16 + 3 * 16] = {0};
	uint8		stats[256] = {0};
	SiftColStatsHdr sh = {.magic = SIFT_COL_STATS_MAGIC,.version = SIFT_COL_STATS_VERSION,.ncols = 2,.ngranules = 2};
	uint64		slen = sift_col_stats_size(2, false);
	uint8		marks[sizeof(SiftKeyMarksHdr) + 2 * 2 * 16] = {0};
	SiftKeyMarksHdr mh = {.magic = SIFT_KEY_MARKS_MAGIC,.version = SIFT_KEY_MARKS_VERSION,.nkey_cols = 1,.key_bytes = 16,.ngranules = 2,.flags = SIFT_KEY_MARKS_HAS_HI};
	SiftAuxPart no_key = part;
	uint8		dicts[8 + 24 + 8] = {0};
	SiftDictsEntry de = {.col = 1,.nchunks = SIFT_DICT_PACK_NC(SIFT_DICT_KIND_STR, 1),.n = 1,.off = 32,.len = 8};

	put32(ts, 0, 2);
	put32(ts, 4, 3);
	put32(ts, 8, 0);
	put32(ts, 12, 1);
	put32(ts, 16, 3);
	expect(SEC_GRANULE_TSTRIDE, "time strides", ts, sizeof(ts), tstride_desc, 0);

	memcpy(stats, &sh, sizeof(sh));
	expect(SEC_COL_STATS, "column statistics", stats, slen, stats_other_ng, 0);

	memcpy(marks, &mh, sizeof(mh));
	for (int g = 0; g < 4; g++)
		marks[sizeof(mh) + g * 16] = (uint8) (10 + g);
	expect(SEC_KEY_MARKS, "key marks", marks, sizeof(marks), marks_descending, 0);
	no_key.km_spec = NULL;
	SIFT_CHECKF(sift_aux_check(&no_key, SEC_KEY_MARKS, marks, sizeof(marks)) != NULL, "key marks without a key of the index are refused");

	put32(dicts, 0, 1);
	memcpy(dicts + 8, &de, sizeof(de));
	expect(SEC_DICTS, "dictionaries", dicts, sizeof(dicts), dict_past_end, 0);
	expect(SEC_DICTS, "dictionary count", dicts, sizeof(dicts), dict_count_huge, 0);
}

static void
test_point(void)
{
	uint8		pt[sizeof(SiftPointHdr) + sizeof(SiftPointCol) + 3 * 4 + 2 * 4] = {0};
	SiftPointHdr h = {.magic = SIFT_POINT_MAGIC,.version = SIFT_POINT_VERSION,.ncols = 1};
	SiftPointCol c = {.nleaves = 1,.log2_buckets = 1,.nentries = 2};
	uint64		at = sizeof(h) + sizeof(c);

	c.off_buckets = (uint32) at;
	c.off_entries = (uint32) at + 12;
	memcpy(pt, &h, sizeof(h));
	memcpy(pt + sizeof(h), &c, sizeof(c));
	put32(pt, at, 0);
	put32(pt, at + 4, 1);
	put32(pt, at + 8, 2);
	put32(pt, at + 12, 2);
	put32(pt, at + 16, (1U << SIFT_POINT_ROW_BITS) | 1);
	expect(SEC_POINT, "point directory row", pt, sizeof(pt), point_row_out, 0);
	expect(SEC_POINT, "point directory version", pt, sizeof(pt), point_version, 0);
	expect(SEC_POINT, "point directory length", pt, sizeof(pt), NULL, 4);
}

/* A section of one cube of one dimension and one set of distinct values over the two granules: one cell in the first */
static void
test_preagg(void)
{
	uint8		pa[PA_LEN];
	SiftPreaggSecHdr h = {.magic = SIFT_PREAGG_MAGIC,.version = SIFT_PREAGG_VERSION,.ncubes = 1,.ngranules = 2,.cubes_off = PA_CUBE,.dist_off = PA_DIST};
	SiftPreaggCubeDesc cd = {.ndims = 1,.ndistinct = 1,.gran_dir_off = PA_DIR,.cells_off = PA_CELLS};
	SiftPreaggDistRef ref = {.off = 0,.len = 4,.mode = SIFT_PDIST_U32_LIST};

	memset(pa, 0, sizeof(pa));
	memcpy(pa, &h, sizeof(h));
	memcpy(pa + PA_CUBE, &cd, sizeof(cd));
	put32(pa, PA_DIR + 4, 1);
	put32(pa, PA_DIR + 8, 1);
	memcpy(pa + PA_CELLS + sizeof(SiftPreaggGroupHdr), &ref, sizeof(ref));
	expect(SEC_PREAGG, "pre-aggregates sets", pa, PA_LEN, preagg_dist_past, 0);
	expect(SEC_PREAGG, "pre-aggregates first cells", pa, PA_LEN, preagg_first_desc, 0);
	expect(SEC_PREAGG, "pre-aggregates length", pa, PA_LEN, NULL, 8);
}

static void
test_range_within(void)
{
	SIFT_CHECK(sift_range_within(4, 6, 10) && sift_range_within(10, 0, 10));
	SIFT_CHECKF(!sift_range_within(UINT64_MAX, 2, 10) && !sift_range_within(8, UINT64_MAX - 4, 10) && !sift_range_within(11, 0, 10),
				"an offset and a length whose sum wraps are not within");
	SIFT_CHECK(sift_aux_checked(SEC_ZONES) && !sift_aux_checked(SEC_GRANULES));
}

int
main(void)
{
	test_tables();
	test_headers();
	test_point();
	test_preagg();
	test_range_within();
	return sift_check_summary();
}
