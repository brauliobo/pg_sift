/* col/f2/build/build.h - serial and parallel builds of Format 2 indexes. */
#ifndef SIFT_F2_BUILD_H
#define SIFT_F2_BUILD_H

#include "access/genam.h"
#include "access/tableam.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"
#include "utils/tuplesort.h"

typedef struct SiftF2Build SiftF2Build;

/*
 * ON COMMIT DELETE ROWS, and a TRUNCATE of a relation made in the transaction, keep its file and begin its generations, blocks and versions again: what the backend and the shared memory
 * hold of the file (rows staged, snapshots, pins, the pages of its pool, its leased generations, the caches keyed by them) names the contents before and goes with them
 */
extern void sift_f2_forget_file(Relation rel);

#endif							/* SIFT_F2_BUILD_H */
