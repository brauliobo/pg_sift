/*
 * core/nan_fold.c - the rule of each addition of the server for two NaNs (core/nan_fold.h), which core/nan_probe.c reads at load
 */
#include "postgres.h"

#include "core/nan_fold.h"

uint8		sift_nan_next[SIFT_NAN_NOPS];
