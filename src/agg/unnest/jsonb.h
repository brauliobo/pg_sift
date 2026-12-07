/*
 * agg/unnest/jsonb.h - CROSS JOIN LATERAL jsonb_to_recordset(col) AS alias(c1 t1, ..) over a jsonb column of the fact table whose array of objects the index keeps shredded (a group leaf for its
 * lengths and a leaf for each key of its objects), as the aggregate scan of an unnest (agg/unnest/plan.c, col/f2/agg/unnest/run.c) takes it, and the quals of the element: the planning of the lateral
 * relation into a SiftAggXElem (an element column for each declared column), the WHERE clauses on the columns of the element, and the evaluation PostgreSQL's own jsonb_to_recordset gives of a row whose
 * document the leaves cannot hold (a document that is not an array of objects, or a value of another type than the column's), so that such a row answers as the statement says, errors included.
 */
#ifndef SIFT_AGG_UNNEST_JSONB_H
#define SIFT_AGG_UNNEST_JSONB_H

#include "postgres.h"

#include "fmgr.h"
#include "nodes/execnodes.h"
#include "nodes/pathnodes.h"
#include "utils/jsonb.h"

#include "agg/plan/int.h"
#include "agg/plan/unnest.h"
#include "agg/ext.h"
#include "agg/filter/pg.h"

/* The virtual attribute of the quals the scan evaluates on its batches (an INDEX_VAR varattno above every column of an index): column c of the element (the leaf of a jsonb key of the fact table is SIFT_AGG_JTEXT_VATT, agg/engine.h) */
#define SIFT_AGG_ELEM_VATT	(1 << 13)
/* The attribute of the relation of an unnest that is whether a pair has an element (not NULL) or is the row a LEFT JOIN keeps without one (NULL), a column of type int8 */
#define SIFT_AGG_ELEM_PRESENT	(SIFT_AGG_ELEM_VATT - 1)

/* The lateral function scan of the statement: its function, the column of the fact table it takes, and what it declares */
typedef struct SiftAggElemRte
{
	SiftAggElemFn fn;
	const Expr *array;			/* the array of a row: a column of the fact table, an expression of it that the index holds as a column, or the key of such a document (base -> 'key') */
	const Expr *base;			/* the column or index expression that holds the array, array itself or the document it is a key of */
	const char *key;			/* the key of the document base that holds the array; NULL when base is the array */
	Oid			elem;			/* unnest: the type of the element */
	int			ord_attno;		/* WITH ORDINALITY 1-based varattno (funccolcount + 1), 0 if none */
	List	   *names;			/* jsonb_to_recordset: the String of each declared column; SAGG_E_PATH: of each member the tests read */
	List	   *types;			/* and its type, as Oid cells */
	List	   *kinds;			/* SAGG_E_PATH: whether the column is the kind of the member (SIFT_ELEM_KIND_*) and not its value, as int cells */
} SiftAggElemRte;

