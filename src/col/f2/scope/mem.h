/*
 * col/f2/scope/mem.h - a scope whose member is a text, varchar or uuid column in format major 2 (docs/COL-SCOPE.md "Key types"). The summary names a member by an int8, as for an integer member: its code in
 * the scope key store of the member column of the pairs relation, which a writer (the build, the refresh) fills with every member of the pairs and a reader only looks in. A row whose member the store lacks
 * and no pair has gained since is owned by no key, and leaves the cubes as a row of no member does.
 */
#ifndef SIFT_F2_SCOPE_MEM_H
#define SIFT_F2_SCOPE_MEM_H

#include "col/f2/scope/int.h"

typedef struct SiftF2Mem SiftF2Mem;

#endif							/* SIFT_F2_SCOPE_MEM_H */
