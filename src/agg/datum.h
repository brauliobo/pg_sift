/*
 * agg/datum.h - SVEC_DATUM, the vector of a PostgreSQL type the native vectors of agg/vec.h do not hold: Datum[n] with the type, length and pass-by-value flag of its values on the SiftVec, and the
 * conversions between it and the native vectors for the rows of a batch.
 *
 * The native vectors stay what the hot path runs on: int2, int4, int8, date, timestamp, timestamptz, bool, float4, float8, text and varchar. A value of any other type (numeric of a column the scan keeps
 * as scaled integers aside, interval, money, bytea, arrays, ...), or a result of a PostgreSQL expression of such a type, is a SVEC_DATUM; so is nothing else. The Datums of a vector are valid for the
 * batch that made them: the memory they point into is the one of the batch (the per-tuple memory of agg/expr/pg.h), reset once for the next one.
 */
#ifndef SIFT_AGG_DATUM_H
#define SIFT_AGG_DATUM_H

#include "postgres.h"

#include "lib/stringinfo.h"

#include "agg/bytes.h"
#include "agg/ht/generic.h"
#include "agg/engine.h"
#include "agg/vec.h"

/* The type is one of the native vectors: its values are not Datums in a batch (the base type of a domain counts) */
extern bool sift_agg_type_native(Oid typid);
/* A key of this type is grouped by the interner of agg/ht/generic.h: every type but those of the integer, boolean and text classes the table groups by their bytes */
extern bool sift_agg_type_generic(Oid typid);
/* Key c of s is grouped by the interner: a key of a generic type, but an extract, a numeric of whole numbers the scan derives as integers; a text of a collation that is not its bytes */
extern bool sift_agg_key_generic(const SiftAggSpec *s, const SiftAggCol *c);

/*
 * The Datum of row r of a native vector, as a value of the base type typid (scale: the digits after the point of a numeric the vector holds as scaled integers); a value passed by reference is made in the
 * current memory context. The vector is of the class of typid: a numeric of NUM64 or NUM128 or of the scaled integers of an INT64 column, an integer of any width, a float, a string view or dictionary code, a uuid or an interval.
 */
extern Datum sift_agg_native_datum(const SiftVec *v, uint16 r, Oid typid, int scale);
/* The text of row r of a vector of dictionary codes (SVEC_DICT32), made in the current memory context */
extern Datum sift_agg_dict_text(const SiftVec *v, uint16 r);

/* The numeric NaN */
extern Datum sift_agg_numeric_from_words(const uint64 *words, int nwords, bool negative, int scale);
extern Datum sift_agg_numeric_nan(void);
/* The same (typid a base type) for a row that may be NULL or a NaN (a numeric whose NaN the vector marks and calls invalid): *isnull says NULL, and a NaN is the datum PostgreSQL has for it */
extern Datum sift_agg_vec_datum(const SiftVec *v, uint16 r, Oid typid, int scale, bool *isnull);
/* A NaN of v that no use of its column folds (a count of the distinct values, an argument of sift.arg_max) is not left out as a NULL would be: a NaN of a row bs keeps refuses the statement */
extern void sift_agg_refuse_nan(const SiftVec *v, const SiftBatchSel *bs);

/* The result d of a PostgreSQL expression of the native base type typid, into row r of the data of a native vector: an integer, a double or a string view of the bytes of the datum */
extern void sift_agg_result_put(Oid typid, void *data, uint16 r, Datum d);
/* The value d of typid (a domain counts as its base type) into row n of v, a native vector of its class or a SVEC_DATUM, made valid there: a value passed by reference is copied into the current memory context */
extern void sift_agg_vec_put_datum(SiftVec *v, uint32 n, Oid typid, Datum d);
/* The vector the values of typid (a domain counts as its base type) are read into: a native vector of its class, else SVEC_DATUM */
extern SiftVecType sift_agg_vec_type_of(Oid typid);
/* The type of the native vector the results of typid are (SVEC_I64, SVEC_F64 or SVEC_STRVIEW) */
extern SiftVecType sift_agg_result_vec_type(Oid typid);

/*
 * The generic keys of the groups of a statement (SiftAggGroup): the keys whose type the table does not group by its bytes (sift_agg_key_generic), each with an interner. The batch of such a key goes to the
 * table as its vector of codes, an int8 key like any other (sift_agg_genkeys_apply), and the group leaves with the value of its code (sift_agg_genkeys_resolve). The spec the groups run on is a copy of the
 * statement's in which those keys are int8, so that the packing, the hashing, the compact table and the spill of the group see integers.
 */
typedef struct SiftAggGenKeys SiftAggGenKeys;

/* NULL when no key of the spec is generic */
extern SiftAggGenKeys *sift_agg_genkeys_new(MemoryContext cx, const SiftAggSpec *spec, bool code_text);
extern void sift_agg_genkeys_presize(SiftAggGenKeys *g, uint64 est, uint64 budget);
extern const SiftAggSpec *sift_agg_genkeys_spec(const SiftAggGenKeys *g);
/* keyvec with the keys that are generic replaced by their codes for the active rows of bs; valid until the next call (insert false: lookup only, 0 on miss) */
extern SiftVec *const *sift_agg_genkeys_apply(SiftAggGenKeys *g, const SiftBatchSel *bs, SiftVec *const *keyvec, bool insert);
/* The value hash of row r of raw key vector v for generic key k */
extern uint32 sift_agg_genkeys_vec_hash(SiftAggGenKeys *g, int k, const SiftVec *v, uint16 r);
/* The next rows of the batch from it whose generic keys intern into at most cap bytes (at least one row) as out: false once the batch is done */
extern bool sift_agg_genkeys_slice(const SiftAggGenKeys *g, const SiftBatchSel *bs, SiftVec *const *keyvec, uint64 cap, struct SiftBatchIter *it, SiftBatchSel *out);
/* values[k] of a key that is generic and not NULL: the value of the code the table holds there (only the keys whose bit of want is set) */
extern Datum sift_agg_genkeys_datum(const SiftAggGenKeys *g, int k, int64 code);
extern int64 sift_agg_genkeys_intern(SiftAggGenKeys *g, int k, Datum d);
extern void sift_agg_genkeys_resolve(const SiftAggGenKeys *g, Datum *values, const bool *isnull, uint32 want);
extern uint64 sift_agg_genkeys_bytes(const SiftAggGenKeys *g);
/*
 * Key k as a value that leaves the interner, for the record of a group that goes to a spill: is key k generic; the hash of the value of a code (equal values share it, whatever the codes of the interner
 * they have); the value of a code serialized onto out; and the code of the value serialized at *p (a value this interner meets for the first time gets a new one), *p after it. The interner emptied
 * (sift_agg_genkeys_reset): no table holds a code of it.
 */
extern bool sift_agg_genkeys_is(const SiftAggGenKeys *g, int k);
extern Oid	sift_agg_genkeys_typid(const SiftAggGenKeys *g, int k);
extern uint32 sift_agg_genkeys_hash(const SiftAggGenKeys *g, int k, int64 code);
extern void sift_agg_genkeys_put(const SiftAggGenKeys *g, int k, int64 code, SiftHugeBytes *out);
extern int64 sift_agg_genkeys_get(SiftAggGenKeys *g, int k, const char **p);
extern bool sift_agg_genkeys_equal(SiftAggGenKeys *g, int k, const char **a, const char **b);
extern void sift_agg_genkeys_reset(SiftAggGenKeys *g);
extern void sift_agg_genkeys_free(SiftAggGenKeys *g);

#endif							/* SIFT_AGG_DATUM_H */
