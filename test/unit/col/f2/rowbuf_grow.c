/*
 * test/unit/col/f2/rowbuf_grow.c - a row buffer (col/f2/rowbuf/rowbuf.c) refuses the rows and the elements one allocation of its arrays does not hold, with a limit that says how to stay
 * under it: no array asks for more than 1 GB (the 40 bytes of the key of a row reach it at 26.8 million rows), and the count of the elements of a group does not wrap past 2^32. The
 * elements of a column a part was written before (remap phys < 0) get the missing cell, as the rows of such a column do. A buffer that got no row holds arrays of none, which a
 * reader copies as it copies any (the fold of pending deletes past an empty slab copied a null array).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/rowbuf/rowbuf.c"

#define ROWS_PAST_1GB	((int) (MaxAllocSize / SIFT_BOUND_BYTES + 1))
#define LIMIT_MESSAGE	"sift: a row buffer holds at most"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

/* A granule of two rows of arrays of lengths 2 and 1, its elements 10, 11, 12 in chunk 1 */
static const int64 fake_vals[2][3] = {{2, 1}, {10, 11, 12}};

void
sift_granule_tids(const SiftGranuleView *v, uint64 *out)
{
	out[0] = 1;
	out[1] = 2;
}

int
sift_granule_chunk_len(const SiftGranuleView *v, int col)
{
	return col == 0 ? 2 : 3;
}

int
sift_granule_tags(const SiftGranuleView *v, int col, uint8 *tag)
{
	memset(tag, 0, sift_granule_chunk_len(v, col));
	return sift_granule_chunk_len(v, col);
}

void
sift_granule_ints(const SiftGranuleView *v, int col, int64 *out, bool *isnull)
{
	memcpy(out, fake_vals[col], sift_granule_chunk_len(v, col) * sizeof(int64));
	memset(isnull, 0, sift_granule_chunk_len(v, col));
}

static void
missing_elements(void)
{
	SiftCellKind kinds[3] = {SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_STR};
	int16		parent[3] = {-1, 0, 0},
				phys[3] = {0, 1, -1};
	SiftCell	missing[3] = {{.isnull = true}, {.isnull = true}, {.isnull = true}};
	SiftPartSpec spec = {.ncols = 3,.kinds = kinds,.parent = parent};
	SiftColRemap remap = {.ncols = 3,.phys = phys,.missing = missing};
	SiftGranuleHeader hdr = {.nrows = 2,.nchunks = 4};
	SiftRowBuf *rb = sift_rowbuf_new(&spec);

	sift_rowbuf_reserve_child(rb, 2, 3);
	memset(rb->isnull[2], 0, rb->ecap[2]);
	sift_rowbuf_add_granule_mapped(rb, &(SiftGranuleView) {.hdr = &hdr}, NULL, &spec, NULL, &remap, 0, 2);
	SIFT_CHECK(rb->n == 2 && rb->nelem[0] == 3);
	for (int e = 0; e < 3; e++)
		SIFT_CHECKF(rb->isnull[2][e] && rb->i[1][e] == 10 + e, "element %d of the missing column is null", e);
}

static void
projected_elements(void)
{
	SiftCellKind kinds[] = {SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_STR};
	int16 parent[] = {-1, 0, 0};
	const bool want[] = {true, true, false};
	SiftPartSpec spec = {.ncols = lengthof(kinds),.kinds = kinds,.parent = parent};
	SiftGranuleHeader hdr = {.nrows = 2,.nchunks = 4};
	SiftRowBuf *rb = sift_rowbuf_new(&spec);

	sift_rowbuf_add_granule_rows(rb, &(SiftGranuleView) {.hdr = &hdr}, &spec, 0, 2, want);
	SIFT_CHECK(rb->nelem[0] == 3 && rb->i[1][2] == 12);
	SIFT_CHECK(rb->ecap[2] == 0 && rb->isnull[2] == NULL && rb->tag[2] == NULL && rb->s[2] == NULL);
}

