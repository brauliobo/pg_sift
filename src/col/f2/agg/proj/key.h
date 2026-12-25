/*
 * col/f2/agg/proj/key.h - the scan keys of a statement as the predicates of col/f2/agg/proj/pred.h: =, <, <=, >=, > and an IN list (a key with SK_SEARCHARRAY) on integers, dates, timestamps,
 * booleans, floats (float4, float8), numerics (as the scaled integer of their leaf), text and varchar (= and IN for any deterministic collation, ordering only for a bytewise one), bytea and uuid.
 */
#ifndef SIFT_COL_F2_AGG_PROJ_KEY_H
#define SIFT_COL_F2_AGG_PROJ_KEY_H

#include "access/skey.h"
#include "access/tupdesc.h"

#include "col/f2/agg/proj/pred.h"
#include "col/f2/store/store.h"

/* false: the key cannot be tested on cells exactly. The constants are allocated in cx. */
extern bool sift_agg_proj_pred_of_key(const SiftF2Store *store, TupleDesc td, const ScanKeyData *sk, SiftProjPred *out, MemoryContext cx);

/* false: no such predicate is exact on cells; the statement reads the base. The constants are allocated in cx. */
extern bool sift_agg_proj_preds_of_keys(const SiftF2Store *store, TupleDesc td, const ScanKeyData *keys, int nkeys, SiftProjPred **out, MemoryContext cx);

/* Whether the bytes of a cell of the type stand for its values: equal (grouped) or, when ordered, in order under the collation; bpchar ignores trailing blanks, so its bytes do neither */
extern bool sift_proj_type_supported(Oid typid, Oid collid, bool ordered);

#endif							/* SIFT_COL_F2_AGG_PROJ_KEY_H */
