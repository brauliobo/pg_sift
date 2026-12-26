/*
 * col/f2/scope/lz4file.h - block-compressed LZ4 BufFile writer/reader for
 * parallel and fused scope build intermediates (SharedFileSet or local temp files).
 */
#ifndef SIFT_F2_SCOPE_LZ4FILE_H
#define SIFT_F2_SCOPE_LZ4FILE_H

#include "col/f2/scope/spill.h"

typedef SiftScopeSpill SiftLz4Writer;
typedef SiftScopeSpill SiftLz4Reader;

/* Flushes final block and trailer; returns total physical bytes written to f */
extern uint64 sift_lz4w_finish(SiftLz4Writer *w);

/* Opens a finished LZ4 BufFile using disk_len (no SEEK_END required) */
extern void sift_lz4r_open(SiftLz4Reader *r, BufFile *f, uint64 disk_len);

#endif							/* SIFT_F2_SCOPE_LZ4FILE_H */
