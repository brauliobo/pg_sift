/*
 * test/unit/col/granule/sparse_guard.c - col/granule/dec.c and promo.c refuse the lists and headers of a damaged chunk before they size a write by them: a sparse list of nulls that repeats
 * a row (the rows with a value would overrun the caller's array), a promoted chunk whose decimal scale is past the digits a text holds, and a dictionary code past 2^32 (it is checked
 * before it is narrowed).
 */
#include "postgres.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/granule/int.h"

enum { ROWS = 64, NONNULL = 60 };

static void
repeated_null_row(void *arg)
{
	uint16		list[1 + ROWS - NONNULL] = {ROWS - NONNULL, 5, 5, 5, 5};
	SiftChunkRef ref = {.enc = SIFT_ENC_NULL_SPARSE,.nnonnull = NONNULL};
	uint16	   *out = palloc(NONNULL * sizeof(uint16));

	(void) arg;
	sift_chunk_nonnull_rows(&ref, (const char *) list, MAXALIGN(sizeof(list)), ROWS, out, NONNULL);
}

static void
promo_scale_past_digits(void *arg)
{
	struct
	{
		SiftColPromo pm;
		uint32		hdr[2];
		uint32		xoff[2];
		int64		v;
	}			body = {{.kind = SIFT_PROMO_NUM64,.param = 200}, {0, SIFT_CENC_INT_CONST}, {0}, 1};
	SiftChunk	c = {.body = (const char *) &body,.body_len = sizeof(body),.nrows = 2,.nnonnull = 2};
	const char *p[2];
	uint32		len[2];

	(void) arg;
	sift_promo_strs(&c, 0, 2, p, len);
}

static void
code_past_uint32(void *arg)
{
	SiftGranuleDict d = {.n = 1};

	(void) arg;
	SIFT_CHECK(sift_granule_dict_code(0, &d) == 0);
	(void) sift_granule_dict_code(INT64CONST(1) << 32, &d);
}

int
main(void)
{
	SIFT_CHECK(!pgshim_try(repeated_null_row, NULL));
	SIFT_CHECKF(strstr(pgshim_errmsg, "list of rows") != NULL, "%s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECK(!pgshim_try(promo_scale_past_digits, NULL));
	SIFT_CHECKF(strstr(pgshim_errmsg, "promoted chunk has type") != NULL, "%s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECK(!pgshim_try(code_past_uint32, NULL));
	SIFT_CHECKF(strstr(pgshim_errmsg, "past its dictionary") != NULL, "%s", pgshim_errmsg);
	pgshim_reset();
	return sift_check_summary();
}
