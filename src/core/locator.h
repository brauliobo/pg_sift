/*
 * core/locator.h - the key of a seqlock-guarded shared slot (core/shm/lease.c, table/f2/lock/fast_intent.c) that a reader copies while its seq may move:
 * written and read field by field as relaxed atomics, so the copy is a race on no field, and the seq tells the reader whether to keep it.
 */
#ifndef SIFT_CORE_LOCATOR_H
#define SIFT_CORE_LOCATOR_H

#include "storage/relfilelocator.h"

static inline void
sift_locator_store_relaxed(RelFileLocator *to, const RelFileLocator *from)
{
	__atomic_store_n(&to->spcOid, from->spcOid, __ATOMIC_RELAXED);
	__atomic_store_n(&to->dbOid, from->dbOid, __ATOMIC_RELAXED);
	__atomic_store_n(&to->relNumber, from->relNumber, __ATOMIC_RELAXED);
}

static inline RelFileLocator
sift_locator_load_relaxed(const RelFileLocator *from)
{
	return (RelFileLocator) {__atomic_load_n(&from->spcOid, __ATOMIC_RELAXED), __atomic_load_n(&from->dbOid, __ATOMIC_RELAXED),
	__atomic_load_n(&from->relNumber, __ATOMIC_RELAXED)};
}

#endif							/* SIFT_CORE_LOCATOR_H */
