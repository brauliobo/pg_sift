/*
 * col/f2/choices.h - sift.index_choices(index) for a sift_col index or a sift_table of format major 2: what the build and the maintenance chose, read back from the file.
 */
#ifndef SIFT_COL_F2_CHOICES_H
#define SIFT_COL_F2_CHOICES_H

#include "postgres.h"

#include "fmgr.h"
#include "utils/relcache.h"

extern Datum sift_f2_index_choices(PG_FUNCTION_ARGS);

/* sift.col_sections of a relation of format major 2 (col/f2/inspect.c) */
extern Datum sift_f2_sections(PG_FUNCTION_ARGS);

struct SiftPart;
struct SiftChunkRef;

/* The chunk refs of every granule header of a part, never the chunk bodies: fn gets the column of each chunk (the _tid chunk is skipped) (col/f2/maint.c) */
extern void sift_f2_part_chunk_refs(Relation index, const struct SiftPart *part, void (*fn) (int col, const struct SiftChunkRef *ref, void *arg), void *arg);

#endif
