/*
 * col/granule/bounds.c - the decoders of col/granule on real granules (col/granule/fixture.h): the doubles of an ALP_RD chunk read by ranges and by selections
 * (ascending, repeated, descending) equal its whole decode; a stored block of exceptions whose rows, payloads, length or header are damaged, rows of a key
 * listed out of order, a _tid chunk whose end wraps, a list of strings of a dictionary whose padding runs past its chunk, a mask of exceptions that names a row
 * past its chunk and lengths of arrays that are negative or count more than 2^32 elements, are corrupt data, raised before any byte past them is read or written.
 */
#include "postgres.h"

#include "col/granule/filter.h"
#include "test/common/testrng.h"
#include "fixture.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"


#define SIFT_EXC_PAYLOAD_PADDED(h)	(((uint64) (h)->payload_bytes + 7) & ~(uint64) 7)

#define SIFT_EXC_BLOCK_LEN(h)	(((h)->flags & SIFT_EXC_KINDS_PACKED) ? sizeof(SiftExcHeader) + SIFT_EXC_PAYLOAD_PADDED(h) : \
								 sizeof(SiftExcHeader) + SIFT_EXC_MASK_BYTES(h) + ((uint64) (h)->n_entries + 1) * 8 + SIFT_EXC_PAYLOAD_PADDED(h))

static inline uint32
sift_granule_tid_end(const char *rec)
{
	const SiftChunkRef *tid = &((const SiftGranuleHeader *) rec)->chunks[SIFT_COL_TID_IDX];

	return tid->off + tid->len;
}

static inline bool
sift_granule_tid_ends_at(const char *rec, uint32 hdrlen, uint32 end)
{
	const SiftChunkRef *tid = &((const SiftGranuleHeader *) rec)->chunks[SIFT_COL_TID_IDX];

	return tid->off >= hdrlen && tid->off % 8 == 0 && (uint64) tid->off + tid->len == end;
}

#define GRANULES	6

typedef struct Damaged
{
	const GranuleFixture *fx;
	const FxGranule *gr;
	uint8	   *rec;
	int			col;
	SiftGranuleView v;
} Damaged;

static void
check_f8_alp_rd(SiftRng *r, const SiftChunk *c)
{
	int			nn = c->nnonnull;
	double	   *all = palloc((nn + 64) * sizeof(double));
	double	   *got = palloc((nn + 64) * sizeof(double));
	uint32	   *idx = palloc((nn + 1) * sizeof(uint32));
	int			m = 0;

	sift_chunk_f8(c, 0, nn, all);
	for (int k0 = 0; k0 < nn; k0 += 64)
	{
		sift_chunk_f8(c, k0, Min(k0 + 64, nn), got);
		SIFT_CHECK(memcmp(got, all + k0, (Size) Min(64, nn - k0) * sizeof(double)) == 0);
	}
	for (int k = 0; k < nn; k++)
		if (sift_rng_below(r, 4) == 0)
		{
			idx[m++] = k;
			if (sift_rng_below(r, 8) == 0)
				idx[m++] = k;
		}
	sift_chunk_f8_sel(c, idx, m, got);
	for (int k = 0; k < m; k++)
		SIFT_CHECK(memcmp(&got[k], &all[idx[k]], sizeof(double)) == 0);
	for (int k = 0; k < nn; k++)
		idx[k] = nn - 1 - k;
	sift_chunk_f8_sel(c, idx, nn, got);
	for (int k = 0; k < nn; k++)
		SIFT_CHECK(memcmp(&got[k], &all[nn - 1 - k], sizeof(double)) == 0);
	pfree(all);
	pfree(got);
	pfree(idx);
}

static void
test_alp_rd(const GranuleFixture *fx)
{
	SiftRng		r;
	int			chunks = 0;

	sift_rng_seed(&r, 7);
	for (int g = 0; g < fx->ngranules; g++)
		for (int col = 0; col < fx->ncols; col++)
		{
			SiftChunk	c;

			sift_chunk_open(&fx->g[g].view, col + 1, &c);
			if (c.enc == SIFT_CENC_ALP_RD && c.nnonnull > 0)
			{
				check_f8_alp_rd(&r, &c);
				chunks++;
			}
			sift_chunk_close(&c);
		}
	printf("alp_rd: %d chunks read by ranges and selections\n", chunks);
	SIFT_CHECK(chunks > 0);
}

