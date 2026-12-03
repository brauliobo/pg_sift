/*
 * agg/gen/gen.h - SAGG_GEN_PG and SAGG_OSA in the groups of Sift Aggregate: any PostgreSQL aggregate, run through its own transition, combine and final functions.
 *
 * The aggregate runs as ExecAgg runs it: the state of a group is a Datum of the transition type, made by aggtransfn through fmgr with an AggState as its context
 * (AggCheckCallContext, AggGetAggref, AggRegisterCallback), in memory that lives as long as the scan. A state is the 32 bytes of a AggAcc: n the flags below, v0 the state
 * (the result once AGGGEN_DONE), v1 the number of the group's sort (+ 1, 0: none yet), aux the inputs the sort holds for the group. DISTINCT, ORDER BY and WITHIN GROUP aggregates
 * put their inputs through one tuplesort (agg/gen/sort.h; the aggregates share work_mem), and the states of their groups are made from it, group by group, when the scan ends. The
 * groups of a statement whose aggregates all take their inputs as they come and combine (array_agg, string_agg, ...) spill as states, serialized as a parallel run's. The groups of
 * any other statement never spill: it is planned only when the groups the planner expects fit the memory of the group table, and stops when they do not.
 */
#ifndef SIFT_AGG_GEN_GEN_H
#define SIFT_AGG_GEN_GEN_H

#include "postgres.h"

#include "executor/executor.h"
#include "executor/nodeAgg.h"
#include "nodes/execnodes.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"

#include "agg/group/int.h"
#include "agg/engine.h"
#include "agg/acc.h"

#define AGGGEN_INIT		1		/* the group's state is made */
#define AGGGEN_NULL		2		/* transValueIsNull */
#define AGGGEN_NOVAL		4		/* noTransValue: a strict transition function without an initial value takes its first input as the state */
#define AGGGEN_DONE		8		/* v0 is the result */
#define AGGGEN_RNULL		16		/* ... and it is NULL */
#define AGGGEN_FILE		32		/* ... and v0 is where it is in the results file */

/* the columns one aggregate reads: arg, arg2 and the xcols of SiftAggCall */
#define AGGGEN_MAX_COLS	(SIFT_AGG_MAX_DCOLS + 1)

/* a column the aggregate reads: the attribute of the table it is, the vector of the batch it comes in and what the vector holds */
typedef struct AggGenCol
{
	int			att;
	int			vec;
	Oid			typid;
	int			scale;
} AggGenCol;

/* an argument of the call: a column of the batch (col: its number), an expression of columns (expr: it reads the columns of var) or a constant evaluated when the group starts */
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

/* a (group, value) pair of the inputs of a WITHIN GROUP aggregate, with the inputs it stands for */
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
	struct AggOsaHeld *held;		/* a participant of a parallel run: the inputs of its groups, between their hold and their records (agg/osa/ship.h) */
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
	uint32		mem_checks;
} AggGen;

/* planner side (agg/gen/gen.c): the generic aggregate of the spec, its argument columns in order, and the Aggref the groups run, whose columns are attributes 1.. of p->gen_vars; NULL when the scan cannot run it */
struct AggPlan;
extern Aggref *sift_agg_gen_compile(struct AggPlan *p, Aggref *a, SiftAggCall *out);
/* the groups the planner expects fit the group table, for a spec whose aggregates never spill */
extern bool sift_agg_gen_fits(const SiftAggSpec *spec, double groups);
extern bool sift_agg_spec_has_gen(const SiftAggSpec *spec);

/* executor side (agg/gen/gen.c) */
extern AggGen *agg_gen_new(const SiftAggSpec *spec, MemoryContext cx, uint64 limit);
extern void agg_gen_free(AggGen *gen);
/* aggregate j of a group takes row r of the batch whose vectors are argvec: the group's state is acc */
extern void agg_gen_fold(AggGen *gen, int j, AggAcc *acc, SiftVec *const *argvec, uint16 r);
/* the state s of another table joins the state d of the same group */
extern void agg_gen_combine(AggGen *gen, int j, AggAcc *d, const AggAcc *s);
/* the result of the group of state acc, in the current memory context */
extern Datum agg_gen_datum(AggGen *gen, int j, AggAcc *acc, bool *isnull);
/* the scan has ended: the inputs of the sorted aggregates go through the transition functions, group by group, and each group has its result */
extern void agg_gen_finish(AggGen *gen, SiftAggGroup *g);
/* the group table of a statement that cannot spill holds more than its memory: the statement stops */
extern void agg_gen_no_spill(const AggGen *gen);
/* the partial state of group j as the bytes that follow the accumulators of its record in a parallel run (none when it has no value), and a state that came that way joining dst */
extern bool agg_gen_state_stream(AggGen *gen, int j, const AggAcc *acc, AggAcc *out, SiftHugeBytes *buf, bool first);
extern void agg_gen_state_put(AggGen *gen, int j, const AggAcc *acc, SiftHugeBytes *buf);
extern const char *agg_gen_state_take(AggGen *gen, int j, AggAcc *dst, const AggAcc *src, const char *tail);
/* the inputs of the sorted aggregates of a participant leave with the records of its groups: held as their pairs, the inputs start over */
extern void agg_gen_hold(AggGen *gen);
/* every state of every group is dropped: the groups went elsewhere */
extern void agg_gen_release(AggGen *gen);
/* the same after the scan has ended: the sorts of the sorted aggregates begin again, for the groups of the rows of another table */
extern void agg_gen_restart(AggGen *gen);
/* a participant of a parallel run holds what it holds until it hands its groups over */
extern void agg_gen_unbound(AggGen *gen);
/* why the aggregate a of the statement cannot run in workers, naming it (NULL: it does not sort its inputs, has a combine function and, for an internal state, serial and deserial functions, and all are parallel safe) */
extern const char *sift_agg_gen_serial_why(PlannerInfo *root, const Aggref *a);
extern uint64 agg_gen_limit(const AggGen *gen);
/* the memory the states and the results of all groups hold */
extern uint64 agg_gen_bytes(AggGen *gen);
/* the states of the groups can leave for a spill and come back: every aggregate takes its inputs as they come and has a combine function and, for an internal state, serial and deserial ones */
extern bool agg_gen_can_spill(const AggGen *gen);

/* the AggState the functions are called with names the aggregate (or its final function) they run for */
extern void agg_gen_call_context(AggGen *gen, AggGenAgg *ga, bool final);
extern void agg_gen_advance(AggGen *gen, AggGenAgg *ga, AggAcc *acc, const Datum *args, const bool *nulls);
extern void agg_gen_keep_result(AggGen *gen, AggGenAgg *ga, AggAcc *acc, Datum value, bool isnull);
extern void agg_gen_final(AggGen *gen, AggGenAgg *ga, AggAcc *acc);
extern void agg_gen_args_of(AggGen *gen, AggGenAgg *ga, SiftVec *const *argvec, uint16 r, Datum *args, bool *nulls);

/* vectorized HLL fast path (agg/approx.c) */
extern bool sift_approx_vec_ok(const AggGenAgg *ga);
extern void sift_approx_fold_vec_row(AggGenAgg *ga, AggAcc *acc, const SiftVec *v, uint16 r);
extern void sift_approx_fold_vec_plain(AggGenAgg *ga, AggAcc *acc, const SiftVec *v, const uint64 *mk, uint16 n);

#endif							/* SIFT_AGG_GEN_GEN_H */
