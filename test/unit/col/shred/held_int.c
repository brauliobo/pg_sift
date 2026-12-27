/*
 * test/unit/col/shred/held_int.c - the integer a jsonb value kept aside by the shredder holds (col/shred/pg.c, sift_shred_held_int) is read from a payload whose
 * 4-byte header says its length: a payload shorter than a header and a root, longer than an allocation, or whose header disagrees with its length is corrupt
 * data, raised before a byte of it is copied or read as a jsonb; so is a raw scalar root of other than one element, or whose entry or numeric runs past the
 * payload. No payload holds no integer. Each payload is an allocation of exactly its length.
 */
#include "postgres.h"

#include <stdlib.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/shred/ffi.h"
#include "utils/jsonb.h"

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

static void
check_corrupt_at(const char *what, const char *p, uint32 len)
{
	Held		h = {.pay = p,.len = len};

	SIFT_CHECKF(!pgshim_try(held, &h) && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED, "%s: %s", what, pgshim_errmsg);
}

/* a payload of len bytes, of which the first `have` are there (the rest is past the allocation: never read) */
static void
check_corrupt(const char *what, uint32 hdr_len, uint32 have, uint32 len)
{
	char	   *p = malloc(Max(have, 1));

	memset(p, 0, Max(have, 1));
	if (have >= VARHDRSZ)
		SET_VARSIZE(p, hdr_len);
	check_corrupt_at(what, p, len);
	free(p);
}

/* a payload of len bytes whose root header is root, followed by the entry je (when len holds it) and a body whose first word is word: its root is the lie */
static void
check_root(const char *what, uint32 len, uint32 root, JEntry je, uint32 word)
{
	char	   *p = malloc(len);

	memset(p, 0, len);
	SET_VARSIZE(p, len);
	memcpy(p + VARHDRSZ, &root, sizeof(root));
	if (len >= 12)
		memcpy(p + 8, &je, sizeof(je));
	if (len >= 16)
		memcpy(p + 12, &word, sizeof(word));
	check_corrupt_at(what, p, len);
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
	check_root("a scalar root and no entry", 8, JB_FARRAY | JB_FSCALAR | 1, 0, 0);
	check_root("a scalar root marked an object", 16, JB_FARRAY | JB_FSCALAR | JB_FOBJECT | 1, JENTRY_ISNUMERIC | 4, 0);
	check_root("a scalar root of two", 16, JB_FARRAY | JB_FSCALAR | 2, JENTRY_ISNUMERIC | 4, 0);
	check_root("an entry past the payload", 16, JB_FARRAY | JB_FSCALAR | 1, JENTRY_ISSTRING | 5, 0);
	check_root("a numeric of no bytes", 12, JB_FARRAY | JB_FSCALAR | 1, JENTRY_ISNUMERIC, 0);
	check_root("a numeric longer than its entry", 16, JB_FARRAY | JB_FSCALAR | 1, JENTRY_ISNUMERIC | 4, 64 << 2);
	check_root("a scalar root not marked an array", 8, JB_FSCALAR | 1, 0, 0);
	check_root("a numeric whose header says less than a header", 16, JB_FARRAY | JB_FSCALAR | 1, JENTRY_ISNUMERIC | 4, 0);
	check_root("a container in a scalar", 16, JB_FARRAY | JB_FSCALAR | 1, JENTRY_ISCONTAINER | 4, 0);
	return sift_check_summary();
}
