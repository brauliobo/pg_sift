/*
 * col/f2/store/op_bridge.h - the PostgreSQL primitives a Rust state machine of the store, the lookup and the tier calls back into: one op of a
 * SIFT_HOST_TRY switch per primitive, with two arguments and up to two words of answer.
 */
#ifndef SIFT_COL_F2_STORE_OP_BRIDGE_H
#define SIFT_COL_F2_STORE_OP_BRIDGE_H

#include "host_pg/ffi_pg.h"

typedef SiftStatus (*SiftStoreOp) (void *ctx, int op, int64 a, int64 b, int64 *out, SiftErrBuf *err);

#endif							/* SIFT_COL_F2_STORE_OP_BRIDGE_H */
