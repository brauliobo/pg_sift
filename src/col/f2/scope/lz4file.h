/*
 * col/f2/scope/lz4file.h - block-compressed LZ4 BufFile writer/reader for
 * parallel and fused scope build intermediates (SharedFileSet or local temp files).
 */
#ifndef SIFT_F2_SCOPE_LZ4FILE_H
#define SIFT_F2_SCOPE_LZ4FILE_H

#include "col/f2/scope/spill.h"

typedef SiftScopeSpill SiftLz4Writer;
typedef SiftScopeSpill SiftLz4Reader;

extern void sift_lz4w_init(SiftLz4Writer *w, BufFile *f, MemoryContext mcxt);
extern void sift_lz4w_write(void *arg, const void *bytes, uint64 len);
/* Flushes final block and trailer; returns total physical bytes written to f */
extern uint64 sift_lz4w_finish(SiftLz4Writer *w);

/* Opens a finished LZ4 BufFile using disk_len (no SEEK_END required) */
extern void sift_lz4r_open(SiftLz4Reader *r, BufFile *f, uint64 disk_len);
extern void sift_lz4r_read(void *arg, uint64 off, uint64 len, void *dst);
extern void sift_lz4r_close(SiftLz4Reader *r);

#endif							/* SIFT_F2_SCOPE_LZ4FILE_H */
