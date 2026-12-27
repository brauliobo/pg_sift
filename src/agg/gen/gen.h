#ifndef SIFT_AGG_GEN_GEN_H
#define SIFT_AGG_GEN_GEN_H
#include "postgres.h"
#include "executor/executor.h"
#include "executor/nodeAgg.h"
#include "nodes/execnodes.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"
#include "agg/group/ffi.h"
#include "agg/engine.h"
#include "agg/accumulator.h"
#define AGGGEN_INIT		1		/* the group's state is made */
#define AGGGEN_NULL		2		/* transValueIsNull */
#define AGGGEN_MAX_COLS	(SIFT_AGG_MAX_DCOLS + 1)
typedef struct AggGenCol
{
	int			att;
	int			vec;
	Oid			typid;
	int			scale;
} AggGenCol;
typedef struct AggGenArg
{
	bool		varies;
	int			col;
	ExprState  *expr;
	int			nvars;
	int		   *var;
	Oid			typid;
	bool		knull;
	Datum		k;
} AggGenArg;
struct AggGenSort;
struct AggMode;
struct AggOsaHeld;
typedef void (*AggPairFn) (void *arg, uint32 sid, Datum value, int64 count);
typedef struct AggGenAgg
{
	int			j;				/* the aggregate of the spec */
	const SiftAggCall *spec;
	Aggref	   *ref;
	int			nargs;			/* the Aggref's args, the sort-only (resjunk) ones included */
	int			ntrans;			/* ... the ones the transition function takes: the first ntrans */
	AggGenArg   *arg;
	int			ncols;
	AggGenCol	col[AGGGEN_MAX_COLS];
	bool		ordered;		/* WITHIN GROUP */
	bool		hyp;			/* hypothetical-set: the arguments are the sort columns and every row counts, NULLs included */
	bool		distinct;
	bool		sorted;			/* the inputs of a group go through the tuplesort first: DISTINCT, ORDER BY, WITHIN GROUP */
	bool		hll_vec;		/* vectorized sift.approx_count_distinct fast path (agg/approx.c) */
	ExprContext *cx;			/* the states live in its per-tuple memory */
	AggStatePerTransData pertrans;
	AggStatePerAggData peragg;
	FmgrInfo	transfn;
	FmgrInfo	finalfn;
	FmgrInfo	combinefn;
	FunctionCallInfo tfc;
	FunctionCallInfo ffc;
	FunctionCallInfo cfc;
	FmgrInfo	serialfn;		/* a partial state of a parallel participant: carried by the serial function, or as a datum when the state is no internal one */
	FmgrInfo	deserialfn;
	FunctionCallInfo sfc;
	FunctionCallInfo dfc;
	bool		strict;
	bool		has_final;
	bool		has_combine;
	int			nfinal;
	int			ndirect;
	Oid			transtype;
	int16		tlen;
	bool		tbyval;
	int16		rlen;
	bool		rbyval;
	Datum		initval;
	bool		initnull;
	Datum	   *dir;			/* the direct arguments, evaluated once */
	bool	   *dirnull;
	struct AggGenSort *sort;
	struct AggMode *mode;		/* mode() that counts its values instead of sorting them (agg/osa/mode.h); NULL once they went to the sort */
	uint32		nsid;			/* the groups numbered in the sort, as their first input arrives */
	struct AggOsaHeld *held;		/* a participant of a parallel run: the inputs of its groups, between their hold and their records (agg/gen/gen.h) */
} AggGenAgg;
typedef struct AggGen
{
	const SiftAggSpec *spec;
	MemoryContext cx;
	AggState   *as;				/* the AggState the functions are called with */
	TupleTableSlot *slot;		/* the row the expressions of the arguments read: the attributes of the table by number, the columns they use set */
	int			natts;
	ExprContext *tmp;			/* the argument values of a batch, the transition functions' temporary memory */
	MemoryContext res;			/* the results of the sorted aggregates, until the scan's end */
	struct BufFile *results;	/* the results that came when res held the bytes of limit */
	AggGenAgg  **agg;			/* per aggregate of the spec: NULL for the ones the kernels run */
	uint64		limit;			/* the bytes the states may hold */
	bool		sorted;
	uint64		nested_bytes;
	uint64		last_direct;
	uint32		mem_checks;
} AggGen;
extern void agg_gen_fold(AggGen *gen, int j, AggAcc *acc, SiftVec *const *argvec, uint16 r);
extern Datum agg_gen_datum(AggGen *gen, int j, AggAcc *acc, bool *isnull);
extern void agg_gen_keep_result(AggGen *gen, AggGenAgg *ga, AggAcc *acc, Datum value, bool isnull);
typedef struct AggGenSort AggGenSort;
extern void agg_gen_sort_put_weighted(AggGenSort *s, uint32 sid, const Datum *args, const bool *nulls, int64 count);
extern void agg_gen_sort_each(AggGenSort *s, AggPairFn fn, void *arg);
#include "core/host.h"
typedef struct SiftTDigestCentroid
{
	double		mean;
	double		weight;
} SiftTDigestCentroid;
typedef struct SiftTDigest
{
	MemoryContext cxt;
	double		compression;
	double		total_weight;		/* finite centroid weight + buffered finite count */
	double		min_val;
	double		max_val;
	uint64		neg_inf_count;
	uint64		pos_inf_count;
	uint64		nan_count;
	uint32		ncents;
	uint32		cap_cents;
	SiftTDigestCentroid *cents;
	uint32		nbuf;
	uint32		cap_buf;
	double	   *buf;
} SiftTDigest;
extern void sift_tdigest_init(SiftTDigest *td, MemoryContext cxt, double compression);
extern void sift_tdigest_free(SiftTDigest *td);
extern void sift_tdigest_add(SiftTDigest *td, double x);
extern void sift_tdigest_add_batch_f64(SiftTDigest *td, const double *vals, const uint64 *valid, uint16 n);
extern void sift_tdigest_merge(SiftTDigest *dst, const SiftTDigest *src);
extern uint64 sift_tdigest_count(const SiftTDigest *td);
extern double sift_tdigest_quantile(SiftTDigest *td, double q);
extern double sift_tdigest_disc(SiftTDigest *td, double q);
extern size_t sift_tdigest_encoded_size(SiftTDigest *td);
extern size_t sift_tdigest_encode(SiftTDigest *td, uint8 *dst, size_t cap);
extern bool sift_tdigest_decode(SiftTDigest *td, const uint8 *src, size_t len);
extern bool sift_agg_osa_eligible(const Aggref *a);
extern void agg_osa_hold(AggGen *gen, AggGenAgg *ga);
extern void agg_osa_release(AggGenAgg *ga);
#endif	/* SIFT_AGG_GEN_GEN_H */
