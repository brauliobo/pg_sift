/*
 * test/unit/col/f2/l0/batch_codec.c - col/f2/l0/batch_codec.c: a compact batch of an L0 slab gives back every cell it was written with, the kind a value of an astext leaf
 * keeps (a number or a boolean) included, and refuses a batch whose bytes end inside a value instead of reading past them. Rows whose strings and payloads, in one column or
 * in all of them, are too wide for a record laid in one allocation are refused (false: the rows go to a part) from their lengths alone, before a string of them is read.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include <sys/mman.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/rowbuf/rowbuf.c"
#include "col/f2/l0/batch_codec.c"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

StringInfo
makeStringInfo(void)
{
	StringInfo	s = palloc(sizeof(StringInfoData));

	initStringInfo(s);
	return s;
}

#define PAGE	4096

static const SiftCellKind kinds[] = {SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CELL_F8};
static const uint16 sort_cols[] = {0};
static const SiftPartSpec spec = {.ncols = lengthof(kinds),.kinds = kinds,.nsort = 1,.sort_cols = sort_cols};

/* The cells of row r: its key, an astext leaf whose value is of the kind tags[r], a double */
static const uint8 tags[] = {0, SIFT_COLTAG_NUMBER, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL};
static const char *const texts[] = {"p", "42", "true", NULL};

static SiftRowBuf *
written_rows(void)
{
	SiftRowBuf *rb = sift_rowbuf_new(&spec);

	for (int r = 0; r < lengthof(tags); r++)
	{
		SiftCell	cells[3] = {{.i = r},
								{.isnull = texts[r] == NULL,.tag = tags[r],.s = texts[r],.slen = texts[r] != NULL ? strlen(texts[r]) : 0},
								{.f = r + 0.5}};
		uint8		key[SIFT_BOUND_BYTES];

		sift_row_key(&spec, cells, r + 1, key);
		sift_rowbuf_add(rb, r + 1, 7, 0, 0, key, cells, NULL);
	}
	return rb;
}

static void
check_tids(const SiftRowBuf *rb, const SiftPartSpec *layout, StringInfo record)
{
	uint64		tids[SIFT_L0_MICRO_MIN];

	sift_l0_batch_tids(NULL, (const SiftL0BatchHeader *) record->data, layout, tids);
	for (int r = 0; r < rb->n; r++)
		SIFT_CHECKF(tids[r] == rb->tid[r], "row %d has the original address", r);
}

static void
run_array_tids(void *arg)
{
	const SiftCellKind types[] = {SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CELL_INT, SIFT_CELL_STR};
	const int16 parents[] = {-1, -1, -1, 2, 1, 1};
	const SiftPartSpec layout = {.ncols = lengthof(types),.kinds = types,.nsort = 1,.sort_cols = sort_cols,.parent = parents};
	SiftRowBuf *rb = sift_rowbuf_new(&layout);
	StringInfo	recs[4];
	int			nrecs;

	(void) arg;
	for (int r = 0; r < 4; r++)
	{
		SiftCell	cells[6] = {{.i = r}, {.i = r % 3}, {.i = 2 - r % 3}};
		SiftCell	nums[2] = {{.i = r}, {.isnull = true}};
		SiftCell	strs[2] = {{.s = "one",.slen = 3}, {.s = "two",.slen = 3}};
		const SiftCell *elements[] = {NULL, NULL, NULL, strs, nums, strs};
		uint8		key[SIFT_BOUND_BYTES];

		sift_row_key(&layout, cells, 12 - r, key);
		sift_rowbuf_add(rb, 12 - r, 7, 0, 0, key, cells, elements);
	}
	SIFT_CHECK(sift_l0_encode_batches(rb, recs, &nrecs));
	SIFT_CHECK(nrecs == 1);
	check_tids(rb, &layout, recs[0]);
}

