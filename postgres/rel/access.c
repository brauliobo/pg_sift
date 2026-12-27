#include "postgres/ffi.h"
#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "utils/rel.h"

SiftStatus sift_pg_index_close(Relation rel, LOCKMODE mode, SiftErrBuf *err) { SIFT_LEAF_TRY(index_close(rel, mode)); }
SiftStatus sift_pg_index_close_no_lock(Relation rel, SiftErrBuf *err) { SIFT_LEAF_TRY(index_close(rel, NoLock)); }
SiftStatus sift_pg_table_close(Relation rel, LOCKMODE mode, SiftErrBuf *err) { SIFT_LEAF_TRY(table_close(rel, mode)); }
SiftStatus sift_pg_table_close_no_lock(Relation rel, SiftErrBuf *err) { SIFT_LEAF_TRY(table_close(rel, NoLock)); }
SiftStatus sift_pg_relation_close(Relation rel, LOCKMODE mode, SiftErrBuf *err) { SIFT_LEAF_TRY(relation_close(rel, mode)); }

SiftStatus sift_pg_rel_nblocks(Relation rel, BlockNumber *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = RelationGetNumberOfBlocks(rel)); }
