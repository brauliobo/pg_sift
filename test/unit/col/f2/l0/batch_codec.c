/*
 * test/unit/col/f2/l0/batch_codec.c - col/f2/l0/batch_codec.c: a compact batch of an L0 slab gives back every cell it was written with, the kind a value of an astext leaf
 * keeps (a number or a boolean) included, and refuses a batch whose bytes end inside a value instead of reading past them.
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
run_tags_round_trip(void *arg)
{
	SiftRowBuf *rb = written_rows(),
			   *back = sift_rowbuf_new(&spec);
	StringInfo	recs[4];
	int			nrecs;

	(void) arg;
	sift_l0_encode_batches(rb, recs, &nrecs);
	SIFT_CHECKF(nrecs == 1 && (((SiftL0BatchHeader *) recs[0]->data)->flags & SIFT_L0_BATCH_ROW_COMPACT), "%d batches", nrecs);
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

int
main(void)
{
	sift_limit_eff[SIFT_LIM_f2_granule_rows] = SIFT_GRANULE_ROWS;
	sift_limit_eff[SIFT_LIM_rowbuf_rows] = ROWBUF_MAX_ROWS;
	sift_limit_eff[SIFT_LIM_rowbuf_elems] = ROWBUF_MAX_ELEMS;
	SIFT_CHECKF(pgshim_try(run_tags_round_trip, NULL), "a compact batch keeps the kinds of astext values: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(!pgshim_try(run_cut_batch, NULL) && strstr(pgshim_errmsg, "ends inside a value") != NULL, "a batch cut inside a value is refused: %s", pgshim_errmsg);
	pgshim_reset();
	return sift_check_summary();
}
