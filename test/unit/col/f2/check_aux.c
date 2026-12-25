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

#include "col/granule/part/vers_codec.h"
#include "col/f2/check_aux.h"
#include "col/f2/daymask.h"
#include "col/f2/part/agg_totals.h"
#include "col/f2/defaults.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/lookup/raw_cube.h"
#include "col/f2/lookup/route.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/part/format.h"
#include "col/f2/point_dir.h"
#include "col/f2/preagg/sketch.h"
#include "col/f2/preagg/distinct.h"
#include "col/hll.h"
#include "col/kll.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/f2/stats.h"
#include "col/f2/mstats.h"
#include "col/f2/preagg/cell_counts.h"
#include "col/granule/part/int.h"
#include "col/granule/part/range_zone.h"
#include "col/granule/tstride.h"

static SiftGranuleDesc dir[2] = {{.nrows = 3,.data_len = 100}, {.nrows = 2,.data_len = 100,.flags = SIFT_GDESC_ALL_FROZEN}};
static const SiftKeySpec km_spec = {.ncols = 1,.key_bytes = 16,.cols = {{.kind = SIFT_KK_INT8}}};
static const uint32 dict_n[2] = {8, 0};
static const SiftAuxPart part = {.ngranules = 2,.ncols = 2,.dir = dir,.km_spec = &km_spec,.dict_n = dict_n};

/* The section is accepted as it is, and refused once mutate has changed a copy of it (of its len, or len - shrink bytes), for the reason want names when it is not NULL */
static void
expect_err(uint16 tag, const char *what, const void *sec, uint64 len, void (*mutate) (uint8 *buf), uint64 shrink, const char *want)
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
	SIFT_CHECKF(err != NULL && (want == NULL || strstr(err, want) != NULL), "%s: the corrupted section is not refused for %s: %s", what, want ? want : "any reason", err);
	free(buf);
}

