/*
 * core/locator.h - the key of a seqlock-guarded shared slot (core/shm/lease.c, table/f2/lock/fast_intent.c) that a reader copies while its seq may move:
 * written and read field by field as relaxed atomics, so the copy is a race on no field, and the seq tells the reader whether to keep it.
 */
#ifndef SIFT_CORE_LOCATOR_H
#define SIFT_CORE_LOCATOR_H

#include "storage/relfilelocator.h"


#endif							/* SIFT_CORE_LOCATOR_H */
