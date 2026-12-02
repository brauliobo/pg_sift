/*
 * core/opclass.c - GetDefaultOpClass scans pg_opclass with an index scan of the catalog on every call (8 to 13 buffers of a plan), so the answer is kept for the
 * types seen since the catalogs last changed, as a lookup of a syscache is.
 */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "storage/sinval.h"
#include "utils/lsyscache.h"

#include "core/opclass.h"
#include "core/ring.h"

#define OPCLASS_MEMO_N 8

Oid
sift_default_btree_opclass(Oid type)
{
	static struct OpclassMemo
	{
		Oid			type;
		uint64		gen;
		Oid			opclass;
	}			memo[OPCLASS_MEMO_N];
	static SiftRing next;
	const uint64 gen = SharedInvalidMessageCounter;
	Oid			opclass;

	for (int i = 0; i < OPCLASS_MEMO_N; i++)
		if (memo[i].type == type && memo[i].gen == gen)
			return memo[i].opclass;
	opclass = GetDefaultOpClass(type, BTREE_AM_OID);
	memo[SIFT_RING_SLOT(next, OPCLASS_MEMO_N)] = (struct OpclassMemo) {type, gen, opclass};
	return opclass;
}

Oid
sift_default_btree_opfamily(Oid type)
{
	const Oid	opclass = sift_default_btree_opclass(type);

	return OidIsValid(opclass) ? get_opclass_family(opclass) : InvalidOid;
}
