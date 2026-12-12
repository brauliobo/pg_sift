/*
 * core/collation.c - see collation.h.
 */
#include "postgres.h"

#include "mb/pg_wchar.h"
#include "utils/formatting.h"

#include "core/collation.h"
#include "core/compat.h"

bool
sift_collation_ascii_lower(Oid collid)
{
	static Oid	cached_collid = InvalidOid;
	static bool cached_ok = false;

	if (collid == InvalidOid)
		return false;
	if (sift_ctype_is_c(collid))
		return true;
	if (collid == cached_collid)
		return cached_ok;
	if (GetDatabaseEncoding() != PG_UTF8 || !sift_collation_deterministic(collid))
	{
		cached_collid = collid;
		cached_ok = false;
		return false;
	}
	{
		char	   *low = str_tolower("ABCDEFGHIJKLMNOPQRSTUVWXYZ", 26, collid);
		bool		ok = strcmp(low, "abcdefghijklmnopqrstuvwxyz") == 0;

		pfree(low);
		cached_collid = collid;
		cached_ok = ok;
		return ok;
	}
}
