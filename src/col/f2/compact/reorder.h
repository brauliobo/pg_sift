#ifndef SIFT_COMPACT_REORDER_H
#define SIFT_COMPACT_REORDER_H

#include "col/f2/compact/compact.h"

typedef struct SiftCompactReorder SiftCompactReorder;

extern SiftCompactReorder *sift_compact_reorder_begin(const SiftPartSpec *spec, Size budget);
extern void sift_compact_reorder_add(SiftCompactReorder *s, const SiftRowBuf *rb);
extern void sift_compact_reorder_sort(SiftCompactReorder *s);
extern bool sift_compact_reorder_next(SiftCompactReorder *s, SiftEpochSink *es, const SiftCompactCut *cut, SiftEpochNewRbFn new_rb, void *rb_ctx);
extern void sift_compact_reorder_end(SiftCompactReorder *s);

#endif
