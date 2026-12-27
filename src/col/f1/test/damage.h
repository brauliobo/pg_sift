#include "col/f1/seg/seg.h"

typedef struct FlipCtx {
	Relation index;
	const SiftSegEntry *entry;
	uint64 at;
	uint8 mask;
	MemoryContext cx;
	bool super_only;
} FlipCtx;

extern void sift_test_flip_segment(void *arg);
