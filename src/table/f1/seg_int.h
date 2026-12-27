/*
 * table/f1/seg_int.h - shared between the pieces of the column groups of a sift_table.
 */
#ifndef SIFT_SEG_INT_H
#define SIFT_SEG_INT_H

#include "col/codec/codec.h"
#include "col/pg.h"
#include "core/memtrack.h"
#include "table/f1/table.h"

struct SiftTblLayout {
	SiftColSchema *schema;
	int natts;
	int *leaf;
	int exc;
	SiftColShredAdapter *shred;
	int *first;
};

typedef struct VerGroup {
	uint64 gen;
	uint32 nsb;
	uint32 *sb;
	SiftColVerSum *sum;
} VerGroup;

#define SIFT_TBL_FETCH_SCANS 256

struct SiftTblGroupCache {
	uint64 pkey;
	SiftColLeafStats *pls;
};

typedef struct SealWriter {
	Relation rel;
	const SiftTblLayout *l;
	const SiftCcPolicy *policy;
	MemoryContext cxt;
	SiftColBatch *batch;
	SiftWriteTarget *wt;
	SiftColSegWriter *w;
	uint64 expect;
	int format;
	Size budget;
} SealWriter;

extern const SiftTblLayout *layout_of(Relation rel, SiftTblRel *st);
extern SiftColSchema *schema_of(Relation rel, SiftTblRel *st, const SiftSegEntry *e);

static inline bool dir_pressure(const SiftTblRel *st) {
	return st->dir->nsegs > sift_tbl_max_segments / 2;
}

#endif