/* elem_rel is the relation of unnest(col) or jsonb_to_recordset(col) of a column of fact; false for any other relation, or a function this scan cannot take apart */
extern bool sift_agg_unnest_rte(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *elem_rel, SiftAggElemRte *out);
/* the same for a relation that other relations join (a lookup keyed by its columns): the join clauses are the caller's to read */
extern bool sift_agg_unnest_rte_joined(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *elem_rel, SiftAggElemRte *out);
/* the function of a lateral function scan, over the column v: unnest of an array, or jsonb_to_recordset of a jsonb one with the columns it declares */
extern bool sift_agg_unnest_rte_function(const RangeTblFunction *rtf, const Expr *v, SiftAggElemRte *out);
/* e is date_trunc('month', c)::date of a date column c of the fact table in a statement that unnests: k is c */
extern bool sift_agg_unnest_month_key(AggPlan *p, const Expr *e, SiftAggCol *k);
/* rte is the function scan of the sub-select of the EXISTS sp, which takes an array of the fact table (an expression of the parameters sp passes); false for any other. out->array is that array in the terms of the fact table */
extern bool sift_agg_unnest_exists_rte(const RangeTblEntry *rte, const SubPlan *sp, SiftAggElemRte *out);
/* e reads the fact table alone: one of its columns or an expression of them */
extern bool sift_agg_unnest_array_ok(PlannerInfo *root, const RelOptInfo *fact, const Expr *e);
/* The Ext of the unnest, p->xseed: the leaves of the column of the index or the table the function takes apart, false when an index does not keep all of them as columns */
extern bool sift_agg_unnest_seed(AggPlan *p, RelOptInfo *elem_rel, const SiftAggElemRte *rte, bool left);
/* The element stream e of the array of rte (its leaves, or the columns the function of a table gives) and the names of its recordset columns; false when the source reads no such array */
extern bool sift_agg_unnest_elem_seed(AggPlan *p, const SiftAggElemRte *rte, bool left, SiftAggXElem *e, List **names);
/* The WHERE clauses of the lateral relation as the elem_where of p->xseed; false when the scan cannot decide one */
extern bool sift_agg_unnest_elem_quals(AggPlan *p);
/* A comparison, an IN list or a null test of a column of the element with constants, over the virtual attribute of the column; NULL when the clause is not one */
extern Expr *sift_agg_unnest_elem_qual(const AggPlan *p, Node *clause);
/* Same as sift_agg_unnest_elem_qual, also allowing ScalarArrayOpExpr (= ANY) with a runtime array Param for EXISTS pushdown */
extern Expr *sift_agg_unnest_exists_qual(const AggPlan *p, Node *clause);
/* n is the jsonb value of the members of jsonb_each, which is never NULL (a JSON null is the jsonb 'null') */
extern bool sift_agg_each_value(const AggPlan *p, const Node *n);
/* e reads the value of jsonb_each with the same read and type that the element already decodes unconditionally */
extern bool sift_agg_each_value_read(const AggPlan *p, const Expr *e);
/* the column of the element that is the kind of that value (SIFT_ELEM_KIND_VALUE or _JNULL) the leaf of the map gives, added at its first read; -1 when n is not the value or there is no room */
extern int	sift_agg_each_kind_slot(AggPlan *p, const Node *n);
/* the type of the JSON value of a jsonb: of its scalar, else jbvArray or jbvObject */
extern enum jbvType sift_agg_json_type(Datum d);
/* The column of the statement a virtual attribute of the element is: the vector the pairs of the unnest bring of it */
extern SiftAggCol sift_agg_elem_vatt_col(int attno, Oid typid);
/* e with each read of the element that is no column of the lateral relation (the cast of the value of jsonb_each) as a Var of that relation at the virtual attribute of its slot */
extern Expr *sift_agg_elem_reads_as_vars(AggPlan *p, Expr *e);

/* The leaf holds the values of a vector of type typid (text, an integer, a boolean or a float) as they are stored */
extern bool sift_agg_leaf_holds(Oid typid, int32 typmod, const SiftColDef *d);
/* The group leaf of the list of attribute att (the document itself, or its key `key`): its lengths, whose children are its elements or the keys of its objects (-1: none) */
extern int	sift_agg_unnest_group_of(const SiftAggLeaves *r, int att, const char *key);

/*
 * agg/unnest/array_elem.c, SAGG_E_ELEMS_TEXT: jsonb_array_elements_text(doc) or (doc -> 'key') over a list of strings the index keeps shredded (`doc.key[] text`: a group leaf of its lengths and a
 * text leaf of its elements). rte: the function of a lateral relation. seed: the group and the element leaf of attribute att, the one column `value` (of SAGG_E_ELEMS_INT, the integers of an integer
 * leaf, `doc.key[] int4`). fn_oid: the PostgreSQL function the rows the leaves cannot hold (a document that is no list of strings) are read with.
 */
extern bool sift_agg_elems_rte(const RangeTblFunction *rtf, const Expr *v, SiftAggElemRte *out);
extern bool sift_agg_elems_seed(const SiftAggLeaves *r, SiftAggXElem *e, const char *key, int att, List **names);
/* the leaf of the elements of group (a list of scalars: the child the list itself names; an array of objects has one child per key instead), -1: none */
extern int	sift_agg_elems_leaf(const SiftAggLeaves *r, int att, int group);
extern Oid	sift_agg_elem_fn_oid(SiftAggElemFn fn);
/* unnest of an array of elem (an int4, an int8 or a text) whose attribute att the index keeps as its image alone (paths 'auto:'): e reads the elements of the images of its head */
extern bool sift_agg_image_elems_seed(const SiftAggLeaves *r, SiftAggXElem *e, Oid elem, int att);

/*
 * agg/unnest/members.c, SAGG_E_MEMBERS: jsonb_array_elements(doc) or (doc -> 'key') AS e over a list of objects the index keeps shredded, read by `e ->> 'k'` and `(e ->> 'k')::type`. rte: the function
 * of a lateral relation. seed: the group of attribute att, with no column yet. column: e is such a read, as the column of the element the leaf of its member is (added at its first read). late: column
 * slot of the element is computed after the quals of the element (the cast of a member, the value of jsonb_each), which test it among the clauses of the pairs only. member_text: elem ->> name.
 */
