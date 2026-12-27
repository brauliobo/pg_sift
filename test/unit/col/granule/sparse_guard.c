/*
 * test/unit/col/granule/sparse_guard.c - col/granule/dec.c and promo.c refuse the lists and headers of a damaged chunk before they size a write or a read by them: a sparse list of nulls
 * that repeats a row, a chunk that lists both its nulls and its values or has more values than rows, a promoted chunk whose type parameter is past what its texts hold or whose texts are out
 * of order, and a dictionary code past 2^32 (it is checked before it is narrowed). A zone whose promotion flags are damaged matches no literal. The array layout (vec.c) of a chunk of
 * lengths cut before its block offsets reads none of them, one encoded as all NULL whose validity has values is refused, and that of a chunk of no array is empty.
 */
#include "postgres.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/granule/filter.h"

enum { ROWS = 64, NONNULL = 60 };

typedef struct PromoBody
{
	SiftColPromo pm;
	uint32		hdr[2];
	uint16		xrank[4];
	uint32		xoff[4];
	int64		v;
} PromoBody;

static void
nonnull_rows(SiftChunkRef ref)
{
	uint16		list[1 + ROWS - NONNULL] = {ROWS - NONNULL, 5, 5, 5, 5};
	uint16	   *out = palloc(ROWS * sizeof(uint16));

	sift_chunk_nonnull_rows(&ref, (const char *) list, MAXALIGN(sizeof(list)), ROWS, out, PG_UINT16_MAX);
}

static void
repeated_null_row(void *arg)
{
	nonnull_rows((SiftChunkRef) {.enc = SIFT_ENC_NULL_SPARSE,.nnonnull = NONNULL});
}

static void
nulls_and_values_listed(void *arg)
{
	nonnull_rows((SiftChunkRef) {.enc = SIFT_ENC_NULL_SPARSE | SIFT_ENC_NONNULL_SPARSE,.nnonnull = NONNULL});
}

static void
values_past_rows(void *arg)
{
	nonnull_rows((SiftChunkRef) {.enc = SIFT_ENC_NULL_SPARSE,.nnonnull = ROWS + 1});
}

static void
values_past_rows_len(void *arg)
{
	(void) sift_chunk_validity_len(&(SiftChunkRef) {.enc = SIFT_ENC_NONNULL_SPARSE,.nnonnull = ROWS + 1}, ROWS);
}

static void
promo_strs(PromoBody body)
{
	SiftChunk	c = {.body = (const char *) &body,.body_len = sizeof(body),.nrows = 2,.nnonnull = 2};
	const char *p[2];
	uint32		len[2];

	sift_promo_strs(&c, 0, 2, p, len);
}

static void
promo_scale_past_digits(void *arg)
{
	promo_strs((PromoBody) {.pm = {.kind = SIFT_PROMO_NUM64,.param = 200},.hdr = {0, SIFT_CENC_INT_CONST}});
}

static void
promo_timestamptz_digits(void *arg)
{
	promo_strs((PromoBody) {.pm = {.kind = SIFT_PROMO_TIMESTAMPTZ,.param = 5},.hdr = {0, SIFT_CENC_INT_CONST}});
}

static void
promo_texts_out_of_order(void *arg)
{
	promo_strs((PromoBody) {.pm = {.kind = SIFT_PROMO_NUM64,.param = 2},.hdr = {2, SIFT_CENC_INT_CONST},.xrank = {1, 0}});
}

static void
code_past_uint32(void *arg)
{
	SiftGranuleDict d = {.n = 1};

	SIFT_CHECK(sift_granule_dict_code(0, &d) == 0);
	(void) sift_granule_dict_code(INT64CONST(1) << 32, &d);
}

/* A granule of SIFT_GRANULE_ROWS rows whose chunk of lengths ends the record 8 bytes in, before its block offsets */
static void
lengths_cut(void *arg)
{
	const uint32 hlen = offsetof(SiftGranuleHeader, chunks) + 2 * sizeof(SiftChunkRef);
	char	   *rec = palloc0(hlen + 8);
	SiftGranuleHeader *h = (SiftGranuleHeader *) rec;
	SiftGranuleView v;
	SiftArrayLayout lay;

	*h = (SiftGranuleHeader) {.magic = SIFT_GRANULE_MAGIC,.nrows = SIFT_GRANULE_ROWS,.nchunks = 2};
	h->chunks[0].off = hlen;
	h->chunks[1] = (SiftChunkRef) {.off = hlen,.len = 8,.enc = SIFT_CENC_LIST_LEN,.flags = SIFT_CHUNK_ALL_VALID,.nnonnull = SIFT_GRANULE_ROWS};
	v = sift_granule_open(NULL, rec, hlen + 8, NULL);
	(void) sift_granule_array_layout(&v, 0, &lay);
}

