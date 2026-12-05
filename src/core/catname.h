/*
 * core/catname.h - catalog lookups that must find their object: the lookup of PostgreSQL returns NULL for an object that is gone (dropped by another session between the plan and the
 * read), and the callers read through the result. These raise the error of a missing object.
 */
#ifndef SIFT_CORE_CATNAME_H
#define SIFT_CORE_CATNAME_H

#include "postgres.h"

#include "catalog/index.h"
#include "catalog/pg_class.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/relcache.h"
#include "utils/syscache.h"

static inline void
sift_rel_missing(Oid relid)
{
	ereport(ERROR, (errcode(ERRCODE_UNDEFINED_TABLE), errmsg("relation with OID %u does not exist", relid)));
}

/* The OID of a relation argument that must exist: a dropped regclass or 0 is a user error (42P01), not a failure of the code that opens it */
static inline Oid
sift_rel_must_exist(Oid relid)
{
	if (!SearchSysCacheExists1(RELOID, ObjectIdGetDatum(relid)))
		sift_rel_missing(relid);
	return relid;
}

/* The table whose rights cover a relation: the table of an index (partitioned or not), or the relation itself */
static inline Oid
sift_heap_of_rel(Oid relid)
{
	char		kind = get_rel_relkind(relid);
	Oid			heap = kind == RELKIND_INDEX || kind == RELKIND_PARTITIONED_INDEX ? IndexGetRelation(relid, true) : relid;

	if (kind == '\0' || !OidIsValid(heap))
		sift_rel_missing(relid);
	return heap;
}

/* A partitioned parent holds no rows and no parts: the commands on the parts of a sift_table are run on its partitions */
static inline void
sift_rel_reject_partitioned(Relation rel)
{
	if (rel->rd_rel->relkind == RELKIND_PARTITIONED_TABLE)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is a partitioned table, which holds no parts", RelationGetRelationName(rel)),
						errhint("Run it on the partitions of \"%s\".", RelationGetRelationName(rel))));
}

static inline Relation
sift_relation_get(Oid relid)
{
	Relation	rel = RelationIdGetRelation(relid);

	if (!RelationIsValid(rel))
		sift_rel_missing(relid);
	return rel;
}

static inline char *
sift_func_name(Oid funcid)
{
	char	   *name = get_func_name(funcid);

	if (name == NULL)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("function with OID %u does not exist", funcid)));
	return name;
}

static inline char *
sift_rel_name(Oid relid)
{
	char	   *name = get_rel_name(relid);

	if (name == NULL)
		sift_rel_missing(relid);
	return name;
}

static inline char *
sift_namespace_name(Oid nspid)
{
	char	   *name = get_namespace_name(nspid);

	if (name == NULL)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_SCHEMA), errmsg("schema with OID %u does not exist", nspid)));
	return name;
}

#endif
