#ifndef SIFT_BM25_BRIDGE_POSTW_INT_H
#define SIFT_BM25_BRIDGE_POSTW_INT_H

/*
 * bm25/bridge/postw_int.h - Shared thin host glue types for
 * `bm25/bridge/{postw.c,postw_spool.c}` backed by `#![forbid(unsafe_code)]` Rust
 * (`sift_bm25::posting::postw_driver` via `flip1_bm25::postw_driver_ffi`).
 */
#include "bm25/bridge/host_try.h"
#include "bm25/kernels/kernels.h"
#include "bm25/posting/int.h"
#include "bm25/posting/posting.h"
#include "core/spill_gate.h"
#include "core/spool.h"

#define POSTW_NSLOTS 15

typedef struct RsPostw RsPostw;

typedef struct SiftPostwHostOps
{
    uint64     (*blob_max)(bool);
    SiftStatus (*check_interrupts)(SiftErrBuf *);
    uint64     (*sw_tell)(void *);
    SiftStatus (*sw_write)(void *, const uint8 *, size_t, SiftErrBuf *);
    SiftStatus (*sw_write_spool)(void *, int, bool, SiftErrBuf *);
    SiftStatus (*spool_init)(void *, size_t, size_t, bool, bool, bool, size_t, SiftErrBuf *);
    SiftStatus (*spool_open_slot)(void *, int, SiftErrBuf *);
    SiftStatus (*spool_write)(void *, int, const uint8 *, size_t, SiftErrBuf *);
    void       (*spool_close)(void *, int);
    void       (*spool_cleanup)(void *);
    SiftStatus (*ks_add)(void *, const uint64 *, uint32, SiftErrBuf *);
    bool       (*ks_spilled)(void *);
    SiftStatus (*ks_gate)(void *, SiftErrBuf *);
    SiftStatus (*ks_read_begin)(void *, SiftErrBuf *);
    SiftStatus (*ks_read_group)(void *, uint64 *, uint32 *, SiftErrBuf *);
    SiftStatus (*ks_encode_list)(void *, bool, bool, bool, uint64 *, SiftErrBuf *);
    void       (*ks_close)(void *);
    SiftStatus (*rawfile_reset_write)(void *, const uint8 *, size_t, SiftErrBuf *);
    SiftStatus (*rawfile_write)(void *, const uint8 *, size_t, SiftErrBuf *);
    SiftStatus (*rawfile_stream_pos)(void *, size_t, uint32, size_t *, SiftErrBuf *);
    void       (*rawfile_close)(void *);
    SiftStatus (*on_header)(void *, SiftTermInfo *, bool *, SiftErrBuf *);
    SiftStatus (*read_pos_source)(void *, uint8 *, size_t, size_t *, SiftErrBuf *);
} SiftPostwHostOps;

typedef struct TermSpoolHost
{
    SiftSpoolPool pool;
    SiftKeySpool  keys;
    SiftKeyRead   kread;
    SiftSpool    *slot[POSTW_NSLOTS];
} TermSpoolHost;

struct SiftPostingWriter
{
    SiftStreamWriter *sw;
    MemoryContext     mcxt;
    RsPostw          *rs;
    TermSpoolHost    *sp;
    BufFile          *rawfile;
    SiftPostingHeader hdr_cb;
    void             *hdr_arg;
    SiftPositionRead  pos_cb;
    void             *pos_arg;
};

extern const SiftPostwHostOps postw_host_ops;
extern uint8 *postw_mem_alloc_cb(void *arg, size_t len);

#endif
