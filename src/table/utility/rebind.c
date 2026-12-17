/*
 * table/utility/rebind.c - the rows of the catalogs of the extension that name an index by OID (sift.tier_policies) follow it when REINDEX CONCURRENTLY builds it again under a new OID.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "catalog/index.h"
#include "catalog/namespace.h"
#include "catalog/pg_class.h"
#include "catalog/pg_type_d.h"
#include "executor/spi.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

#include "core/owner_sql.h"
#include "core/steps.h"
#include "table/utility/rebind.h"

/* An index that a catalog of the extension names by OID (sift.tier_policies), as it was before REINDEX CONCURRENTLY built it again */
typedef struct Rebuilt
{
	Oid			relid;
	Oid			table;
	Oid			nsp;
	NameData	name;
} Rebuilt;

typedef struct RebuiltRead
{
	MemoryContext cx;
	List	   *out;
} RebuiltRead;

/* The two catalogs read with the policies: a database without the extension, or with the SQL of a version before them, has none */
static Oid
rebind_catalog(void)
{
	Oid			nsp = get_namespace_oid("sift", true);

	return OidIsValid(nsp) ? get_relname_relid("tier_policies", nsp) : InvalidOid;
}

static void
read_rebuilt(void *arg)
{
	RebuiltRead *r = arg;
	MemoryContext old = MemoryContextSwitchTo(r->cx);

	for (uint64 i = 0; i < SPI_processed; i++)
	{
		bool		isnull;
		Oid			relid = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &isnull));
		HeapTuple	tp = SearchSysCache1(RELOID, ObjectIdGetDatum(relid));
		Oid			table = IndexGetRelation(relid, true);
		Rebuilt    *b;

		if (!HeapTupleIsValid(tp))
			continue;
		if (((Form_pg_class) GETSTRUCT(tp))->relkind == RELKIND_INDEX && OidIsValid(table))
		{
			b = palloc(sizeof(Rebuilt));
			*b = (Rebuilt) {relid, table, ((Form_pg_class) GETSTRUCT(tp))->relnamespace, ((Form_pg_class) GETSTRUCT(tp))->relname};
			r->out = lappend(r->out, b);
		}
		ReleaseSysCache(tp);
	}
	MemoryContextSwitchTo(old);
}

/*
 * The indexes the catalogs of the extension name, read before REINDEX CONCURRENTLY: it builds each index it rebuilds under a new OID, gives it the name of the old one and drops that one without
 * the event triggers of a DROP, so only the name and the table tie the two
 */
List *
sift_tbl_rebind_read(bool concurrent)
{
	Oid			catalog = concurrent ? rebind_catalog() : InvalidOid;
	RebuiltRead r = {CurrentMemoryContext, NIL};

	if (OidIsValid(catalog))
		sift_owner_sql(catalog, &(SiftOwnerSql) {.sql = "SELECT relid::pg_catalog.oid FROM sift.tier_policies",
					   .read_only = true,.expect = SPI_OK_SELECT,.rows = read_rebuilt,.out = &r});
	return r.out;
}

/* The index REINDEX CONCURRENTLY built in place of b: once b is gone, the index of its table that has its name */
static Oid
rebuilt_as(const Rebuilt *b)
{
	Oid			relid = SearchSysCacheExists1(RELOID, ObjectIdGetDatum(b->relid)) ? InvalidOid : get_relname_relid(NameStr(b->name), b->nsp);

	return OidIsValid(relid) && get_rel_relkind(relid) == RELKIND_INDEX && IndexGetRelation(relid, true) == b->table ? relid : InvalidOid;
}

static const char *const rebind_sql[] = {
	"UPDATE sift.tier_policies SET relid = $2 WHERE relid::pg_catalog.oid = $1",
};

/*
 * The rows of each rebuilt index name the new one: its policy keeps its scope, so the sweep of the new index finds the objects of the
 * old one (another relfilenumber) unnamed and deletes them as it deletes those of a REINDEX
 */
void
sift_tbl_rebind_rebuilt(List *named)
{
	SIFT_LINEAR_WALK(walk, list_length(named));
	foreach_ptr(Rebuilt, b, named)
	{
		Oid			to = rebuilt_as(b);
		Oid			types[] = {OIDOID, OIDOID};
		Datum		values[] = {ObjectIdGetDatum(b->relid), ObjectIdGetDatum(to)};

		SIFT_WALK_STEP(walk);
		if (OidIsValid(to))
			for (int i = 0; i < (int) lengthof(rebind_sql); i++)
				sift_owner_sql(rebind_catalog(), &(SiftOwnerSql) {.sql = rebind_sql[i],.nargs = 2,.types = types,.values = values,.expect = SPI_OK_UPDATE});
	}
}
