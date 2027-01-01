#ifndef SIFT_ENC_TEST_INT_H
#define SIFT_ENC_TEST_INT_H

#include "common/pg_prng.h"

#include "col/f1/portable.h"
#include "test/common/check.h"
#include "test/common/chunk.h"
#include "test/common/pgshim.h"

typedef struct TCtx
{
	pg_prng_state rng;
	int64		checks;
	int64		failures;
	uint32		encodings;		/* bit per chunk encoding written: CONST, PACK, FOR 8, 16, 32, 64; bit 9: the chunk codec, bit 10: string lists, bit 11: inline text */
} TCtx;

static inline uint32
dict_len(const SiftCDict *d, uint32 code)
{
	return d->off[code + 1] - d->off[code];
}

/* Counts a check; the first few failures are reported as warnings so that the regression output shows them */
#define CHECK(t, cond, ...) \
	do { \
		(t)->checks++; \
		if (!(cond)) \
		{ \
			if (++(t)->failures <= 5) \
				SIFT_CHECKF(false, __VA_ARGS__); \
		} \
	} while (0)

#define RAND(t, n)		((uint32) pg_prng_uint64_range(&(t)->rng, 0, (n) - 1))
#define CHANCE(t, p)	((p) > 0 && pg_prng_double(&(t)->rng) < (p))

typedef struct LeafProf
{
	int			mode;			/* INT: 0 constant, 1 narrow, 2 wide, 3 clustered; F: 0 specials, 1 integers, 2 any; STR: pool */
	int			bits;
	int64		base;
	double		pnull;
	double		povf;
	uint32		npool;
	char	  **pool;
	uint32	   *plen;
	double		step;
} LeafProf;

typedef struct Case
{
	SiftColSchema *schema;
	LeafProf   *prof;
	uint32		sb;
} Case;

typedef struct Ref
{
	SiftColValue *v;
	uint32		n;
} Ref;

static inline int
error_code(void (*fn) (void *), void *arg)
{
	if (pgshim_try(fn, arg))
		return 0;
	return pgshim_sqlstate ? pgshim_sqlstate : ERRCODE_INTERNAL_ERROR;
}

static inline bool
ref_null(const SiftColValue *v)
{
	return v->isnull || v->overflow;
}

extern uint8 store_type(SiftColStore s);
extern Case *gen_case(TCtx *t);
extern SiftKey *gen_keys(TCtx *t, uint32 sb, uint32 nrows, uint32 *nout);
extern SiftColRow *gen_rows(TCtx *t, const Case *c, const SiftKey *keys, uint32 n);
extern SiftColBatch *batch_of(const Case *c, const SiftColRow *rows, uint32 n);
extern Ref ref_leaf(const Case *c, const SiftColRow *rows, uint32 n, int col);
extern bool naive_row(SiftColStore store, SiftColOp op, const SiftColValue *cs, int nc, const SiftColValue *v);
extern void gen_pred(TCtx *t, const SiftColDef *d, const Ref *ref, SiftColPred *p, SiftColValue *consts, int maxconsts);

extern void check_schema(TCtx *t, const Case *c);
extern void check_dict(TCtx *t);

extern void check_batch_rows(TCtx *t, const char *what, const Case *c, const SiftColBatch *b, const SiftColRow *rows, uint32 n);
extern void check_merge(TCtx *t, const Case *c, const SiftKey *keys, uint32 n);
extern void check_vers(TCtx *t, const Case *c, const SiftColRow *rows, uint32 n);
extern void check_errors(TCtx *t, const Case *c, const SiftColRow *rows, uint32 n);

extern void check_zone(TCtx *t, const char *what, const SiftColDef *d, SiftCDict *segdict, const Ref *ref, const SiftCZone *z, bool tags);
extern void check_zone_inline(TCtx *t, const char *what, const Ref *ref, const SiftCZone *z, bool tags);
extern void check_tests(TCtx *t, const char *what, const SiftColDef *d, SiftCDict *segdict, const Ref *ref, const TestChunk *ch, const SiftCZone *z, bool direct);
extern void check_strs(TCtx *t, const char *what, const Ref *ref, const TestChunk *ch);
extern void check_lengths(TCtx *t, const char *what, const Ref *ref, const TestChunk *ch);
extern void check_decode(TCtx *t, const char *what, const SiftColDef *d, SiftCDict *segdict, const Ref *ref, const TestChunk *ch);
extern void check_tags(TCtx *t, const char *what, const Ref *ref, const TestChunk *ch, bool tags);
extern void check_tags_corrupt(TCtx *t, const char *what, const uint8 *chunk, uint32 len);

extern SiftCcPolicy *random_policy(TCtx *t, int ncols);
extern void check_unit(TCtx *t, const Case *c, const SiftColBatch *b, const SiftColRow *rows, uint32 n, const SiftCcPolicy *pol);

#endif							/* SIFT_ENC_TEST_INT_H */
