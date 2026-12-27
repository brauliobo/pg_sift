/*
 * col/granule/filter_stubs.c - the symbols that the filters of a granule and the predicate code under them reach and test_filter does not run: the dictionaries and chunks of the retired f1 reader that ctest.c serves for the units of a segment, and the collations of the catalog (the fixture's columns have none).
 */
#include "postgres.h"

#include "col/f2/pred/ffi.h"
#include "utils/formatting.h"

#include "test/common/pgshim.h"

int			work_mem = 4096;

#define UNREACHED(name) \
	void name(void) { pgshim_unreached(#name); }

int
sift_colw_alts(const SiftColWTest *t, const SiftColPred *alt[2], int npred[2])
{
	pgshim_unreached("sift_colw_alts");
}

Datum
sift_col_numeric_exception(const char *xp, uint32 xplen)
{
	pgshim_unreached("sift_col_numeric_exception");
}

UNREACHED(cc_open)
UNREACHED(istr_split)
UNREACHED(sift_cchunk_decode)
UNREACHED(sift_cchunk_decode_sel)
UNREACHED(sift_cchunk_strs)
int64
sift_cdict_find(SiftCDict *d, const char *s, uint32 len)
{
	pgshim_unreached("sift_cdict_find");
}

uint32
sift_cdict_match(SiftCDict *d, SiftColOp op, const SiftColValue *c, int nvals, uint64 *lut)
{
	pgshim_unreached("sift_cdict_match");
}
UNREACHED(sift_cstr_matches)
UNREACHED(sift_cstrs_contains)
bool
get_collation_isdeterministic(Oid collid)
{
	pgshim_unreached("get_collation_isdeterministic");
}

pg_locale_t
pg_newlocale_from_collation(Oid collid)
{
	pgshim_unreached("pg_newlocale_from_collation");
}

char *
str_tolower(const char *buff, size_t nbytes, Oid collid)
{
	pgshim_unreached("str_tolower");
}

#if PG_VERSION_NUM < 180000
bool
lc_collate_is_c(Oid collid)
{
	pgshim_unreached("lc_collate_is_c");
}
#endif
