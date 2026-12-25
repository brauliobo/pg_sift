/*
 * col/f2/op_host.h - the shape in which a state machine of sift_f2_wire asks PostgreSQL for one primitive: an operation code, two words of arguments and a typed result (io), answered by one
 * SIFT_HOST_TRY switch (flip3_f2_storage/op_host.rs).
 */
#ifndef SIFT_F2_OP_HOST_H
#define SIFT_F2_OP_HOST_H

#include "host_pg/ffi_pg.h"

typedef struct SiftOpHost
{
	void	   *ctx;
	SiftStatus	(*op) (void *ctx, int op, uint64 a, uint64 b, void *io, SiftErrBuf *err);
} SiftOpHost;

#endif							/* SIFT_F2_OP_HOST_H */
