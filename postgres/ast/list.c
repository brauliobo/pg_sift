#include "postgres/ffi.h"
#include "nodes/pg_list.h"

uint64 sift_pg_list_length(const List *l) { return (uint64) list_length(l); }

SiftStatus sift_pg_lappend(List *l, void *d, List **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = lappend(l, d)); }
SiftStatus sift_pg_lappend_oid(List *l, Oid v, List **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = lappend_oid(l, v)); }

SiftStatus sift_pg_list_free(List *list, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(list_free(list));
}
