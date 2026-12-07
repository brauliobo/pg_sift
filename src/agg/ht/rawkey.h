/*
 * agg/ht/rawkey.h - the codes of a generic key (agg/ht/generic.h) by the bytes of the native values they came from.
 *
 * The interner of a generic key compares values with the type's own functions, through the fmgr, on a datum built for the row. Equal bytes of a native
 * vector (the scaled integer of a numeric, the bits of a float, the 16 bytes of a uuid, the string of a view or of a dictionary code) build equal datums,
 * so the code the interner gave them once is the code of every later row with those bytes: the first row of each distinct byte string builds its datum
 * and asks the interner, the others are an integer hash and a compare of their bytes. Two byte strings that the type calls equal (-0.0 and 0.0, the NaNs,
 * 'a' and 'A' under a case-insensitive collation) are two entries here that hold the one code the interner gave both.
 */
#ifndef SIFT_AGG_HT_RAWKEY_H
#define SIFT_AGG_HT_RAWKEY_H

#include "postgres.h"

typedef struct SiftRawKeys SiftRawKeys;

extern SiftRawKeys *sift_rawkeys_new(MemoryContext cx);
extern void sift_rawkeys_presize(SiftRawKeys *m, uint32 n);
/* The code kept for the len bytes at p; a byte string met for the first time is added with code 0, which the caller sets. Valid until the next call */
extern uint32 *sift_rawkeys_code(SiftRawKeys *m, const void *p, uint32 len);
extern uint64 sift_rawkeys_bytes(const SiftRawKeys *m);
/* Every byte string forgotten: for an interner that was reset, whose codes stand for nothing */
extern void sift_rawkeys_reset(SiftRawKeys *m);
extern void sift_rawkeys_free(SiftRawKeys *m);

#endif							/* SIFT_AGG_HT_RAWKEY_H */
