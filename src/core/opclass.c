/*
 * core/opclass.c - GetDefaultOpClass scans pg_opclass with an index scan of the catalog on every call (8 to 13 buffers of a plan), so the answer is kept for the
 * types seen since pg_opclass, pg_type or pg_cast last changed, as a lookup of a syscache is.
 */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "core/catmemo.h"
#include "core/opclass.h"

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
	static SiftCatMemo opclass_memo_ring = SIFT_CATMEMO_SYSCACHES(CLAOID, TYPEOID, CASTSOURCETARGET);
	const uint64 gen = sift_catmemo_begin(&opclass_memo_ring);
	Oid			opclass;

	for (int i = 0; i < OPCLASS_MEMO_N; i++)
		if (memo[i].type == type && memo[i].gen == gen)
			return memo[i].opclass;
	opclass = GetDefaultOpClass(type, BTREE_AM_OID);
	if (sift_catmemo_valid(&opclass_memo_ring, gen))
		memo[SIFT_CATMEMO_SLOT(opclass_memo_ring, OPCLASS_MEMO_N)] = (struct OpclassMemo) {type, gen, opclass};
	return opclass;
}

Oid
sift_default_btree_opfamily(Oid type)
{
	const Oid	opclass = sift_default_btree_opclass(type);

	return OidIsValid(opclass) ? get_opclass_family(opclass) : InvalidOid;
}
