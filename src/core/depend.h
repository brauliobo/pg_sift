/*
 * core/depend.h - the edges of pg_depend between an object and relations, read from either end: the relations that depend on the object, or the ones it
 * depends on.
 */
#ifndef SIFT_CORE_DEPEND_H
#define SIFT_CORE_DEPEND_H

#include "access/genam.h"
#include "utils/rel.h"

typedef struct SiftDependScan
{
	Relation	catalog;
	SysScanDesc scan;
	bool		dependents;
} SiftDependScan;

/* An edge: the relation at its other end and that end's column, the column of the object scanned (0: the whole object) and the dependency type */
typedef struct SiftDependEdge
{
	Oid			rel;
	int32		rel_subid;
	int32		subid;
	char		deptype;
} SiftDependEdge;

extern void sift_depend_scan_begin(SiftDependScan *s, Oid classid, Oid objid, bool dependents);
extern bool sift_depend_scan_next(SiftDependScan *s, SiftDependEdge *e);
extern void sift_depend_scan_end(SiftDependScan *s);

#endif
