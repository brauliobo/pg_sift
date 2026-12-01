/*
 * col/codec/decode_int.h - what the files of the chunk codec share
 * the statics one file of the codec calls from another
 */
#ifndef SIFT_COL_CODEC_DECODE_INT_H
#define SIFT_COL_CODEC_DECODE_INT_H

#include "col/codec/int.h"

extern void cc_node_range(const CcNode *nd, uint32 start, uint32 n, int64 *dst);
extern int64	cc_alp_key(const CcNode *nd, int64 d);

#endif