static void
empty_rows(void)
{
	SiftCellKind kinds[] = {SIFT_CELL_INT};
	SiftPartSpec spec = {.ncols = lengthof(kinds),.kinds = kinds};
	SiftRowBuf *rb = sift_rowbuf_new(&spec);

	uint64		tids[1];

	SIFT_CHECK(rb->n == 0 && rb->tid != NULL && rb->xmin != NULL && rb->cmin != NULL && rb->subxid != NULL && rb->keys != NULL);
	memcpy(tids, rb->tid, rb->n * sizeof(uint64));
	row_begin(rb, 7, 1, 2, 3, NULL);
	SIFT_CHECK(rb->n == 0 && rb->max >= 1 && rb->tid[0] == 7 && rb->subxid[0] == 3);
}

static void
reserve_rows(void *arg)
{
	reserve(arg, ROWS_PAST_1GB);
}

static void
elements_past_uint32(void *arg)
{
	SiftRowBuf *rb = arg;
	int			g = rb->groups[0];

	rb->nelem[g] = rb->ecap[1] = PG_UINT32_MAX - 8;
	sift_rowbuf_reserve_child(rb, 1, 64);
}

int
main(void)
{
	SiftCellKind kinds[2] = {SIFT_CELL_INT, SIFT_CELL_INT};
	int16		parent[2] = {-1, 0};
	SiftPartSpec rows = {.ncols = 1,.kinds = kinds};
	SiftPartSpec groups = {.ncols = 2,.kinds = kinds,.parent = parent};
	SiftRowBuf *rb;

	sift_limit_eff[SIFT_LIM_rowbuf_rows] = ROWBUF_MAX_ROWS;
	sift_limit_eff[SIFT_LIM_rowbuf_elems] = ROWBUF_MAX_ELEMS;
	rb = sift_rowbuf_new(&rows);

	SIFT_CHECKF(!pgshim_try(reserve_rows, rb) && strncmp(pgshim_errmsg, LIMIT_MESSAGE, strlen(LIMIT_MESSAGE)) == 0, "%d rows, past 1 GB of keys, are refused by the limit of the buffer, not by an allocation: %s", ROWS_PAST_1GB, pgshim_errmsg);
	pgshim_reset();
	rb = sift_rowbuf_new(&groups);
	SIFT_CHECKF(!pgshim_try(elements_past_uint32, rb) && strncmp(pgshim_errmsg, LIMIT_MESSAGE, strlen(LIMIT_MESSAGE)) == 0, "elements past 2^32 in a group are refused, not wrapped");
	pgshim_reset();
	missing_elements();
	projected_elements();
	empty_rows();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_bound_clear(SiftBound *b) { pgshim_unreached("sift_bound_clear"); }
void sift_bound_pack(const SiftBound *b, uint8_t *out) { pgshim_unreached("sift_bound_pack"); }
bool sift_bound_push_key_i64(SiftBound *b, int64_t v, unsigned flags) { pgshim_unreached("sift_bound_push_key_i64"); }
bool sift_bound_push_key_null(SiftBound *b, unsigned flags) { pgshim_unreached("sift_bound_push_key_null"); }
bool sift_bound_push_tid(SiftBound *b, uint64_t tid) { pgshim_unreached("sift_bound_push_tid"); }
Datum sift_f2_num64_datum(int64 key, uint8 scale) { pgshim_unreached("sift_f2_num64_datum"); }
void sift_granule_dict_codes(const SiftGranuleView *v, int col, const uint32 *map, uint32 nmap, int64 *out, bool *isnull) { pgshim_unreached("sift_granule_dict_codes"); }
const char * sift_granule_exc_payload(const SiftGranuleView *v, int col, int i, uint32 *len) { pgshim_unreached("sift_granule_exc_payload"); }
void sift_granule_f8(const SiftGranuleView *v, int col, double *out, bool *isnull) { pgshim_unreached("sift_granule_f8"); }
void sift_granule_strs_range(const SiftGranuleView *v, int col, int from, int to, SiftStrCell *out) { pgshim_unreached("sift_granule_strs_range"); }
