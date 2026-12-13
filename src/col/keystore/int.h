#ifndef SIFT_KEYSTORE_INT_H
#define SIFT_KEYSTORE_INT_H

#include "col/f1/seg/int.h"

typedef struct RunKey
{
	uint64		epoch;
	uint64		gen;
	Oid			store;
	RelFileNumber file;
} RunKey;

typedef struct CachedRun
{
	RunKey		key;
	SiftCDict  *dict;
	uint32	   *words;
	int			bits;
	int			pins;
	uint64		used;
	dlist_node	node;
} CachedRun;

typedef struct KeyStoreView
{
	MemoryContext cx;
	MemoryContextCallback cleanup;
	uint64		epoch;
	SiftSegEntry *runs;
	int			nruns;
	uint32		version;
	uint64		total;
	CachedRun  *pin;
	SiftCDict  *local;
	uint64		local_gen;
} KeyStoreView;

KeyStoreView *kview_open(uint64 epoch);
void kview_release(KeyStoreView *v);
SiftCDict *kview_get(KeyStoreView *v, RunKey key);
void kview_put(KeyStoreView *v, RunKey key, SiftCDict *dict, bool admitted);

#endif
