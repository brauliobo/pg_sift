/*
 * col/keystore/int.h - the view a backend keeps of a scope key store (keystore_view.c) and what keystore_run.c reads of it
 */
#ifndef SIFT_KEYSTORE_INT_H
#define SIFT_KEYSTORE_INT_H

#include "postgres.h"

#include "lib/ilist.h"

#include "col/f1/seg/int.h"

typedef struct ViewRun
{
	uint64		base;
	uint64		gen;
	SiftCDict  *dict;
} ViewRun;

/* A view holds the runs of one epoch of a store: 6.0 writes epoch 0, a 5.x store has the epoch its compactions reached */
typedef struct ViewKey
{
	Oid			store;
	uint32		pad;			/* the hash key is these bytes: no byte of it is padding */
	uint64		epoch;
} ViewKey;

StaticAssertDecl(sizeof(ViewKey) == offsetof(ViewKey, epoch) + sizeof(uint64), "ViewKey has no padding");

typedef struct KeyStoreView
{
	ViewKey		key;			/* first: the hash key */
	MemoryContext cx;
	bool		loaded;
	uint64	   *slots;			/* the table of the codes below indexed (NULL until an appender asks), nslots of them */
	uint32		nslots;
	uint64		indexed;
	uint32	   *word_slots;		/* open-addressed hash table of member_hash -> code + 1 (built lazily on edit reads) */
	uint32		word_nslots;
	int64	   *word_vals;		/* member_hash of each code 0 .. word_indexed - 1 */
	uint64		word_indexed;
	int			word_bits;
	MemoryContext runs_cx;
	ViewRun    *runs;
	int			nruns;
	uint32		version;
	uint64		total;
	int			pins;			/* handles open on the store: a view in use is not dropped for room */
	uint64 used;            /* sift_cache_tick() of the last open */
	dlist_node lru;         /* views_lru: the loaded views in the order of their last open, the oldest first */
	bool on_lru;
} KeyStoreView;

/* released by sift_keystore_close, or by the memory context of the open when an error skipped it */
typedef struct ViewPin
{
	MemoryContextCallback cb;
	ViewKey		key;
	bool		held;
} ViewPin;

KeyStoreView *kview_open(Oid store, uint64 epoch, ViewPin **pin);
void kview_release(ViewPin *pin);
void kview_set_runs(KeyStoreView *v, MemoryContext cx, ViewRun *runs, int n, uint32 version);

#endif
