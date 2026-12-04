/*
 * test/unit/col/shred/held_int.c - the integer a jsonb value kept aside by the shredder holds (col/shred/pg.c, sift_shred_held_int) is read from a payload whose
 * 4-byte header says its length: a payload shorter than a header and a root, longer than an allocation, or whose header disagrees with its length is corrupt
 * data, raised before a byte of it is copied or read as a jsonb. No payload holds no integer. Each payload is an allocation of exactly its length.
 */
#include "postgres.h"

#include <stdlib.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/shred/pg.h"

typedef struct Held
{
	const char *pay;
	uint32		len;
	int64		v;
	bool		held;
} Held;

static void
held(void *arg)
{
	Held	   *h = arg;

	h->held = sift_shred_held_int(h->pay, h->len, &h->v);
}

/* a payload of len bytes, of which the first `have` are there (the rest is past the allocation: never read) */
static void
check_corrupt(const char *what, uint32 hdr_len, uint32 have, uint32 len)
{
	char	   *p = malloc(Max(have, 1));
	Held		h = {.pay = p,.len = len};

	memset(p, 0, Max(have, 1));
	if (have >= VARHDRSZ)
		SET_VARSIZE(p, hdr_len);
	SIFT_CHECKF(!pgshim_try(held, &h) && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED, "%s: %s", what, pgshim_errmsg);
	free(p);
}

int
main(void)
{
	Held		none = {.pay = NULL,.len = 12};

	SIFT_CHECK(pgshim_try(held, &none) && !none.held);
	check_corrupt("empty", 0, 0, 0);
	check_corrupt("a header only", VARHDRSZ, VARHDRSZ, VARHDRSZ);
	check_corrupt("a header and less than a root", 7, 7, 7);
	check_corrupt("a header longer than the payload", 64, 16, 16);
	check_corrupt("a header shorter than the payload", 12, 16, 16);
	check_corrupt("past an allocation", 16, 16, MaxAllocSize + 1);
	return sift_check_summary();
}
