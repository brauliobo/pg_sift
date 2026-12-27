#ifndef SIFT_F2_REL_OPS_H
#define SIFT_F2_REL_OPS_H

#include "col/am.h"

/* A build writes the hash of the catalog: the hash a DDL statement of the transaction left for commit is not written over it */
extern void sift_f2_schema_hash_forget(Relation index);

#endif