/* A chunk of lengths encoded as all NULL whose validity says every row holds an array */
static void
all_null_enc_valid_rows(void *arg)
{
	const uint32 hlen = offsetof(SiftGranuleHeader, chunks) + 2 * sizeof(SiftChunkRef);
	char	   *rec = palloc0(hlen);
	SiftGranuleHeader *h = (SiftGranuleHeader *) rec;
	SiftGranuleView v;
	SiftArrayLayout lay;

	*h = (SiftGranuleHeader) {.magic = SIFT_GRANULE_MAGIC,.nrows = SIFT_GRANULE_ROWS,.nchunks = 2};
	h->chunks[0].off = hlen;
	h->chunks[1] = (SiftChunkRef) {.off = hlen,.enc = SIFT_CENC_ALL_NULL,.flags = SIFT_CHUNK_ALL_VALID};
	v = sift_granule_open(NULL, rec, hlen, NULL);
	(void) sift_granule_array_layout(&v, 0, &lay);
}

/* A granule of SIFT_GRANULE_ROWS rows whose array column holds no array: every row has no element, every block starts at element 0 */
static void
test_all_null_layout(void)
{
	const uint32 hlen = offsetof(SiftGranuleHeader, chunks) + 2 * sizeof(SiftChunkRef);
	char	   *rec = palloc0(hlen);
	SiftGranuleHeader *h = (SiftGranuleHeader *) rec;
	SiftGranuleView v;
	SiftArrayLayout lay;
	bool		zero = true;

	*h = (SiftGranuleHeader) {.magic = SIFT_GRANULE_MAGIC,.nrows = SIFT_GRANULE_ROWS,.nchunks = 2};
	h->chunks[0].off = hlen;
	h->chunks[1] = (SiftChunkRef) {.off = hlen,.enc = SIFT_CENC_ALL_NULL,.flags = SIFT_CHUNK_ALL_NULL};
	v = sift_granule_open(NULL, rec, hlen, NULL);
	SIFT_CHECK(sift_granule_array_layout(&v, 0, &lay));
	SIFT_CHECK(lay.n_parents == SIFT_GRANULE_ROWS && lay.n_elems == 0);
	for (uint32 r = 0; r < SIFT_GRANULE_ROWS; r++)
		zero &= lay.lengths[r] == 0 && lay.offsets[r + 1] == 0;
	for (uint32 b = 0; b <= (SIFT_GRANULE_ROWS + 63) / 64; b++)
		zero &= lay.block_elem_off[b] == 0;
	SIFT_CHECK(zero && lay.offsets[0] == 0);
}

static uint32
zone_promo(SiftPromoKind kind, uint32 param)
{
	return SIFT_ZONE_PROMO | ((uint32) kind << 8) | (param << 12);
}

static void
test_promo_literal(void)
{
	int64		v = 0;

	SIFT_CHECK(sift_promo_literal(zone_promo(SIFT_PROMO_NUM64, 2), "1.25", 4, &v) && v == 125);
	SIFT_CHECK(sift_promo_literal(zone_promo(SIFT_PROMO_TIMESTAMPTZ, 0), "2024-01-02 03:04:05+00:00", 25, &v));
	SIFT_CHECK(!sift_promo_literal(zone_promo(SIFT_PROMO_NUM64, 15), "1.000000000000000", 17, &v));
	SIFT_CHECK(!sift_promo_literal(zone_promo(SIFT_PROMO_TIMESTAMPTZ, 5), "2024-01-02 03:04:05.12345+00:00", 31, &v));
	SIFT_CHECK(!sift_promo_literal(zone_promo(15, 0), "1", 1, &v));
}

int
main(void)
{
	static const struct
	{
		void		(*fn) (void *);
		const char *msg;
	}			cases[] = {
		{repeated_null_row, "list of rows"},
		{nulls_and_values_listed, "lists both its nulls and its values"},
		{values_past_rows, "says 65 have a value"},
		{values_past_rows_len, "says 65 have a value"},
		{promo_scale_past_digits, "promoted chunk has type"},
		{promo_timestamptz_digits, "promoted chunk has type"},
		{promo_texts_out_of_order, "texts of a promoted chunk are out of order"},
		{code_past_uint32, "past its dictionary"},
		{lengths_cut, "need"},
		{all_null_enc_valid_rows, "its validity another count"},
	};

	for (size_t i = 0; i < lengthof(cases); i++)
	{
		SIFT_CHECKF(!pgshim_try(cases[i].fn, NULL), "case %zu raised no error", i);
		SIFT_CHECKF(strstr(pgshim_errmsg, cases[i].msg) != NULL, "case %zu: %s", i, pgshim_errmsg);
		pgshim_reset();
	}
	test_promo_literal();
	test_all_null_layout();
	return sift_check_summary();
}