/* The record of a granule whose chunk of column col is stored as is and holds the part asked for; false when it is not */
typedef bool (*ChunkWanted) (const SiftChunk *c);

static bool
damaged_find(const GranuleFixture *fx, ChunkWanted wanted, Damaged *d)
{
	for (int g = 0; g < fx->ngranules; g++)
		for (int col = 0; col < fx->ncols; col++)
		{
			const FxGranule *gr = &fx->g[g];
			SiftChunk	c;
			bool		hit;

			if (gr->view.hdr->chunks[col + 1].flags & (SIFT_CHUNK_COMPRESSED | SIFT_CHUNK_ELEMS))
				continue;
			sift_chunk_open(&gr->view, col + 1, &c);
			hit = wanted(&c);
			sift_chunk_close(&c);
			if (!hit)
				continue;
			*d = (Damaged) {.fx = fx,.gr = gr,.col = col,.rec = palloc(gr->len)};
			memcpy(d->rec, gr->rec, gr->len);
			d->v = gr->view;
			d->v.rec = (const char *) d->rec;
			d->v.hdr = (const SiftGranuleHeader *) d->rec;
			return true;
		}
	return false;
}

static bool
stored_exceptions(const SiftChunk *c)
{
	return c->exc != NULL && !(c->owned & SIFT_CHUNK_OWN_EXC) && c->exc->n_entries > 1;
}

static SiftVariantExcEntry *
damaged_entries(Damaged *d)
{
	SiftChunk	c;
	SiftVariantExcEntry *e;

	sift_chunk_open(&d->gr->view, d->col + 1, &c);
	e = (SiftVariantExcEntry *) (d->rec + ((const char *) sift_exc_entries(c.exc) - d->gr->rec));
	sift_chunk_close(&c);
	return e;
}

static void
open_damaged(void *arg)
{
	Damaged    *d = arg;
	SiftChunk	c;
	const uint64 *mask;

	sift_chunk_open(&d->v, d->col + 1, &c);
	mask = sift_chunk_exc_mask(&c);
	(void) mask;
	sift_chunk_close(&c);
}

static void
payload_damaged(void *arg)
{
	Damaged    *d = arg;
	uint32		len;

	(void) sift_granule_exc_payload(&d->v, d->col, damaged_entries(d)[0].row_idx, &len);
}

static void
payload_first(void *arg)
{
	Damaged    *d = arg;
	uint32		len;

	(void) sift_granule_exc_payload(&d->v, d->col, 0, &len);
}

static void
expect_corrupt(void (*fn) (void *), Damaged *d, const char *what, const char *msg)
{
	bool		ok = pgshim_try(fn, d);

	SIFT_CHECKF(!ok && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED && strstr(pgshim_errmsg, msg) != NULL, "%s: %s", what, ok ? "read" : pgshim_errmsg);
}

static void
test_exceptions(const GranuleFixture *fx)
{
	Damaged		d;
	SiftVariantExcEntry *e;
	const SiftVariantExcEntry *orig;
	uint32		len;

	SIFT_CHECK(damaged_find(fx, stored_exceptions, &d));
	e = damaged_entries(&d);
	orig = (const SiftVariantExcEntry *) (d.gr->rec + ((const uint8 *) e - d.rec));
	e[1].payload_off = e[0].payload_off;
	SIFT_CHECK(sift_granule_exc_payload(&d.v, d.col, e[0].row_idx, &len) == NULL);
	SIFT_CHECK(len == 0);
	e[1] = orig[1];
	e[0].row_idx = UINT16_MAX;
	expect_corrupt(open_damaged, &d, "an exception past the rows of its chunk", "out of order or past its rows");
	e[0] = orig[0];
	e[1].row_idx = e[0].row_idx;
	expect_corrupt(open_damaged, &d, "two exceptions of one row", "out of order or past its rows");
	e[1] = orig[1];
	e[0].payload_off = UINT32_MAX;
	expect_corrupt(open_damaged, &d, "a payload after the next one", "out of order or past its rows");
	expect_corrupt(payload_damaged, &d, "a payload read in place, after the next one", "do not fit");
	e[0] = orig[0];
	e[1].payload_off = UINT32_MAX;
	expect_corrupt(payload_damaged, &d, "a payload read in place, past the block", "do not fit");
	printf("exceptions: damaged rows and payloads of column %s are corrupt data\n", fx->cols[d.col].name);
}