extern bool sift_agg_members_rte(const RangeTblFunction *rtf, const Expr *v, SiftAggElemRte *out);
extern bool sift_agg_members_seed(const SiftAggLeaves *r, SiftAggXElem *e, const char *key, int att);
extern bool sift_agg_members_column(AggPlan *p, const Expr *e, SiftAggCol *out);
/* The type of the values a leaf holds, among those an element column has (InvalidOid: none) */
extern Oid	sift_agg_leaf_oid(const SiftColDef *d);
extern bool sift_agg_elem_late(const SiftAggXElem *e, int slot);
/* The bits of the integer type of element column c of e, which the store reads as the cast of its float8 leaf gives it (sift_unnest_int_cells); 0: none */
extern int	sift_agg_elem_int_bits(const SiftAggXElem *e, int c);
/* The type the scan reads element column c of e as from its leaf: its own, the float8 of an integer cast, or the type of the leaf of a column read for its NULLs only (SiftAggXElem.col_valid_type) */
extern bool sift_agg_elem_null_cast_raises(const SiftAggXElem *e, int c);
extern Oid	sift_agg_elem_read_type(const SiftAggXElem *e, int c);
/* Element column c of n elements as the statement reads it (type): the values decoded, or, for a column read for its NULLs only, empty texts (in cx) with the validity of its leaf */
extern SiftVec sift_agg_elem_col_vec(const SiftAggXElem *e, int c, SiftVecType type, const void *data, const uint64 *valid, uint32 n, MemoryContext cx);
extern Datum sift_agg_member_text(Datum elem, text *name, bool *isnull);
/* agg/unnest/table_elems.c: the elements of rte over a column of the sift_table of p that no declared leaves hold, which the scan takes apart from each row; elem_type: a column of them may have the type t */
extern bool sift_agg_table_elems_seed(const AggPlan *p, SiftAggXElem *e, const SiftAggElemRte *rte, List **names);
extern bool sift_agg_table_elem_type(Oid t);
/* the leaf of the key `name` of the objects of the group of attribute att (-1: none) */
extern int	sift_agg_unnest_member_leaf(const SiftAggLeaves *r, int att, int group, const char *name);

/* the column of the elements of rte that is the member `name` of type `type` (its kind when kind): its place, added when the tests have none yet; -1 when there is no room */
extern int	sift_agg_unnest_rte_col(SiftAggElemRte *rte, const char *name, Oid type, bool kind);
/* the array of a row is `array` (a column of the table, an expression of it the index holds as a column, or the key of such a document): its place in rte */
extern void sift_agg_unnest_array_rte(const Expr *array, SiftAggElemRte *out);
/*
 * the type of the member `name` of the objects of the array rte names (NULL: of the elements of a list of scalars), as the leaf of the index holds it (text, an integer or a boolean) and whether
 * it is an astext leaf; InvalidOid when the index has no such leaf or holds it otherwise
 */
extern Oid	sift_agg_unnest_member_type(const AggPlan *p, const SiftAggElemRte *rte, const char *name, bool *astext);
/*
 * The leaf that says which rows have no document when the array of rte is a key of it (a jsonpath of such a row is NULL, of a document without the key false): the presence leaf of the column,
 * -1 when the array is the column itself; false when the index has no such leaf.
 */
extern bool sift_agg_unnest_doc_leaf(const AggPlan *p, const SiftAggElemRte *rte, int *leaf);

/* doc ->> 'key' = 'constant' of a shredded text key of a jsonb column of the fact table, as a comparison of the virtual attribute of the key's leaf (agg/qual/jsonb.c); NULL when it is not one */
extern Expr *sift_agg_json_text_qual(const SiftAggRel *rel, const OpExpr *op);
/* no number, boolean or document has s as its `->>` text */
extern bool sift_agg_json_text_unambiguous(const char *s);

/* The clause of the quals of the element, and for each vector it reads the column of the element it is */
extern bool sift_agg_unnest_elem_clause_exec(MemoryContext cx, const List *quals, ParamListInfo params, EState *estate, bool allow_unbound,
											 SiftClause *out, int *col, int *nvec);

