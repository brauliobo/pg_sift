#ifndef SIFT_F1_REL_OPS_H
#define SIFT_F1_REL_OPS_H

#include "col/am.h"

extern int sift_f1_max_leaves(void);
extern void sift_f1_init_rel(Relation index, SiftColRel *r, const SiftColDef *defs, char **names);
extern bool sift_f1_stored_layout(Relation index, uint32 *hash, uint32 *flags);
extern bool sift_f1_rekey_layout(Relation index, const SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to);
extern void sift_f1_alter_check(Relation index, Datum before);
extern int sift_f1_derived_leaves(Relation index, SiftColRel *r, SiftColDef *defs, int n, int max);
extern void sift_f1_check_build_features(Relation heap, Relation index);

#endif