static bool
masked_exceptions(const SiftChunk *c)
{
	return stored_exceptions(c) && (c->exc->flags & SIFT_EXC_MASKED) && c->nrows < SIFT_GRANULE_ROWS;
}

/* A mask of the rows of exceptions with a bit set past the rows of its chunk, in the word of the last row and in a word after it */
static void
test_exc_mask_tail(const GranuleFixture *fx)
{
	Damaged		d;
	SiftChunk	c;
	uint64	   *mask;
	int			nrows;

	SIFT_CHECK(damaged_find(fx, masked_exceptions, &d));
	sift_chunk_open(&d.gr->view, d.col + 1, &c);
	mask = (uint64 *) (d.rec + ((const char *) (c.exc + 1) - d.gr->rec));
	nrows = c.nrows;
	sift_chunk_close(&c);
	mask[nrows / 64] |= UINT64CONST(1) << (nrows & 63);
	expect_corrupt(open_damaged, &d, "an exception bit past the last row", "names a row past them");
	mask[nrows / 64] &= ~(UINT64CONST(1) << (nrows & 63));
	mask[SIFT_EXC_MASK_WORDS - 1] |= UINT64CONST(1) << 63;
	expect_corrupt(open_damaged, &d, "an exception bit in the last word of the mask", "names a row past them");
	mask[SIFT_EXC_MASK_WORDS - 1] &= ~(UINT64CONST(1) << 63);
	SIFT_CHECKF(pgshim_try(open_damaged, &d), "the mask as written: %s", pgshim_errmsg);
	printf("exceptions: a mask bit past the %d rows of column %s is corrupt data\n", nrows, fx->cols[d.col].name);
}

typedef struct Lengths
{
	int64		len[4];
	bool		isnull[4];
	SiftArrayLayout lay;
} Lengths;

static void
layout_of(void *arg)
{
	Lengths    *l = arg;

	sift_array_layout_from_lengths(l->len, l->isnull, 4, &l->lay);
}

/* Lengths of arrays read as a layout: a NULL array is empty, a negative length or a sum past 32 bits is corrupt data */
static void
test_array_lengths(void)
{
	static const int64 bad[][4] = {{1, -1, 2, 3}, {INT64_MIN, 0, 0, 0}, {PG_UINT32_MAX, 1, 0, 0}, {1, 2, PG_UINT32_MAX - 2, 0}, {INT64_MAX, 0, 0, 0}};
	Lengths		l = {.len = {2, 7, -5, 3},.isnull = {false, false, true, false}};

	SIFT_CHECKF(pgshim_try(layout_of, &l), "lengths 2, 7, NULL, 3: %s", pgshim_errmsg);
	SIFT_CHECK(l.lay.n_parents == 4 && l.lay.n_elems == 12 && l.lay.lengths[2] == 0 && l.lay.offsets[3] == 9 && l.lay.offsets[4] == 12);
	SIFT_CHECK(l.lay.block_elem_off[0] == 0 && l.lay.block_elem_off[1] == 12);
	for (size_t i = 0; i < lengthof(bad); i++)
	{
		bool		ok;

		memcpy(l.len, bad[i], sizeof(l.len));
		memset(l.isnull, 0, sizeof(l.isnull));
		ok = pgshim_try(layout_of, &l);
		SIFT_CHECKF(!ok && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED && strstr(pgshim_errmsg, "elements after") != NULL, "lengths %zu: %s", i, ok ? "read" : pgshim_errmsg);
	}
	printf("arrays: negative lengths and lengths past 2^32 elements are corrupt data\n");
}

/* A block of exceptions whose payload says 4 GiB less its fixed part: its length is a multiple of 4 GiB, 0 when kept in 32 bits */
static void
test_exc_len_wrap(const GranuleFixture *fx)
{
	Damaged		d;
	SiftChunk	c;
	SiftExcHeader *h;

	SIFT_CHECK(damaged_find(fx, stored_exceptions, &d));
	sift_chunk_open(&d.gr->view, d.col + 1, &c);
	h = (SiftExcHeader *) (d.rec + ((const char *) c.exc - d.gr->rec));
	sift_chunk_close(&c);
	h->payload_bytes = (uint32) (UINT64CONST(0x100000000) - (SIFT_EXC_BLOCK_LEN(h) - SIFT_EXC_PAYLOAD_PADDED(h)));
	SIFT_CHECK(SIFT_EXC_BLOCK_LEN(h) == UINT64CONST(0x100000000));
	expect_corrupt(open_damaged, &d, "exceptions of 4 GiB", "do not fit it");
}

