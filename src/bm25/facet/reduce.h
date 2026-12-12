#ifndef SIFT_BM25_FACET_REDUCE_H
#define SIFT_BM25_FACET_REDUCE_H

#include "postgres.h"
#include "nodes/execnodes.h"

typedef struct SiftFacetReduce SiftFacetReduce;

extern SiftFacetReduce *sift_facet_begin(MemoryContext owner, ReturnSetInfo *rsinfo, int64 lim, bool partial, int source_kb);
extern void sift_facet_put(SiftFacetReduce *r, const char *term, int len, int64 count);
extern void sift_facet_finish(SiftFacetReduce *r, int64 missing);

#endif
