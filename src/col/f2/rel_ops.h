#ifndef SIFT_F2_REL_OPS_H
#define SIFT_F2_REL_OPS_H

#include "col/am.h"

extern int sift_f2_max_leaves(void);
extern void sift_f2_init_rel(Relation index, SiftColRel *r, const SiftColDef *defs, char **names);
extern bool sift_f2_stored_layout(Relation index, uint32 *hash, uint32 *flags);
extern bool sift_f2_rekey_layout(Relation index, const SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to);
extern void sift_f2_alter_check(Relation index, Datum before);
extern bool sift_f2_take_leaves(Relation index);
/* A build writes the hash of the catalog: the hash a DDL statement of the transaction left for commit is not written over it */
extern void sift_f2_schema_hash_forget(Relation index);

#endif
