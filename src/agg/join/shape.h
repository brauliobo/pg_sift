/*
 * agg/join/shape.h - the join of a fact table to its dimensions as the planner of the joins (agg/join/plan.c) and the one of an EXISTS over the elements of an array
 * (agg/exists_plan.c) read and extend it: the relations by the part they have in the join, each dimension with the keys its rows are probed by.
 */
#ifndef SIFT_AGG_JOIN_SHAPE_H
#define SIFT_AGG_JOIN_SHAPE_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/ext.h"
#include "agg/unnest/jsonb.h"

#define ROLE_FACT	(-2)
#define ROLE_ELEM	(-1)
#define ROLE_NONE	(-3)

typedef struct SiftAggJoinDim
{
	Relids		rels;
	RelOptInfo *rel;			/* its plan: the relation, or the join PostgreSQL made of the relations */
	Path	   *path;			/* the plan the node reads it with */
	List	   *on;				/* the RestrictInfo of each condition of its ON clause that no key says */
	bool		closing;		/* a RIGHT or FULL join of the join of all the other relations: the last join of the statement */
	Index		ojrelid;		/* a RIGHT or FULL join: the relation of that outer join, which the conditions above it name */
	Relids		under;			/* the relations syntactically under the nullable side of that outer join */
	SiftAggJoinMode mode;
	int			nkeys;
	const Node *probe[SIFT_STAR_MAX_KEYS];	/* the column of the relations before the dimension, or the expression of them, that its key is probed with */
	const Var  *key[SIFT_STAR_MAX_KEYS];
	int			kpos[SIFT_STAR_MAX_KEYS];	/* the position of a computed key in the tuples of path */
	Oid			kcoll[SIFT_STAR_MAX_KEYS];	/* the collation the equality of each key compares by */
	Oid			kopno[SIFT_STAR_MAX_KEYS];	/* and the equality operator */
	bool		null_safe[SIFT_STAR_MAX_KEYS];	/* IS NOT DISTINCT FROM: NULL keys match NULL keys */
	const Node *kexpr[SIFT_STAR_MAX_KEYS];	/* the expression of the columns of the dimension that its key is, which its plan computes (NULL: the column key names); key is then a Var of its type only */
	bool		lateral;		/* a lateral sub-select cut to one row: its keys are the equalities it ties itself to the relations before it with (agg/lateral_plan.h) */
	bool		probed;			/* ... read by probes of the sub-select for the keys of the fact rows, not as the first row of each key of its table */
	bool		ranked;			/* ORDER BY ... LIMIT n [OFFSET m] dimension that may yield multiple rows per key */
	Index		key_relid;		/* base relation whose keys can prove uniqueness of the dimension */
	RestrictInfo *bound[2];		/* a lower and an upper bound of a column of the fact table by columns of the dimension, paired into its periods once every condition is placed (agg/join/period.h) */
	RestrictInfo *range;		/* the range of it that holds a column of the fact table, which made it periods: a condition on its pairs once one of its ON clause is (agg/join/period.h) */
} SiftAggJoinDim;

typedef struct SiftAggJoinShape
{
	RelOptInfo *fact;
	RelOptInfo *elem;
	SiftAggElemRte rte;			/* the function of elem */
	const FuncExpr *series;		/* elem is generate_series of the fact row, whose values the pipe makes (agg/join/series.h): rte is not read */
	bool		elem_left;
	Relids		elem_nest;		/* the lookups the LEFT JOIN of elem joins inside its nullable side, to the element (LEFT JOIN LATERAL (SELECT .. FROM elem LEFT JOIN LATERAL lookup ..) ON true) */
	bool		semi;			/* elem is the array of an EXISTS: a row of the fact table counts once when some element passes */
	bool		outer_covered;	/* a keyed_dim SRF inside EXISTS relied on keys_covers_outer_filters() */
	bool		split_semi;		/* keep SEMI dim_filters as separate SAGG_J_SEMI_EQUI dims when a raising test_dim splits them */
	bool		td_split;		/* single raising test_dim runs after [0 .. td_after) and before [td_after .. nmain) */
	bool		td_bad;			/* test_dims cannot safely share a Sift Aggregate plan */
	int			td_after;
	uint32		td_empty_none;	/* bit d (d >= td_after): every retained PG path skips td when dim d has 0 rows */
	uint32		td_empty_any_row;	/* bit d: PG skips td only when dim d has 0 rows altogether (nnull == 0 too) */
	int			nd;
	int			nmain;			/* the dimensions of the statement's own join; those after them are the EXISTS' */
	SiftAggJoinDim dim[SIFT_STAR_MAX_DIMS];
	List	   *resid;			/* the RestrictInfo of each condition no key says */
	List	   *elem_resid;		/* demoted element key conditions appended to resid by sift_agg_join_elem_keys_late */
	const RestrictInfo *sub_qual;	/* the EXISTS of the fact table or of the nullable input of a RIGHT join */
	List	   *splits;			/* the EXISTS split by the constants of their CASE (SiftAggExistsSplit, agg/exists_plan.h) */
	List	   *test_dims;		/* EXISTS with lookup dims beside an outer unnest (SiftAggExistsTestDim, agg/exists_plan.h) */
} SiftAggJoinShape;

static inline int
sift_agg_join_nmain(const SiftAggJoinShape *sh)
{
	return (sh->semi || sh->test_dims != NIL) ? sh->nmain : sh->nd;
}