static void
run_tags_round_trip(void *arg)
{
	SiftRowBuf *rb = written_rows(),
			   *back = sift_rowbuf_new(&spec);
	StringInfo	recs[4];
	int			nrecs;

	(void) arg;
	sift_l0_encode_batches(rb, recs, &nrecs);
	SIFT_CHECKF(nrecs == 1 && (((SiftL0BatchHeader *) recs[0]->data)->flags & SIFT_L0_BATCH_ROW_COMPACT), "%d batches", nrecs);
	check_tids(rb, &spec, recs[0]);
	sift_l0_decode_batch(NULL, back, &spec, (const SiftL0BatchHeader *) recs[0]->data, 0);
	SIFT_CHECKF(back->n == lengthof(tags), "%d rows read back", back->n);
	for (int r = 0; r < back->n; r++)
	{
		SiftCell	c = sift_rowbuf_cell(back, 1, r);

		SIFT_CHECKF(c.tag == tags[r] && c.isnull == (texts[r] == NULL), "row %d: tag %u null %d", r, c.tag, c.isnull);
		SIFT_CHECKF(c.isnull || (c.slen == strlen(texts[r]) && memcmp(c.s, texts[r], c.slen) == 0), "row %d: the text", r);
		SIFT_CHECKF(sift_rowbuf_cell(back, 2, r).f == r + 0.5, "row %d: the double", r);
	}
}

/* The batch cut inside the double of its last row, its last byte the last before a page no read may reach */
static void
run_cut_batch(void *arg)
{
	SiftRowBuf *rb = written_rows(),
			   *back = sift_rowbuf_new(&spec);
	StringInfo	recs[4];
	int			nrecs;
	uint32		cut;
	char	   *pages;
	SiftL0BatchHeader *b;

	(void) arg;
	rb->n = 1;
	sift_l0_encode_batches(rb, recs, &nrecs);
	cut = SIFT_L0_COMPACT_HDR + sizeof(uint64) + 1 + 1 + 1 + strlen(texts[0]) + 4;
	SIFT_CHECKF(cut % 8 == 0, "the cut batch ends at %u", cut);
	pages = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	SIFT_CHECK(pages != MAP_FAILED && mprotect(pages + PAGE, PAGE, PROT_NONE) == 0);
	b = memcpy(pages + PAGE - cut, recs[0]->data, cut);
	b->bytes = cut;
	sift_l0_decode_batch(NULL, back, &spec, b, 0);
}

static const SiftCellKind wide_kinds[] = {SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CELL_STR};
static const SiftPartSpec wide_spec = {.ncols = lengthof(wide_kinds),.kinds = wide_kinds,.nsort = 1,.sort_cols = sort_cols};

#define MIB			(UINT32_C(1) << 20)
#define NEAR_GIB	UINT32_C(1073741800)
#define NEAR_WIDE	((uint32) (MaxAllocSize / 256 * 255 - 65536 - 1))

/* The lengths a row claims: of the strings of columns 1 and 2, and of the payload of the tag of column 2 (0: those of a small row) */
typedef struct WideRow
{
	uint32		s1,
				s2,
				xp2;
} WideRow;

typedef struct WideCase
{
	const char *name;
	int			nrows;
	WideRow		wide[2];
	int			made;			/* the batches made before the wide one */
} WideCase;

static const WideCase wide_cases[] = {
	{"one row of a near 1 GiB string", 1, {{NEAR_GIB}}, 0},
	{"two rows of 600 MiB", 2, {{600 * MIB}, {600 * MIB}}, 0},
	{"16 rows, a small one then one of a near 1 GiB string", SIFT_L0_COMPACT_ROWS, {{0}, {NEAR_GIB}}, 1},
	{"16 rows, 600 MiB in each of two columns", SIFT_L0_COMPACT_ROWS, {{600 * MIB, 600 * MIB}}, 0},
	{"16 rows, a near-wide string and 5 MiB in another column", SIFT_L0_COMPACT_ROWS, {{NEAR_WIDE, 5 * MIB}}, 0},
	{"16 rows, a near-wide string and a 5 MiB payload in another column", SIFT_L0_COMPACT_ROWS, {{NEAR_WIDE, 0, 5 * MIB}}, 0},
	{"16 rows, a near-wide string and a 5 MiB payload in one column", SIFT_L0_COMPACT_ROWS, {{0, NEAR_WIDE, 5 * MIB}}, 0},
	{"two rows, a near-wide string and a 5 MiB payload", 2, {{NEAR_WIDE, 0, 5 * MIB}}, 0},
	{"one row, a string and payload whose lengths wrap 32 bits", 1, {{0, UINT32_MAX - 10, 100}}, 0},
};

