#ifndef SIFT_BM25_BUILD_DECODE_H
#define SIFT_BM25_BUILD_DECODE_H

#include "postgres.h"
#include "access/toast_compression.h"

typedef bool (*SiftToastRead)(void *arg, uint8 *dst, int len);
typedef void (*SiftToastWrite)(void *arg, const uint8 *src, int len);

extern bool sift_toast_decode(ToastCompressionId codec, int len, uint8 *history, uint8 *chunk,
							  SiftToastRead read, void *input, SiftToastWrite write, void *output);

#endif