static void
expect(uint16 tag, const char *what, const void *sec, uint64 len, void (*mutate) (uint8 *buf), uint64 shrink)
{
	expect_err(tag, what, sec, len, mutate, shrink, NULL);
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

/* An entry whose bytes start inside the directory */
static void
dict_off_in_table(uint8 *b)
{
	uint64		off = 8;

	memcpy(b + 8 + 8, &off, sizeof(off));
}

static void
dict_str_empty(uint8 *b)
{
	put32(b, 8 + 4, 0);
}

/* A zstd dictionary of 8 bytes: shorter than any dictionary zstd trains */
static void
dict_zstd_short(uint8 *b)
{
	uint16		nc = SIFT_DICT_PACK_NC(SIFT_DICT_KIND_ZSTD, 0);

	memcpy(b + 8 + 2, &nc, sizeof(nc));
	put32(b, 8 + 4, 8);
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

/* The section of test_preagg (legacy v2 fixed layout): header, one cube, first[3], one cell, a set of 4 bytes */
#define PA_CUBE		sizeof(SiftPreaggSecHdr)
#define PA_DIR		MAXALIGN(PA_CUBE + sizeof(SiftPreaggCubeDescV2))
#define PA_CELLS	(PA_DIR + 16)
#define PA_DIST		(PA_CELLS + sizeof(SiftPreaggGroupHdrV2) + sizeof(SiftPreaggDistRef))
#define PA_LEN		(PA_DIST + 4)

static void
preagg_dist_past(uint8 *b)
{
	SiftPreaggDistRef ref = {.off = 2,.len = 40,.mode = SIFT_PDIST_U32_LIST};

	memcpy(b + PA_CELLS + sizeof(SiftPreaggGroupHdrV2), &ref, sizeof(ref));
}

static void
preagg_first_desc(uint8 *b)
{
	put32(b, PA_DIR + 4, 2);
}

static void
preagg_set_ref(uint8 *b, SiftPreaggDistRef ref)
{
	memcpy(b + PA_CELLS + sizeof(SiftPreaggGroupHdrV2), &ref, sizeof(ref));
}

/* SIFT_PDIST_PATCHED is a flag of memory only: on disk it would send the reader to bytes of a granule it never patched */
static void
preagg_patched_on_disk(uint8 *b)
{
	preagg_set_ref(b, (SiftPreaggDistRef) {.off = 0,.len = 4,.mode = SIFT_PDIST_U32_LIST | SIFT_PDIST_PATCHED});
}

/* A set that starts in the stream and ends past the section */
static void
preagg_dist_tail_past(uint8 *b)
{
	preagg_set_ref(b, (SiftPreaggDistRef) {.off = 1,.len = 4,.mode = SIFT_PDIST_U32_LIST});
}

/* A code of the set past the 8 strings of the dictionary of its column */
static void
preagg_code_past(uint8 *b)
{
	put32(b, PA_DIST, 8);
}

/* A list of two codes that do not ascend */
static void
preagg_codes_descend(uint8 *b)
{
	preagg_set_ref(b, (SiftPreaggDistRef) {.off = 0,.len = 8,.mode = SIFT_PDIST_U32_LIST});
	put32(b, PA_DIST, 3);
	put32(b, PA_DIST + 4, 2);
}

/* A bitmap of the codes one byte long, which 8 strings make, with a bit past them: a byte is the most of 8 strings, so the bitmap is of another dictionary */
static void
preagg_bitmap_long(uint8 *b)
{
	preagg_set_ref(b, (SiftPreaggDistRef) {.off = 0,.len = 2,.mode = SIFT_PDIST_DICT_BM});
}

/* A list of 1 integer whose count says 2 */
static void
preagg_ints_count(uint8 *b)
{
	preagg_set_ref(b, (SiftPreaggDistRef) {.off = 0,.len = 4,.mode = SIFT_PDIST_I64_LIST,.count = 2});
}

static void
preagg_dim_set(uint8 *b, uint16 leaf, uint8 kind)
{
	SiftPreaggCubeDescV2 cd;

	memcpy(&cd, b + PA_CUBE, sizeof(cd));
	cd.dim_leaf[0] = leaf;
	cd.dim_kind[0] = kind;
	memcpy(b + PA_CUBE, &cd, sizeof(cd));
}

static void
preagg_dim_past(uint8 *b)
{
	preagg_dim_set(b, 2, SIFT_PDIM_INT64);
}

static void
preagg_dim_kind(uint8 *b)
{
	preagg_dim_set(b, 0, 9);
}

/* A string dimension of the column that has no dictionary */
static void
preagg_dim_no_dict(uint8 *b)
{
	preagg_dim_set(b, 1, SIFT_PDIM_DICT32);
}

/* A string dimension whose key is past the dictionary */
static void
preagg_key_past(uint8 *b)
{
	int64		k = 8;

	preagg_dim_set(b, 0, SIFT_PDIM_DICT32);
	memcpy(b + PA_CELLS + offsetof(SiftPreaggGroupHdrV2, keys), &k, sizeof(k));
}

static void
preagg_cube_set(uint8 *b, uint8 bin_meas, double c0, double c1)
{
	SiftPreaggCubeDescV2 cd;

	memcpy(&cd, b + PA_CUBE, sizeof(cd));
	cd.bin_meas = bin_meas;
	cd.bin_cut[0] = c0;
	cd.bin_cut[1] = c1;
	memcpy(b + PA_CUBE, &cd, sizeof(cd));
}

static void
preagg_bins_no_measure(uint8 *b)
{
	preagg_cube_set(b, 1, 0, 1);
}

static void
preagg_bins_nan(uint8 *b)
{
	preagg_cube_set(b, 1, NAN, 1);
}

static void
preagg_bins_descending(uint8 *b)
{
	preagg_cube_set(b, 1, 2, 1);
}

static void
test_tables(void)
{
	SiftZone	zones[4];
	SiftTidIndexEntry tix[2] = {{1, 3, 0}, {4, 5, 0}};
	uint32		ends[2] = {64, 100};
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

/* Three dictionaries, each well placed, for a part of two columns */
static void
test_dicts_over_cols(void)
{
	uint8		dicts[8 + 3 * 24 + 8] = {0};
	const char *err;

	put32(dicts, 0, 3);
	for (int i = 0; i < 3; i++)
	{
		SiftDictsEntry e = {.col = (uint16) (i % 2),.nchunks = SIFT_DICT_PACK_NC(SIFT_DICT_KIND_STR, 1),.n = 1,.off = 80,.len = 8};

		memcpy(dicts + 8 + i * sizeof(e), &e, sizeof(e));
	}
	err = sift_aux_check(&part, SEC_DICTS, dicts, sizeof(dicts));
	SIFT_CHECKF(err != NULL && strstr(err, "more entries than the part has columns") != NULL, "more dictionaries than columns are refused: %s", err);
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
	expect_err(SEC_DICTS, "dictionary inside the directory", dicts, sizeof(dicts), dict_off_in_table, 0, "lies outside its bytes");
	expect_err(SEC_DICTS, "empty string dictionary", dicts, sizeof(dicts), dict_str_empty, 0, "holds none");
	expect_err(SEC_DICTS, "short zstd dictionary", dicts, sizeof(dicts), dict_zstd_short, 0, "zstd dictionary");
	test_dicts_over_cols();
}

/* The marks of a part sorted by two columns before key_order was cut to one: checked against the sort order of the part, not of the index */
static void
test_marks_of_part_order(void)
{
	uint8		marks[sizeof(SiftKeyMarksHdr) + 2 * 2 * 24] = {0};
	SiftKeyMarksHdr mh = {.magic = SIFT_KEY_MARKS_MAGIC,.version = SIFT_KEY_MARKS_VERSION,.nkey_cols = 2,.key_bytes = 24,.ngranules = 2,.flags = SIFT_KEY_MARKS_HAS_HI};
	const SiftKeySpec two = {.ncols = 2,.key_bytes = 24,.cols = {{.kind = SIFT_KK_INT8}, {.kind = SIFT_KK_INT8,.flags = SIFT_KEY_DESC}}};
	SiftAuxPart own = part;
	const char *err;

	memcpy(marks, &mh, sizeof(mh));
	for (int g = 0; g < 4; g++)
		marks[sizeof(mh) + g * 24] = (uint8) (10 + g);
	SIFT_CHECKF(sift_aux_check(&part, SEC_KEY_MARKS, marks, sizeof(marks)) != NULL, "marks of two key columns do not open as those of one");
	own.km_spec = &two;
	err = sift_aux_check(&own, SEC_KEY_MARKS, marks, sizeof(marks));
	SIFT_CHECKF(err == NULL, "marks of the part's own two-column order are accepted: %s", err);
}

/* SEC_VERS is needed exactly when a granule with rows is neither frozen nor of one transaction */
static void
test_vers_absent(void)
{
	SiftGranuleDesc kept[2] = {{.nrows = 2,.flags = SIFT_GDESC_ALL_FROZEN}, {.nrows = 3,.flags = SIFT_GDESC_SINGLE_XACT}};
	SiftAuxPart settled = {.ngranules = 2,.ncols = 2,.dir = kept};

	SIFT_CHECKF(sift_aux_check_absent(&part, SEC_VERS) != NULL, "a part whose unfrozen granule has rows and no SEC_VERS is refused");
	SIFT_CHECKF(sift_aux_check_absent(&settled, SEC_VERS) == NULL, "frozen and single-transaction granules need no SEC_VERS");
	kept[1].flags = 0;
	kept[1].nrows = 0;
	SIFT_CHECKF(sift_aux_check_absent(&settled, SEC_VERS) == NULL, "an unfrozen granule without rows needs no SEC_VERS");
	SIFT_CHECK(sift_aux_check_absent(&part, SEC_ZONES) == NULL);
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

/* Whether the section, once mutate has set the bins of its cube, is refused for them (the bins are checked before the cube's size, which a measure more changes) */
static bool
bins_refused(const uint8 *pa, void (*mutate) (uint8 *buf))
{
	uint8	   *buf = malloc(PA_LEN);
	const char *err;
	bool		refused;

	memcpy(buf, pa, PA_LEN);
	mutate(buf);
	err = sift_aux_check(&part, SEC_PREAGG, buf, PA_LEN);
	refused = err != NULL && strstr(err, "has bins") != NULL;
	free(buf);
	return refused;
}

/* A section of one cube of one dimension and one set of distinct values over the two granules: one cell in the first */
static void
test_preagg(void)
{
	uint8		pa[PA_LEN],
				pa4[PA_LEN + 4] = {0};
	SiftPreaggSecHdr h = {.magic = SIFT_PREAGG_MAGIC,.version = SIFT_PREAGG_V2_VERSION,.ncubes = 1,.ngranules = 2,.cubes_off = PA_CUBE,.dist_off = PA_DIST};
	SiftPreaggCubeDescV2 cd = {.ndims = 1,.ndistinct = 1,.gran_dir_off = PA_DIR,.cells_off = PA_CELLS,.dim_kind = {SIFT_PDIM_INT64}};
	SiftPreaggDistRef ref = {.off = 0,.len = 4,.mode = SIFT_PDIST_U32_LIST};

	memset(pa, 0, sizeof(pa));
	memcpy(pa, &h, sizeof(h));
	memcpy(pa + PA_CUBE, &cd, sizeof(cd));
	put32(pa, PA_DIR + 4, 1);
	put32(pa, PA_DIR + 8, 1);
	memcpy(pa + PA_CELLS + sizeof(SiftPreaggGroupHdrV2), &ref, sizeof(ref));
	expect(SEC_PREAGG, "pre-aggregates sets", pa, PA_LEN, preagg_dist_past, 0);
	expect(SEC_PREAGG, "pre-aggregates first cells", pa, PA_LEN, preagg_first_desc, 0);
	expect(SEC_PREAGG, "pre-aggregates length", pa, PA_LEN, NULL, 8);
	expect_err(SEC_PREAGG, "pre-aggregates patched on disk", pa, PA_LEN, preagg_patched_on_disk, 0, "has a mode");
	expect_err(SEC_PREAGG, "pre-aggregates set tail", pa, PA_LEN, preagg_dist_tail_past, 0, "lies past their end");
	expect_err(SEC_PREAGG, "pre-aggregates bins of no measure", pa, PA_LEN, preagg_bins_no_measure, 0, "has bins");
	expect_err(SEC_PREAGG, "pre-aggregates code past the dictionary", pa, PA_LEN, preagg_code_past, 0, "inside the dictionary");
	expect_err(SEC_PREAGG, "pre-aggregates bitmap of another dictionary", pa, PA_LEN, preagg_bitmap_long, 0, "past the strings of the dictionary");
	expect_err(SEC_PREAGG, "pre-aggregates integers counted past", pa, PA_LEN, preagg_ints_count, 0, "a length its values cannot have");
	expect_err(SEC_PREAGG, "pre-aggregates dimension past the columns", pa, PA_LEN, preagg_dim_past, 0, "no column of the part");
	expect_err(SEC_PREAGG, "pre-aggregates dimension kind", pa, PA_LEN, preagg_dim_kind, 0, "no column of the part");
	expect_err(SEC_PREAGG, "pre-aggregates string dimension with no dictionary", pa, PA_LEN, preagg_dim_no_dict, 0, "no column of the part");
	expect_err(SEC_PREAGG, "pre-aggregates key past the dictionary", pa, PA_LEN, preagg_key_past, 0, "a key its dimension cannot hold");
	memcpy(pa4, pa, PA_LEN);
	expect_err(SEC_PREAGG, "pre-aggregates codes descend", pa4, sizeof(pa4), preagg_codes_descend, 0, "does not ascend");
	cd.nmeasures = 1;
	memcpy(pa + PA_CUBE, &cd, sizeof(cd));
	SIFT_CHECKF(!bins_refused(pa, preagg_bins_no_measure), "finite ascending cuts of a measure pass the check of the bins");
	SIFT_CHECKF(bins_refused(pa, preagg_bins_nan), "a NaN cut of the bins is refused");
	SIFT_CHECKF(bins_refused(pa, preagg_bins_descending), "cuts of the bins that do not ascend are refused");
}

/* A bitmap of the codes of a dictionary of 20 strings (3 bytes): hybrid compaction omits its trailing zero bytes, so a shorter one is whole; none is longer, empty or with a bit past the strings */
static void
test_preagg_bitmap(void)
{
	static const uint32 dict20[1] = {20};
	static const SiftAuxPart p20 = {.ngranules = 2,.ncols = 1,.dir = dir,.km_spec = &km_spec,.dict_n = dict20};
	static const struct
	{
		uint32		len;
		uint8		last;
		bool		ok;
	}			cases[] = {
		{1, 0xFF, true}, {2, 0xFF, true}, {3, 0x0F, true}, {0, 0, false}, {4, 0, false}, {3, 0x10, false}, {3, 0x80, false},
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		const uint64 plen = PA_DIST + cases[i].len;
		uint8	   *pa = calloc(1, Max(plen, 1));
		SiftPreaggSecHdr h = {.magic = SIFT_PREAGG_MAGIC,.version = SIFT_PREAGG_V2_VERSION,.ncubes = 1,.ngranules = 2,.cubes_off = PA_CUBE,.dist_off = PA_DIST};
		SiftPreaggCubeDescV2 cd = {.ndims = 1,.ndistinct = 1,.gran_dir_off = PA_DIR,.cells_off = PA_CELLS,.dim_kind = {SIFT_PDIM_INT64}};
		SiftPreaggDistRef ref = {.off = 0,.len = cases[i].len,.mode = SIFT_PDIST_DICT_BM};
		const char *err;

		memcpy(pa, &h, sizeof(h));
		memcpy(pa + PA_CUBE, &cd, sizeof(cd));
		put32(pa, PA_DIR + 4, 1);
		put32(pa, PA_DIR + 8, 1);
		memcpy(pa + PA_CELLS + sizeof(SiftPreaggGroupHdrV2), &ref, sizeof(ref));
		if (cases[i].len > 0)
		{
			memset(pa + PA_DIST, 0xFF, cases[i].len);
			pa[PA_DIST + cases[i].len - 1] = cases[i].last;
		}
		err = sift_aux_check(&p20, SEC_PREAGG, pa, plen);
		SIFT_CHECKF((err == NULL) == cases[i].ok, "a bitmap of %u bytes ending in 0x%02x of 20 strings: %s", cases[i].len, cases[i].last, err);
		free(pa);
	}
}

/* A schema of ncols columns sorted by sort_col: 4 bytes of header, a kind for each column (padded to 2 bytes), the sort column and its flags, then (ids) the identities 8-aligned */
#define SCHEMA_MAX	64

static uint64
schema_of(uint8 *b, uint16 ncols, uint16 sort_col, bool ids)
{
	uint16		hdr[2] = {ncols, 1 | (ids ? SIFT_SCHEMA_EXT_ATTNUM : 0)};
	uint64		off = (4 + (uint64) ncols + 1) & ~(uint64) 1;

	memset(b, 0, SCHEMA_MAX);
	memcpy(b, hdr, sizeof(hdr));
	memset(b + 4, SIFT_CELL_INT, ncols);
	memcpy(b + off, &sort_col, sizeof(sort_col));
	off += 3;
	return ids ? ((off + 7) & ~(uint64) 7) + ncols * sizeof(SiftPartColIdentity) : off;
}

/* The schema as given, cut by shrink bytes, in an exact-size heap copy: NULL when it is accepted (s->ids then points into freed bytes), else what is wrong with it */
static const char *
schema_err(uint16 ncols, uint16 sort_col, bool ids, uint64 shrink, SiftAuxSchema *s)
{
	uint8		b[SCHEMA_MAX];
	uint64		len = schema_of(b, ncols, sort_col, ids) - shrink;
	uint8	   *buf = malloc(len);
	const char *err;

	memcpy(buf, b, len);
	err = sift_aux_schema(&part, buf, len, s);
	free(buf);
	return err;
}

/* SEC_SCHEMA of a part of the two columns of the test part: a sort column past the columns of the schema or of the part (a column dropped since, or damage) is refused, never read */
static void
test_schema(void)
{
	static const struct
	{
		const char *what;
		uint16		ncols;
		uint16		sort_col;
		bool		ids;
		uint64		shrink;
		const char *want;
	}			cases[] = {
		{"a sort column past its columns", 2, 2, false, 0, "does not have"},
		{"a sort column far past its columns", 2, 0xFFFF, true, 0, "does not have"},
		{"of more columns than the part has", 3, 2, false, 0, "number of columns"},
		{"of fewer columns than the part has", 1, 0, false, 0, "number of columns"},
		{"cut in its sort flags", 2, 1, false, 1, "sort columns"},
		{"cut in its header", 2, 1, false, 6, "header"},
		{"cut in its identities", 2, 1, true, 1, "identities"},
	};
	SiftAuxSchema s;
	const char *err;

	err = schema_err(2, 1, false, 0, &s);
	SIFT_CHECKF(err == NULL && s.ncols == 2 && s.nsort == 1 && s.sort_cols[0] == 1 && s.ids == NULL, "a column index schema is read: %s", err);
	err = schema_err(2, 0, true, 0, &s);
	SIFT_CHECKF(err == NULL && s.sort_cols[0] == 0 && s.ids != NULL, "a sift_table schema is read with its identities: %s", err);
	for (int i = 0; i < lengthof(cases); i++)
	{
		err = schema_err(cases[i].ncols, cases[i].sort_col, cases[i].ids, cases[i].shrink, &s);
		SIFT_CHECKF(err != NULL && strstr(err, cases[i].want) != NULL, "a schema %s is not refused for %s: %s", cases[i].what, cases[i].want, err);
	}
	{
		uint8		b[SCHEMA_MAX];
		uint64		len = schema_of(b, 2, 1, false);
		uint16		flags = 1 | SIFT_SCHEMA_EXT_PROMO,
					npromo = 100;
		uint8	   *buf;

		memcpy(b + sizeof(uint16), &flags, sizeof(flags));
		len = (len + 7) & ~(uint64) 7;
		memcpy(b + len, &npromo, sizeof(npromo));
		len += sizeof(npromo);
		buf = memcpy(malloc(len), b, len);
		err = sift_aux_schema(&part, buf, len, &s);
		free(buf);
		SIFT_CHECKF(err != NULL && strstr(err, "promotions") != NULL, "a schema whose promotions run past it is not refused: %s", err);
	}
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
	test_marks_of_part_order();
	test_vers_absent();
	test_point();
	test_preagg();
	test_preagg_bitmap();
	test_schema();
	test_range_within();
	return sift_check_summary();
}