/* Rows of one statement, small but for the lengths k->wide claims for its first rows: the strings stay one byte, so a batch that reads one past it fails under ASan */
static SiftRowBuf *
wide_rows(const WideCase *k)
{
	SiftRowBuf *rb = sift_rowbuf_new(&wide_spec);

	for (int r = 0; r < k->nrows; r++)
	{
		bool		xp = r < lengthof(k->wide) && k->wide[r].xp2 > 0;
		SiftCell	cells[3] = {{.i = r}, {.s = "a",.slen = 1}, {.s = "b",.slen = 1,.tag = xp ? SIFT_COLTAG_NUMBER : 0,.xp = "x",.xplen = xp ? 1 : 0}};
		uint8		key[SIFT_BOUND_BYTES];

		sift_row_key(&wide_spec, cells, r + 1, key);
		sift_rowbuf_add(rb, r + 1, 7, 0, 0, key, cells, NULL);
	}
	for (int r = 0; r < Min(k->nrows, lengthof(k->wide)); r++)
	{
		rb->slen[1][r] = Max(k->wide[r].s1, 1);
		rb->slen[2][r] = Max(k->wide[r].s2, 1);
		if (k->wide[r].xp2 > 0)
			rb->xplen[2][r] = k->wide[r].xp2;
	}
	return rb;
}

static void
run_wide_refused(void *arg)
{
	const WideCase *k = arg;
	SiftRowBuf *rb = wide_rows(k);
	StringInfo	recs[SIFT_L0_COMPACT_ROWS + 1];
	int			nrecs;

	SIFT_CHECKF(!sift_l0_encode_batches(rb, recs, &nrecs) && nrecs == k->made, "%s: refused after %d batches", k->name, nrecs);
}

/* 16 small rows are one batch of a granule, read back whole */
static void
run_granule_round_trip(void *arg)
{
	const WideCase k = {"small", SIFT_L0_COMPACT_ROWS};
	SiftRowBuf *rb = wide_rows(&k),
			   *back = sift_rowbuf_new(&wide_spec);
	StringInfo	recs[SIFT_L0_COMPACT_ROWS + 1];
	int			nrecs;

	(void) arg;
	SIFT_CHECK(sift_l0_encode_batches(rb, recs, &nrecs));
	SIFT_CHECKF(nrecs == 1 && !(((SiftL0BatchHeader *) recs[0]->data)->flags & SIFT_L0_BATCH_ROW_COMPACT), "%d batches", nrecs);
	check_tids(rb, &wide_spec, recs[0]);
	sift_l0_decode_batch(NULL, back, &wide_spec, (const SiftL0BatchHeader *) recs[0]->data, 0);
	SIFT_CHECKF(back->n == SIFT_L0_COMPACT_ROWS, "%d rows read back", back->n);
	for (int r = 0; r < back->n; r++)
		SIFT_CHECKF(back->tid[r] == (uint64) r + 1 && back->slen[1][r] == 1 && back->s[1][r][0] == 'a', "row %d", r);
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_f2_granule_rows] = SIFT_GRANULE_ROWS;
	sift_limit_eff[SIFT_LIM_rowbuf_rows] = ROWBUF_MAX_ROWS;
	sift_limit_eff[SIFT_LIM_rowbuf_elems] = ROWBUF_MAX_ELEMS;
	SIFT_CHECKF(pgshim_try(run_tags_round_trip, NULL), "a compact batch keeps the kinds of astext values: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_array_tids, NULL), "addresses skip empty and interleaved element columns: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(!pgshim_try(run_cut_batch, NULL) && strstr(pgshim_errmsg, "ends inside a value") != NULL, "a batch cut inside a value is refused: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_granule_round_trip, NULL), "16 small rows are a granule read back: %s", pgshim_errmsg);
	pgshim_reset();
	for (int i = 0; i < lengthof(wide_cases); i++)
	{
		SIFT_CHECKF(pgshim_try(run_wide_refused, (void *) &wide_cases[i]), "%s: %s", wide_cases[i].name, pgshim_errmsg);
		pgshim_reset();
	}
	return sift_check_summary();
}
