/*
 * agg/star/exec.c - the table of a dimension under a budget past 1 GB (work_mem >= 2 GB a dimension): a row that would double its arena past one allocation
 * is refused, as a row past the budget is, so that the join reads the dimension in parts instead of failing at the allocator's limit.
 */
#include "postgres.h"

#include <sys/mman.h>

#include "utils/memutils.h"

#include "agg/star/star.h"

static inline uint32
sift_star_pay_width(const SiftStarShape *sh, int pay)
{
	return sh->pcls[pay] == SSC_INT && sh->pwidth[pay] != 0 ? sh->pwidth[pay] : 8;
}

static inline bool
sift_star_dense_has(const SiftStarDim *d, uint64 s)
{
	return (d->dhas[s >> 6] >> (s & 63)) & 1;
}

/* the row (1-based) of key k, 0 when the table holds none */
static inline uint32
sift_star_dense_row(const SiftStarDim *d, int64 k)
{
	const uint64 s = (uint64) k - (uint64) d->dbase;

	return s < d->dcap && sift_star_dense_has(d, s) ? (uint32) s + 1 : 0;
}

/* the value of payload column pay of row i (0-based) as the hash form holds it: an int64, the bits of a float8 or the offset of a string in the arena */
static inline uint64
sift_star_dense_bits(const SiftStarDim *d, int pay, uint32 i)
{
	switch (sift_star_pay_width(&d->shape, pay))
	{
		case 1:
			return (uint64) (int64) ((const int8 *) d->dpay[pay])[i];
		case 2:
			return (uint64) (int64) ((const int16 *) d->dpay[pay])[i];
		case 4:
			return (uint64) (int64) ((const int32 *) d->dpay[pay])[i];
		default:
			return ((const uint64 *) d->dpay[pay])[i];
	}
}

static inline uint64
sift_star_pay_bits(const SiftStarDim *d, int pay, uint32 i)
{
	return d->dense ? sift_star_dense_bits(d, pay, i) : d->col[d->shape.nkeys + pay][i];
}
#include "test/common/check.h"
#include "test/common/pgshim.h"

#define BIG		((Size) 520 << 20)

typedef struct Fill
{
	SiftStarDim d;
	const char *bytes;
	bool		second_fits;
} Fill;

static SiftStarRow
row_of(const char *p, uint32 len)
{
	SiftStarRow r = {0};

	r.key_p[0] = p;
	r.key_len[0] = len;
	return r;
}

static void
fill(void *arg)
{
	Fill	   *f = arg;
	SiftStarShape sh = {.mode = SAGG_J_INNER_EQUI,.nkeys = 1,.kcls = {SSC_STR},.budget = UINT64_MAX};
	SiftStarRow r = row_of(f->bytes, BIG);

	sift_star_dim_init(&f->d, &sh);
	SIFT_CHECK(sift_star_dim_add(&f->d, &r));
	r = row_of(f->bytes, 16);
	f->second_fits = sift_star_dim_add(&f->d, &r);
}

static void
test_arena_past_one_allocation_is_refused(void)
{
	Fill		f = {.bytes = mmap(NULL, BIG, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0)};

	SIFT_CHECK(f.bytes != MAP_FAILED);
	SIFT_CHECKF(pgshim_try(fill, &f), "a row past one allocation failed: %s", pgshim_errmsg);
	SIFT_CHECKF(!f.second_fits, "a row that doubles the arena past MaxAllocSize was taken");
	munmap((void *) f.bytes, BIG);
	pgshim_reset();
}

static void
test_dense_payload_widens(void)
{
	const SiftStarShape shape = {.mode = SAGG_J_INNER_EQUI,.nkeys = 1,.kcls = {SSC_INT},.npay = 1,.pcls = {SSC_INT},.pwidth = {8},.budget = 65536};
	const int64 keys[] = {1, 12, 65, -35};
	const int64 values[] = {-128, 128, -32769, PG_INT64_MAX};
	const int pay[] = {0};
	SiftStarDim dim, view;

	sift_star_dim_init(&dim, &shape);
	for (int i = 0; i < lengthof(keys); i++)
	{
		SiftStarRow row = {.key_i = {keys[i]},.pay_i = {values[i]}};

		SIFT_CHECK(sift_star_dim_add(&dim, &row));
		SIFT_CHECK(dim.dense);
		SIFT_CHECK(sift_star_pay_width(&dim.shape, 0) == (1U << i));
		sift_star_dim_view(&view, &dim, &shape, pay);
		for (int k = 0; k <= i; k++)
		{
			uint32 at = sift_star_dense_row(&view, keys[k]);

			SIFT_CHECK(at > 0);
			SIFT_CHECK((int64) sift_star_pay_bits(&view, 0, at - 1) == values[k]);
		}
	}
	sift_star_dim_free(&dim);
}

int
main(void)
{
	pgshim_keep();
	test_dense_payload_widens();
	test_arena_past_one_allocation_is_refused();
	return sift_check_summary();
}