static inline int
sift_agg_join_closing_dim(const SiftAggJoinShape *sh)
{
	const int	nmain = sift_agg_join_nmain(sh);

	for (int i = nmain - 1; i >= 0; i--)
		if (sh->dim[i].closing && sift_star_preserves_dim(sh->dim[i].mode))
			return i;
	return -1;
}

static inline bool
sift_agg_join_preserved_exists(const SiftAggJoinShape *sh)
{
	return sh->sub_qual != NULL && !bms_is_empty(sh->sub_qual->outer_relids);
}

extern bool sift_agg_join_unique_on_keys(PlannerInfo *root, const SiftAggJoinDim *d);

/* an inner join's clause is a condition of the WHERE level; that of an outer or anti join is its own ON clause; a semi join's is either, by how PostgreSQL pulled the sub-select up */
static inline bool
sift_agg_join_clause_level_ok(const RestrictInfo *ri, SiftAggJoinMode mode)
{
	return mode == SAGG_J_SEMI_EQUI || ri->is_pushed_down == (mode == SAGG_J_INNER_EQUI);
}

/* the part a relation has in the join: the fact table, the element, the index of its dimension, or none */
extern int	sift_agg_join_role(const SiftAggJoinShape *sh, const Var *v);
/* the part of the latest relation the columns of e are of; ROLE_NONE when it reads a column the join does not know, or none */
extern int	sift_agg_join_expr_role(const SiftAggJoinShape *sh, const Node *e);
extern bool sift_agg_join_add_key_expr_mode(SiftAggJoinDim *d, const Node *probe, const Var *key, const Node *kexpr, Oid opno, Oid inputcollid, bool null_safe);
extern bool sift_agg_join_add_dim(SiftAggJoinShape *sh, Relids rels, SiftAggJoinMode mode);
/*
 * An inner dimension keyed on the element of the lateral relation and on other columns is keyed on those alone, its keys of the element conditions of the join: PostgreSQL may join it
 * by them before the function runs, as late as it can, and test the element after
 */
extern void sift_agg_join_elem_keys_late(PlannerInfo *root, SiftAggJoinShape *sh);
/* the dimensions in the order the pipe probes them: a join of inner relations, then the others in the order the statement joins them, each probing columns of the relations before it */
extern bool sift_agg_join_make_dims(PlannerInfo *root, Relids base, SiftAggJoinShape *sh);
/* the relations the fact table joins by inner joins alone, with the special joins among them, as one dimension: the join of them PostgreSQL made (rels: those of the statement) */
extern bool sift_agg_join_one_dim(PlannerInfo *root, Relids rels, SiftAggJoinShape *sh);

/* How many times more keys than PostgreSQL counts the inner and semi dimensions of one relation on one column of the fact pass to it (sift_agg_lookups_guess) */
extern double sift_agg_join_guessed_keys(PlannerInfo *root, const SiftAggJoinShape *sh, double input_rows);
/* How many times more rows than PostgreSQL prices a probe of the fact for the keys of a small inner or semi dimension on one column of the fact own (sift_agg_skew_charge), the most of them */
extern double sift_agg_join_skew_keys(PlannerInfo *root, const SiftAggJoinShape *sh, double input_rows);
/* The pairs of the join that its conditions no key says are tested on, of which PostgreSQL counts probes rows: those are what the conditions keep */

/* The lookups inside the nullable side of the LEFT JOIN of the element match no row for a pair without one, and no condition but their keys joins them there */
extern bool sift_agg_join_elem_nest_ok(const SiftAggJoinShape *sh);

/* what reading the dimension with path into the table of the lookup costs, and crossing it with every fact row when it has no key */

/* What the lookups cost: they probe each row of the fact table the join keeps once, before its elements join it (the rows of the join over PostgreSQL's constant count of rows a call of the element function); a lookup the fact rows only mark (the outer side of an anti join of them) is probed by every fact row */
extern Cost sift_agg_join_lookup_cost(PlannerInfo *root, const SiftAggJoinShape *sh, const RelOptInfo *input_rel, Cost *startup);
extern Cost sift_agg_join_dim_lookup_cost(PlannerInfo *root, const SiftAggJoinShape *sh, const RelOptInfo *input_rel, int d, Cost *startup);

/* true when another relation in base is a scannable parent of a LATERAL unnest/series and much larger than fact */
extern bool sift_agg_join_demotes_lateral_fact(PlannerInfo *root, Relids base, const RelOptInfo *fact);

/*
 * An inner dimension whose keys are all probed by columns of another one (a table of the sets the rows of a dimension name, or of their tenants: a snowflake) or by the columns another one is
 * probed by (a list of ids joined to the table of their rows, both to one column of the fact table, or a semi one: an EXISTS of a list of ids, which joins as its distinct keys), or that has no
 * key, is joined to it in the plan of that one when PostgreSQL's plan of the join of the two loads for less than the two (the keys of the rows one keeps drive an index of the other; a fact row
 * is crossed with no table), or, of one reached through the other alone (which no lookup of the fact table reads), fits the share of work_mem where they do not. A fact row meets the rows of
 * the join as it met the rows of each, and a chain of them is joined one dimension at a time
 */
extern void sift_agg_join_chain_dims(PlannerInfo *root, SiftAggJoinShape *sh, bool rows);
extern bool sift_agg_join_rows_shape_ok(PlannerInfo *root, const SiftAggJoinShape *sh);
extern bool sift_agg_join_outer_covered_ok(const SiftAggJoinShape *sh);

#endif							/* SIFT_AGG_JOIN_SHAPE_H */