/* A chunk that ends two bytes into the header of its exceptions, the record cut there: the header is not read past the record */
static void
test_exc_header_cut(const GranuleFixture *fx)
{
	Damaged		d;
	SiftChunkRef *ref;
	uint32		end;
	uint8	   *cut;

	SIFT_CHECK(damaged_find(fx, stored_exceptions, &d));
	ref = &((SiftGranuleHeader *) d.rec)->chunks[d.col + 1];
	ref->len = sift_chunk_validity_len(ref, d.v.hdr->nrows) + 2;
	end = ref->off + ref->len;
	cut = palloc(end);
	memcpy(cut, d.rec, end);
	d.rec = cut;
	d.v = (SiftGranuleView) {.rec = (const char *) cut,.len = end,.hdr = (const SiftGranuleHeader *) cut};
	expect_corrupt(payload_first, &d, "a header of exceptions cut by its chunk", "do not fit it");
	printf("exceptions: a block of 4 GiB and a cut header are corrupt data\n");
}

/* A granule of the one column col of nr rows, stored as is */
static void
one_col_granule(Damaged *d, const SiftColIn *col, int nr)
{
	const uint32 hlen = offsetof(SiftGranuleHeader, chunks) + 2 * sizeof(SiftChunkRef);
	SiftGranuleHeader *hdr = palloc0(hlen);
	SiftChunkOpts opt = {.tier = SIFT_TIER_HOT_L0,.alg = SIFT_CC_ALG_LZ4};
	StringInfoData body;

	initStringInfo(&body);
	*hdr = (SiftGranuleHeader) {.magic = SIFT_GRANULE_MAGIC,.nrows = nr,.nchunks = 2};
	sift_chunk_put(&body, col, nr, &hdr->chunks[1], &opt);
	hdr->chunks[1].off = hlen;
	hdr->chunks[1].len = body.len;
	SIFT_CHECK(!(hdr->chunks[1].flags & SIFT_CHUNK_COMPRESSED));
	d->rec = palloc(hlen + body.len);
	memcpy(d->rec, hdr, hlen);
	memcpy(d->rec + hlen, body.data, body.len);
	d->v = (SiftGranuleView) {.rec = (const char *) d->rec,.len = hlen + body.len,.hdr = (const SiftGranuleHeader *) d->rec};
}

/* Rows of a key listed out of order, or past the chunk: a slice of vec.c would place them before its mask */
static void
test_key_rows(void)
{
	enum { NR = 600 };
	int64	   *v = palloc0(NR * sizeof(int64));
	bool	   *isnull = palloc(NR * sizeof(bool));
	uint8	   *tag = palloc0(NR);
	SiftColIn	col = {.kind = SIFT_CELL_INT,.i = v,.isnull = isnull,.tag = tag,.key_leaf = true};
	Damaged		d = {0};
	SiftChunk	c;
	uint16	   *rows,
				first;

	for (int r = 0; r < NR; r++)
	{
		isnull[r] = r % 100 != 0;
		tag[r] = r % 100 == 50 ? SIFT_COLTAG_JNULL : 0;
	}
	one_col_granule(&d, &col, NR);
	sift_chunk_open(&d.v, 1, &c);
	SIFT_CHECKF(c.keyp != NULL && c.keyp->mode == SIFT_KP_ARRAY16 && c.keyp->count == 12, "rows of a key in mode %d", c.keyp ? c.keyp->mode : 0);
	rows = (uint16 *) (c.keyp + 1);
	sift_chunk_close(&c);
	first = rows[0];
	rows[0] = rows[1];
	rows[1] = first;
	expect_corrupt(open_damaged, &d, "rows of a key out of order", "out of order or past its rows");
	rows[1] = rows[0];
	expect_corrupt(open_damaged, &d, "a row of a key listed twice", "out of order or past its rows");
	rows[0] = first;
	rows[11] = NR;
	expect_corrupt(open_damaged, &d, "a row of a key past the chunk", "out of order or past its rows");
	printf("key rows: rows of a key out of order or past its chunk are corrupt data\n");
}

