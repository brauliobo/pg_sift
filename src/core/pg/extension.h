#ifndef SIFT_CORE_PG_EXTENSION_H
#define SIFT_CORE_PG_EXTENSION_H

#include "storage/bufmgr.h"

extern Buffer sift_pg_extend_to(Relation rel, BufferAccessStrategy strategy, BlockNumber block);

extern void sift_pg_lock_extension(Relation rel);

extern uint32 sift_pg_extend_by(Relation rel, uint32 count);

#endif
