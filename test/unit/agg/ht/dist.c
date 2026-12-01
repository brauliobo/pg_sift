/*
 * agg/ht/dist.c - distinct value set (SiftDistSet) near/past 1 GiB and 32-bit chunk packing.
 */
#include "postgres.h"

#include "agg/ht/dist.c"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NEAR_1GB_LEN	(((uint32) 1 << 30) - 8)
#define LARGE_CHUNK		(((uint64) 1 << 30) + 24)

typedef struct AddArgs
{
	SiftDistSet *s;
	const void *bytes;
	uint32		len;
} AddArgs;

static void
add_hashed_op(void *arg)
{
	AddArgs    *a = arg;

	SIFT_CHECK(sift_dist_add_hashed(a->s, UINT64CONST(0x123456789abcdef0), a->bytes, a->len));
}

static void
test_near_1gb_value_alloc_huge(void)
{
	uint8	   *buf = calloc(1, NEAR_1GB_LEN);
	SiftDistSet *s = sift_dist_new();
	AddArgs		a = {.s = s,.bytes = buf,.len = NEAR_1GB_LEN};
	uint32		pos = 0;
	const uint8 *out = NULL;
	uint32		out_len = 0;

	SIFT_CHECK(buf != NULL);
	buf[0] = 0x5a;
	buf[NEAR_1GB_LEN - 1] = 0xa5;
	SIFT_CHECKF(pgshim_try(add_hashed_op, &a), "near-1GB distinct entry failed: %s", pgshim_errmsg);
	SIFT_CHECK(sift_dist_count(s) == 1 && s->nchunk == 1 && s->arena_cap == (uint64) NEAR_1GB_LEN + 16);
	SIFT_CHECK(sift_dist_next_bytes(s, &pos, &out, &out_len) && out_len == NEAR_1GB_LEN && out[0] == 0x5a && out[out_len - 1] == 0xa5);
	sift_dist_free(s);
	free(buf);
	pgshim_reset();
}

static void
test_32bit_chunk_packing(void)
{
	SiftDistSet *s = sift_dist_new();
	uint64		at0,
				at1,
				at2;
	const DistEntry *e0,
			   *e1,
			   *e2;

	s->chunk = palloc(sizeof(uint8 *));
	s->chunk_cap = 1;
	s->nchunk = 1;
	s->chunk[0] = MemoryContextAllocHuge(s->cxt, LARGE_CHUNK);
	s->arena_cap = LARGE_CHUNK;
	s->arena_bytes = LARGE_CHUNK;

	at0 = arena_put(s, 0x1111, "first", 5);
	s->arena_used = (uint64) 1 << 30;
	at1 = arena_put(s, 0x2222, "second", 6);
	at2 = arena_put(s, 0x3333, "third", 5);

	SIFT_CHECK(s->nchunk == 2);
	SIFT_CHECK((at1 >> 32) == 0 && (at1 & (((uint64) 1 << 32) - 1)) == ((uint64) 1 << 30));
	e0 = entry_at(s, at0 + 1);
	e1 = entry_at(s, at1 + 1);
	e2 = entry_at(s, at2 + 1);
	SIFT_CHECK(e0->len == 5 && memcmp(e0->bytes, "first", 5) == 0);
	SIFT_CHECK(e1->len == 6 && memcmp(e1->bytes, "second", 6) == 0);
	SIFT_CHECK(e2->len == 5 && memcmp(e2->bytes, "third", 5) == 0);
	sift_dist_free(s);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_near_1gb_value_alloc_huge();
	test_32bit_chunk_packing();
	return sift_check_summary();
}
