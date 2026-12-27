/*
 * test/unit/col/granule/key_present.c - the rows of a key of a chunk of elements (SIFT_ENC_KEY_HAS_MASK on a SIFT_CHUNK_ELEMS chunk), in each of the three modes: the slices of
 * sift_vec_cursor_key_present walk the elements of the chunk, more or fewer than the rows of the granule, and stop at them; a header whose npresent is not the count its rows name, and
 * lengths of arrays whose header says another total or other block offsets than the lengths, are corrupt data raised by the open, never two answers of filter.c and vec.c.
 */
#include "postgres.h"

#include "col/granule/filter.h"
#include "fixture.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

typedef struct Case
{
	const char *name;
	int			nrows;
	int			per_row;		/* elements of the array of a row r with r % every == 0; the other arrays are empty */
	int			every;
	int			mode;			/* SIFT_KP_* the presence of the elements is written in */
} Case;

typedef struct Built
{
	uint8	   *rec;
	SiftGranuleView v;
	int			nelems;
	bool	   *present;
} Built;

typedef struct Slice
{
	Built	   *b;
	uint16		off;
	uint16		n;
	uint64		mask[SIFT_VEC_WORDS];
	SiftMaskState st;
} Slice;

/* The element e holds the key in a pattern that the writer stores in mode */
static void
elem_of(int mode, int e, bool *isnull, uint8 *tag)
{
	const int	m = mode == SIFT_KP_BITMAP ? e % 4 : e % 100;

	*isnull = mode == SIFT_KP_ARRAY16 ? m != 0 : mode == SIFT_KP_NEG_ARRAY16 ? m == 0 || m == 50 : m % 2 == 1;
	*tag = m == (mode == SIFT_KP_BITMAP ? 1 : 50) ? SIFT_COLTAG_JNULL : 0;
}

static Built
build(const Case *k)
{
	const int	ne = (k->nrows + k->every - 1) / k->every * k->per_row;
	int64	   *lens = palloc(k->nrows * sizeof(int64));
	uint32	   *eoff = palloc((k->nrows + 1) * sizeof(uint32));
	int64	   *vals = palloc0(Max(ne, 1) * sizeof(int64));
	bool	   *isnull = palloc(Max(ne, 1));
	uint8	   *tag = palloc(Max(ne, 1));
	uint64	   *tid = palloc(k->nrows * sizeof(uint64));
	SiftColIn	cols[2];
	SiftGranuleIn in;
	SiftGranuleDesc desc;
	StringInfoData out;
	Built		b = {.nelems = ne,.present = palloc(Max(ne, 1))};

	eoff[0] = 0;
	for (int r = 0; r < k->nrows; r++)
	{
		lens[r] = r % k->every == 0 ? k->per_row : 0;
		eoff[r + 1] = eoff[r] + lens[r];
		tid[r] = ((uint64) (r / 60 + 1) << 16) | (r % 60 + 1);
	}
	for (int e = 0; e < ne; e++)
	{
		elem_of(k->mode, e, &isnull[e], &tag[e]);
		vals[e] = e;
		b.present[e] = sift_key_row_present(isnull[e], tag[e]);
	}
	cols[0] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = lens,.hint = SIFT_CHINT_LIST,.eoff = eoff};
	cols[1] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = vals,.isnull = isnull,.tag = tag,.key_leaf = true,.group1 = 1};
	in = (SiftGranuleIn) {.nrows = k->nrows,.ncols = 2,.tid = tid,.cols = cols,.all_frozen = true,.tier = SIFT_TIER_HOT_L0};
	initStringInfo(&out);
	desc = sift_granule_encode(&out, &in);
	b.rec = (uint8 *) out.data;
	b.v = sift_granule_open(granule_fixture_rel(), out.data, out.len, &desc);
	pfree(lens);
	pfree(eoff);
	pfree(vals);
	pfree(isnull);
	pfree(tag);
	pfree(tid);
	return b;
}

static void
slice(void *arg)
{
	Slice	   *s = arg;
	SiftGranVecCursor cur;

	sift_vec_cursor_open_key_present(&s->b->v, 1, &cur);
	s->st = sift_vec_cursor_key_present(&cur, s->off, s->n, s->mask);
	sift_vec_cursor_close(&cur);
}

static void
open_elems(void *arg)
{
	Built	   *b = arg;
	SiftChunk	c;

	sift_chunk_open(&b->v, 2, &c);
	sift_chunk_close(&c);
}