/* A _tid chunk whose off + len wraps 32 bits to the end the directory keeps, or that starts inside the header or unaligned, does not end there */
static void
test_tid_end(void)
{
	const uint32 hdrlen = offsetof(SiftGranuleHeader, chunks) + sizeof(SiftChunkRef),
				end = 4096;
	SiftGranuleHeader *hdr = palloc0(hdrlen);
	SiftChunkRef *tid = &hdr->chunks[SIFT_COL_TID_IDX];

	*tid = (SiftChunkRef) {.off = MAXALIGN(hdrlen),.len = end - MAXALIGN(hdrlen)};
	SIFT_CHECK(sift_granule_tid_ends_at((const char *) hdr, hdrlen, end));
	*tid = (SiftChunkRef) {.off = UINT32_MAX - 7,.len = end + 8};
	SIFT_CHECK(sift_granule_tid_end((const char *) hdr) == end);
	SIFT_CHECK(!sift_granule_tid_ends_at((const char *) hdr, hdrlen, end));
	*tid = (SiftChunkRef) {.off = MAXALIGN(hdrlen) + 4,.len = end - MAXALIGN(hdrlen) - 4};
	SIFT_CHECK(!sift_granule_tid_ends_at((const char *) hdr, hdrlen, end));
	*tid = (SiftChunkRef) {.off = 0,.len = end};
	SIFT_CHECK(!sift_granule_tid_ends_at((const char *) hdr, hdrlen, end));
	pfree(hdr);
	printf("tid: a wrapped, unaligned or header-overlapping _tid chunk does not end the record\n");
}

/* A granule of one column of strings from a small set, coded by a dictionary of the granule; its list of strings says one byte less than it holds and the chunk ends there */
static void
dict_granule(Damaged *d)
{
	static const char *const words[] = {"red", "green", "blue", "cyan", "magenta"};
	enum { NR = 600 };
	const char **s = palloc(NR * sizeof(char *));
	uint32	   *slen = palloc(NR * sizeof(uint32));
	SiftColIn	col = {.kind = SIFT_CELL_STR,.s = s,.slen = slen};
	SiftChunk	c;
	uint32		len;
	char	   *at;

	for (int r = 0; r < NR; r++)
	{
		s[r] = words[r % lengthof(words)];
		slen[r] = strlen(s[r]);
	}
	one_col_granule(d, &col, NR);
	sift_chunk_open(&d->v, 1, &c);
	SIFT_CHECKF(c.enc == SIFT_CENC_DICT_CODE, "chunk of encoding %d", c.enc);
	at = (char *) d->rec + (c.body - d->v.rec) + 8;
	sift_chunk_close(&c);
	memcpy(&len, at, 4);
	SIFT_CHECK(len % 8 == 0);
	len--;
	memcpy(at, &len, 4);
	((SiftGranuleHeader *) d->rec)->chunks[1].len = (uint32) (at - (char *) d->rec) - d->v.hdr->chunks[1].off + 8 + len;
}

static void
dict_damaged(void *arg)
{
	Damaged    *d = arg;
	SiftChunk	c;
	SiftGranuleDict dict;
	const char *codes;
	uint32		codes_len;

	sift_chunk_open(&d->v, d->col + 1, &c);
	sift_chunk_dict(&c, &dict, &codes, &codes_len);
	sift_chunk_close(&c);
}

/* A list of strings whose padding runs past its chunk: the codes after it would start past the chunk */
static void
test_dict_cut(void)
{
	Damaged		d = {0};

	dict_granule(&d);
	expect_corrupt(dict_damaged, &d, "a dictionary cut inside the padding of its strings", "a list of strings");
	printf("dictionary: a list of strings padded past its chunk is corrupt data\n");
}

int
main(void)
{
	GranuleFixture *fx;

	setvbuf(stdout, NULL, _IOLBF, 0);
	granule_fixture_init();
	fx = granule_fixture_build(GRANULES, 3);
	test_alp_rd(fx);
	test_exceptions(fx);
	test_exc_len_wrap(fx);
	test_exc_header_cut(fx);
	test_exc_mask_tail(fx);
	test_array_lengths();
	test_key_rows();
	test_tid_end();
	test_dict_cut();
	granule_fixture_free(fx);
	return sift_check_summary();
}
