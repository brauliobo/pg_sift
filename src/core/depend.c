/*
 * core/depend.c - the edges of pg_depend between an object and relations (see core/depend.h).
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/table.h"
#include "catalog/pg_class.h"
#include "catalog/pg_depend.h"
#include "utils/fmgroids.h"

#include "core/depend.h"

/* dependents: the edges that reference the object (classid, objid); else the edges it has to others */
void
sift_depend_scan_begin(SiftDependScan *s, Oid classid, Oid objid, bool dependents)
{
	ScanKeyData key[2];

	s->dependents = dependents;
	s->catalog = table_open(DependRelationId, AccessShareLock);
	ScanKeyInit(&key[0], dependents ? Anum_pg_depend_refclassid : Anum_pg_depend_classid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(classid));
	ScanKeyInit(&key[1], dependents ? Anum_pg_depend_refobjid : Anum_pg_depend_objid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(objid));
	s->scan = systable_beginscan(s->catalog, dependents ? DependReferenceIndexId : DependDependerIndexId, true, NULL, lengthof(key), key);
}

/* The next edge whose other end is a relation; false at the end */
bool
sift_depend_scan_next(SiftDependScan *s, SiftDependEdge *e)
{
	HeapTuple	tup;

	while (HeapTupleIsValid(tup = systable_getnext(s->scan)))
	{
		Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);

		if ((s->dependents ? d->classid : d->refclassid) != RelationRelationId)
			continue;
		*e = s->dependents ? (SiftDependEdge) {d->objid, d->objsubid, d->refobjsubid, d->deptype} :
			(SiftDependEdge) {d->refobjid, d->refobjsubid, d->objsubid, d->deptype};
		return true;
	}
	return false;
}

void
sift_depend_scan_end(SiftDependScan *s)
{
	systable_endscan(s->scan);
	table_close(s->catalog, AccessShareLock);
}
