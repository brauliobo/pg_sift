#ifndef SIFT_MANIFEST_BATCH_H
#define SIFT_MANIFEST_BATCH_H

#include "core/f2/manifest/manifest.h"

typedef struct SiftManifestBatch SiftManifestBatch;

extern SiftManifestBatch *sift_manifest_batch_begin(Relation rel, const SiftPartitionEntry *before, uint64 version, uint32 key_sig);
extern void sift_manifest_batch_put(SiftManifestBatch *batch, const SiftPartDesc *part);
extern void sift_manifest_batch_expect(SiftManifestBatch *batch, const SiftPartDesc *input, uint32 dv_len);
extern void sift_manifest_batch_retire(SiftManifestBatch *batch, const SiftExtent *ext, int n);
extern void sift_manifest_batch_set_scope_ref(SiftManifestBatch *batch, const SiftManifestScopeRef *ref);
extern bool sift_manifest_batch_publish(SiftManifestBatch *batch, volatile bool *committed);
extern void sift_manifest_batch_end(SiftManifestBatch *batch);
extern uint64 sift_manifest_batch_rewind(SiftManifestBatch *batch);
extern int sift_manifest_batch_next(SiftManifestBatch *batch, SiftExtent *out, int capacity);
extern uint64 sift_manifest_batch_packed_rewind(SiftManifestBatch *batch);
extern bool sift_manifest_batch_packed_next(SiftManifestBatch *batch, BlockNumber *block, uint16 *slot, uint64 *gen);

#endif