/* The evaluation of jsonb_to_recordset on the document of a row, for the rows the leaves cannot hold */
typedef struct SiftAggRecFn
{
	FmgrInfo	flinfo;
	ReturnSetInfo rsinfo;
	ExprContext *econtext;
	TupleDesc	desc;
	TupleTableSlot *slot;
	int			ncols;
	int			ord_slot;		/* element slot for WITH ORDINALITY, or -1 */
	int			kind_slot;		/* element slot for jsonb_each kind column, or -1 */
	uint64		ord;			/* 1-based ordinality counter across chunks of one row */
	Oid			type[SIFT_AGG_XELEM_COLS];
	int16		typlen[SIFT_AGG_XELEM_COLS];
	bool		typbyval[SIFT_AGG_XELEM_COLS];
	bool		present[SIFT_AGG_XELEM_COLS];	/* a kind column of a recordset (sift_agg_unnest_column of SIFT_AGG_ELEM_PRESENT): 1 for each element, which the function gives */
	SiftAggElemFn fn;
	SiftAggValueRead vread;		/* jsonb_each, jsonb_each_text: the members come with the value as the function gives it, which values() reads as the statement does */
	Datum		empty_path;
	Oid			vtype;
	FmgrInfo	vfn;			/* the cast of jsonb_each's jsonb to the type of the value, or its #>> '{}' */
	FmgrInfo	vin[SIFT_AGG_XELEM_COLS];	/* the input function of the type of a column computed late: the value of jsonb_each, the cast of a member of SAGG_E_MEMBERS */
	Oid			vio[SIFT_AGG_XELEM_COLS];
	text	   *member[SIFT_AGG_XELEM_COLS];	/* SAGG_E_MEMBERS: the key each column reads of an element */
	const char *mkey[SIFT_AGG_XELEM_COLS];
	int			mkeylen[SIFT_AGG_XELEM_COLS];
	bool		has_late;		/* SAGG_E_MEMBERS: has non-TEXTOID cast columns */
	bool		need_val;		/* SAGG_E_MEMBERS: late_where requires element Jsonb Datum in val[] */
	Jsonb	   *jb;				/* SAGG_E_MEMBERS: detoasted input array */
	JsonbIterator *jit;			/* SAGG_E_MEMBERS: direct iterator over jb */
	uint32		jrem;			/* SAGG_E_MEMBERS: remaining elements in jit */
	JsonbValue *elem_jbv;		/* SAGG_E_MEMBERS: element values for late member_casts */
	Datum	   *val;			/* the value of jsonb_each, the element of SAGG_E_MEMBERS */
	bool	   *val_null;
	Datum	   *key;			/* the key of jsonb_each */
} SiftAggRecFn;

extern SiftAggRecFn *sift_agg_recfn_new(MemoryContext cx, const SiftAggXElem *e, const List *names);
/*
 * The elements of doc, as the vectors ev[0..ncols) (data, valid) allocated in cx, which also holds what the function leaves of the call; returns how many. With err, a data exception of the
 * function is not raised but left in *err (in cx), with no element: the error of an EXISTS, which the row raises only when it reaches the test (agg/pipe.h, late_row)
 */
extern uint32 sift_agg_recfn_call(SiftAggRecFn *f, Datum doc, MemoryContext cx, SiftVec *ev, ErrorData **err);
/* The same a chunk at a time: open calls the function on doc, its rows in a tuplestore of cx (spilled past work_mem); next gives the following max of them as ev in cx, fewer at the end */
extern void sift_agg_recfn_open(SiftAggRecFn *f, Datum doc, MemoryContext cx, ErrorData **err);
extern uint32 sift_agg_recfn_next(SiftAggRecFn *f, MemoryContext cx, SiftVec *ev, uint32 max);
/*
 * jsonb_each and jsonb_each_text: the value column of the n members of the last call or chunk, for the members of keep (NULL: all), which are those that reach the statement's expressions. The cast of a
 * member that raises is the error of the pair of that member, which a join may drop: it is not raised here but left in late[k] (n entries, zeroed by the caller; the member has no value), for the
 * caller to raise when the pair reaches an expression of the statement that reads the value (agg/unnest/late.h). Any other error (a cancel, out of memory) is raised.
 */
extern void sift_agg_recfn_values(SiftAggRecFn *f, const uint64 *keep, MemoryContext cx, SiftVec *ev, uint32 n, ErrorData **late);
extern void sift_agg_recfn_free(SiftAggRecFn *f);

#endif							/* SIFT_AGG_UNNEST_JSONB_H */
