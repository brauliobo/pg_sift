#ifndef SIFT_MANIFEST_BATCH_H
#define SIFT_MANIFEST_BATCH_H

#include "core/f2/manifest/manifest.h"

typedef struct SiftManifestBatch SiftManifestBatch;

extern SiftManifestBatch *sift_manifest_batch_begin(Relation rel, const SiftPartitionEntry *before, uint64 version, uint32 key_sig);
extern void sift_manifest_batch_put(SiftManifestBatch *batch, const SiftPartDesc *part);
extern void sift_manifest_batch_expect(SiftManifestBatch *batch, const SiftPartDesc *input, uint32 dv_len);
extern void sift_manifest_batch_retire(SiftManifestBatch *batch, const SiftExtent *ext, int n);
extern bool sift_manifest_batch_publish(SiftManifestBatch *batch, volatile bool *committed);
extern void sift_manifest_batch_end(SiftManifestBatch *batch);

#endif
