#ifndef SIFT_AGG_SESSION_H
#define SIFT_AGG_SESSION_H

#include "catalog/pg_type_d.h"
#include "nodes/nodes.h"

static inline bool
sift_agg_guc_independent_io_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID || t == BOOLOID ||
		t == TEXTOID || t == VARCHAROID || t == BPCHAROID || t == NAMEOID || t == NUMERICOID;
}

static inline bool
sift_agg_guc_independent_in_type(Oid t)
{
	return sift_agg_guc_independent_io_type(t) || t == FLOAT4OID || t == FLOAT8OID;
}

extern bool sift_agg_session_dependent(Node *n);
extern bool sift_agg_packed_has_volatile(Node *n);

#endif