static void
layout(void *arg)
{
	Built	   *b = arg;
	SiftArrayLayout lay;

	SIFT_CHECK(sift_granule_array_layout(&b->v, 0, &lay));
}

static void
expect_corrupt(void (*fn) (void *), void *arg, const char *what, const char *msg)
{
	bool		ok = pgshim_try(fn, arg);

	SIFT_CHECKF(!ok && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED && strstr(pgshim_errmsg, msg) != NULL, "%s: %s", what, ok ? "read" : pgshim_errmsg);
	pgshim_reset();
}

/* Every slice of the elements equals the presence written; a slice past them is refused */
static void
check_slices(Built *b, const Case *k)
{
	Slice		s = {.b = b};

	for (int off = 0; off < b->nelems; off += SIFT_VEC_LEN)
	{
		s.off = off;
		s.n = Min(SIFT_VEC_LEN, b->nelems - off);
		SIFT_CHECKF(pgshim_try(slice, &s), "%s: slice at %d: %s", k->name, off, pgshim_errmsg);
		pgshim_reset();
		for (int i = 0; i < s.n; i++)
			SIFT_CHECKF(((s.mask[i >> 6] >> (i & 63)) & 1) == b->present[off + i], "%s: element %d", k->name, off + i);
	}
	s.off = b->nelems - 1;
	s.n = 2;
	expect_corrupt(slice, &s, "a slice past the elements", "are not in its chunk");
}

static void
check_npresent(Built *b, const Case *k)
{
	SiftChunk	c;
	SiftKeyPresentHdr *h;

	sift_chunk_open(&b->v, 2, &c);
	SIFT_CHECKF(c.nrows == b->nelems && c.keyp != NULL && c.keyp->mode == k->mode && !(c.ref->flags & SIFT_CHUNK_COMPRESSED),
				"%s: %d elements, mode %d", k->name, c.nrows, c.keyp ? c.keyp->mode : -1);
	h = (SiftKeyPresentHdr *) (b->rec + ((const char *) c.keyp - b->v.rec));
	sift_chunk_close(&c);
	h->npresent++;
	expect_corrupt(open_elems, b, "npresent one more than its rows", "its rows name");
	h->npresent -= 2;
	expect_corrupt(open_elems, b, "npresent one less than its rows", "its rows name");
	h->npresent++;
	SIFT_CHECKF(pgshim_try(open_elems, b), "%s: the header as written: %s", k->name, pgshim_errmsg);
	pgshim_reset();
}

/* The total and the block offsets of the header of a chunk of lengths are those of its lengths */
static void
check_lengths_header(Built *b, const Case *k)
{
	SiftChunk	c;
	uint32	   *hdr;

	sift_chunk_open(&b->v, 1, &c);
	SIFT_CHECK(c.enc == SIFT_CENC_LIST_LEN && !(c.ref->flags & SIFT_CHUNK_COMPRESSED));
	hdr = (uint32 *) (b->rec + (c.body - b->v.rec));
	sift_chunk_close(&c);
	SIFT_CHECKF(pgshim_try(layout, b), "%s: layout as written: %s", k->name, pgshim_errmsg);
	pgshim_reset();
	hdr[3]++;
	expect_corrupt(layout, b, "a block offset off by one", "their header says another layout");
	hdr[3]--;
	hdr[1]--;
	expect_corrupt(layout, b, "a total one short", "their header says another layout");
	hdr[1]++;
}

int
main(void)
{
	static const Case cases[] = {
		{"more elements than rows, list", 1500, 4, 1, SIFT_KP_ARRAY16},
		{"more elements than rows, list of the absent", 1500, 4, 1, SIFT_KP_NEG_ARRAY16},
		{"more elements than rows, bitmap", 1500, 4, 1, SIFT_KP_BITMAP},
		{"fewer elements than rows, list", 6000, 1, 3, SIFT_KP_ARRAY16},
		{"fewer elements than rows, list of the absent", 6000, 1, 3, SIFT_KP_NEG_ARRAY16},
		{"fewer elements than rows, bitmap", 6000, 1, 3, SIFT_KP_BITMAP},
	};

	granule_fixture_init();
	for (size_t i = 0; i < lengthof(cases); i++)
	{
		const Case *k = &cases[i];
		Built		b = build(k);

		pgshim_keep();
		check_npresent(&b, k);
		check_slices(&b, k);
		check_lengths_header(&b, k);
		printf("%s: %d elements of %d rows read and checked\n", k->name, b.nelems, k->nrows);
		pfree(b.rec);
		pfree(b.present);
	}
	return sift_check_summary();
}
