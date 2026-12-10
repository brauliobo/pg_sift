#ifndef SIFT_TABLE_UTILITY_BUILD_H
#define SIFT_TABLE_UTILITY_BUILD_H

#include "nodes/nodes.h"

extern void sift_tbl_wake_built_index(Oid oid);
extern void sift_tbl_wake_concurrent_build(Node *parse, bool reindex);

#endif
