#ifndef SIFT_BM25_FACET_BUFFER_H
#define SIFT_BM25_FACET_BUFFER_H

#include "postgres.h"
#include "utils/tuplesort.h"
#include "bm25/eval/eval.h"

typedef struct SiftFacetBuffer
{
	Tuplesortstate *ordered;
	bytea	   *next;
} SiftFacetBuffer;

typedef void (*SiftFacetVisit) (void *arg, SiftKey key, const char *term, int len);

extern void sift_facet_buffer_count(SiftFacetBuffer *b, SiftIndexState *st, uint32 cutoff, int kb, SiftFacetVisit visit, void *arg);
extern void sift_facet_buffer_close(SiftFacetBuffer *b);

#endif
