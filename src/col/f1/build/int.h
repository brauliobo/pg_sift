/*
 * col/f1/build/int.h - what the files of the index build share
 * the statics one file of the build calls from another
 */
#ifndef SIFT_COL_BUILD_DIR_INT_H
#define SIFT_COL_BUILD_DIR_INT_H

#include "port/atomics.h"
#include "storage/condition_variable.h"
#include "storage/s_lock.h"
#include "col/f1/build.h"
#include "col/scope/scope.h"

/* Shared start gate and tuple counters for parallel F1 col builds (col/f1/build_par.c) */
typedef struct SiftColParGate
{
	pg_atomic_uint32 ready;
	ConditionVariable readycv;
	slock_t		mutex;
	double		reltuples;
	double		indexed;
} SiftColParGate;

#endif
