/*
 * col/f1_engine/store_ops_preagg_pred.h - the tests of a statement in the terms the pre-aggregates of a Format 1 unit decide (col/f1_engine/store_ops_preagg.c): a clause of one leaf, and what
 * the zone of the unit, a group of its histogram or a calendar cell says of it.
 */
#ifndef SIFT_F1_STORE_OPS_PREAGG_PRED_H
#define SIFT_F1_STORE_OPS_PREAGG_PRED_H

#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodes.h"
#include "utils/relcache.h"

#include "col/f1/reader.h"
#include "col/f1/src_exec.h"

typedef enum SiftF1Verdict
{
	SF1V_NONE,					/* no row passes the test */
	SF1V_SOME,					/* the summary does not tell */
	SF1V_ALL					/* every row passes */
} SiftF1Verdict;

typedef enum SiftF1PredKind
{
	SF1P_NULL,
	SF1P_NOTNULL,
	SF1P_CMP,					/* leaf op val */
	SF1P_ANY,					/* leaf = ANY (set) */
	SF1P_AND,					/* the n tests of kid, all of the leaf */
	SF1P_OR,
	SF1P_CAL					/* a test of the leaf through calendar calls (extract(month FROM d) = 3), made on a group or a cell (col/f1_engine/store_ops_cal.h) */
} SiftF1PredKind;

typedef enum SiftF1CmpOp
{
	SF1O_LT = 1,
	SF1O_LE,
	SF1O_EQ,
	SF1O_GE,
	SF1O_GT,
	SF1O_NE
} SiftF1CmpOp;

typedef struct SiftF1Pred
{
	SiftF1PredKind kind;
	int			leaf;
	SiftF1CmpOp op;
	int64		val;
	int			n;
	int64	   *set;
	text	  **str;			/* a test of a string leaf (a comparison with str[0], = ANY of the n of them): made on the strings of the dictionary of each group, never on the zone */
	Oid			collid;			/* ... the collation of a comparison */
	struct SiftF1Pred *kid;		/* SF1P_AND, SF1P_OR: n of them */
	struct SiftF1CalTest *cal;	/* SF1P_CAL */
} SiftF1Pred;

extern void sift_f1_pred_unpack_kl(const SiftF1Pred *pred, int n, int ks[32], int ls[32], int **kinds, int **leaves);

/* A leaf a cube holds as it is stored: not wide, not lossy, not a numeric (whose integers carry a scale); and one of integers */
static inline bool
sift_f1_leaf_plain(const SiftSrcLeaf *l)
{
	return l != NULL && !l->wide && !l->lossy && l->typid != NUMERICOID;
}

static inline bool
sift_f1_leaf_int(const SiftSrcLeaf *l)
{
	return sift_f1_leaf_plain(l) && (l->vtype == SCV_I32 || l->vtype == SCV_I64);
}

/* The test a clause of the statement makes on one leaf of host (an index or a sift_table); false for any other clause. An OR of ANDs of the tests of one leaf is one test */
extern bool sift_f1_pred_of(Relation host, const SiftSrcLayout *lay, const Node *clause, SiftF1Pred *p);

/* What a zone of the leaf says of the test, its rows included */
extern SiftF1Verdict sift_f1_pred_verdict(const SiftF1Pred *p, const SiftSrcUnitAgg *z);

/* Whether the rows of group r of h pass the test of its dimension */
extern bool sift_f1_pred_passes(const SiftF1Pred *p, const SiftSrcHist *h, uint32 r);

/* What the test of a date or timestamp leaf of type typid says of the rows of the calendar cell r of h (SiftSrcHist.grain), not its NULL group */
extern SiftF1Verdict sift_f1_pred_cell(const SiftF1Pred *p, Oid typid, const SiftSrcHist *h, uint32 r);

/*
 * The tests of quals (clauses over the columns of the table of host) the zones of a unit decide: NULL when one is not such a test. What the zones of a unit unit_rows answers for say of them:
 * every row passes them all (-1), or all but the one test `leaf IS NULL` they leave undecided (its leaf: the rows the unit's exceptions of it answer for, SiftF1ReaderOps.unit_except), or
 * SIFT_F1_ZONE_READ; and whether the unit keeps exceptions of the leaf of a test `leaf IS NULL`
 */
#define SIFT_F1_ZONE_READ	(-2)
typedef struct SiftF1ZoneTests SiftF1ZoneTests;
extern SiftF1ZoneTests *sift_f1_zone_tests(Relation host, const SiftSrcLayout *lay, const List *quals);
extern int	sift_f1_zone_tests_net(const SiftF1ZoneTests *t, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit);
extern bool sift_f1_zone_tests_keep_except(const SiftF1ZoneTests *t, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit);

#endif							/* SIFT_F1_STORE_OPS_PREAGG_PRED_H */
