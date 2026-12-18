/*
 * core/opclass.c - GetDefaultOpClass scans pg_opclass with an index scan of the catalog on every call (8 to 13 buffers of a plan), so the answer is kept for the
 * types seen since the catalogs last changed, as a lookup of a syscache is. The memo is keyed by syscache callbacks (pg_opclass, pg_type, pg_cast) rather than by sinval, so a
 * transaction holding an XID keeps it and its own DDL still invalidates it.
 */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "core/catmemo.h"
#include "core/dispatch.h"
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
	static SiftCatMemo opclass_memo_ring = {.syscache = true};
	static bool hooked;
	SiftCatMemoSnap snap;
	Oid			opclass;

	if (!hooked)
	{
		sift_syscache_register(CLAOID, sift_catmemo_inval, PointerGetDatum(&opclass_memo_ring));
		sift_syscache_register(TYPEOID, sift_catmemo_inval, PointerGetDatum(&opclass_memo_ring));
		sift_syscache_register(CASTSOURCETARGET, sift_catmemo_inval, PointerGetDatum(&opclass_memo_ring));
		hooked = true;
	}
	snap = sift_catmemo_begin(&opclass_memo_ring);
	if (snap.keep)
		for (int i = 0; i < OPCLASS_MEMO_N; i++)
			if (memo[i].type == type && memo[i].gen == snap.gen)
				return memo[i].opclass;
	opclass = GetDefaultOpClass(type, BTREE_AM_OID);
	if (sift_catmemo_valid(&opclass_memo_ring, snap))
		memo[SIFT_CATMEMO_SLOT(opclass_memo_ring, OPCLASS_MEMO_N)] = (struct OpclassMemo) {type, snap.gen, opclass};
	return opclass;
}

Oid
sift_default_btree_opfamily(Oid type)
{
	const Oid	opclass = sift_default_btree_opclass(type);

	return OidIsValid(opclass) ? get_opclass_family(opclass) : InvalidOid;
}
