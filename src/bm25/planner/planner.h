/*
 * bm25/planner/planner.h - contract between the planner hooks (bm25/planner/planner.c) and
 * the custom scan executor (bm25/cscan/cscan.c).
 *
 * CustomScan layout (both Sift BM25 Search and Sift BM25 Count):
 *   custom_private = list of Const/Integer nodes, see SiftPrivateField
 *   custom_exprs   = five lists: the query right-hand sides (Const or Param), ANDed; the residual quals; the LIMIT
 *                    (OFFSET) Params of a generic plan; the leading sort keys of a keyed scan (SIFT_PRIV_KEYOPS);
 *                    the cutoffs of the score (sift.score(ctid) > c ...), which the scan tests on the score it computed;
 *                    for a scan of a relation under a policy or security barrier view (sift.rls_scores), a sixth entry, a
 *                    NIL list (SIFT_EXPR_SECURE): EXPLAIN ANALYZE then keeps the counters of the whole index to itself
 *   custom_scan_tlist:
 *     Sift BM25 Search:  needed Vars of the rel, then every sift.score/max_score
 *                expression of the rel (setrefs maps them to INDEX_VAR;
 *                the executor finds them with sift_is_score_expr)
 *     Sift BM25 Count: the count(*) Aggrefs
 */
#ifndef SIFT_PLANNER_H
#define SIFT_PLANNER_H

#include "nodes/extensible.h"

typedef /* Rows of a table whose keys a ranked scan tests an INCLUDE column against (SIFT_PRIV_SEMI) */
#define SIFT_SEMI_MAX_SET	65536

/*
 * What a keyed scan (ORDER BY leading keys, score) holds for a row it keeps (the heap node, the KeyRow with its keys and null flags, twice for the
 * chunk sizes, the entry in the sorted array and the row of its filter) and for one it keeps only for a tie with the last key: the planner offers
 * the scan when the rows of a round fit work_mem, and the scan fails naming it when the ties or a longer round do not
 */
#define SIFT_KEYED_ROW_BYTES(nkeys)	(2 * (32 + (nkeys) * 9) + 2 * 8 + 64)

enum SiftScanMode
{
	SIFT_MODE_UNORDERED,		/* heap order, optional scores */
	SIFT_MODE_RANKED,			/* descending score, k hint; with leading sort keys, by them and then descending score */
	SIFT_MODE_COUNT				/* scanrelid 0, one row of counts */
} SiftScanMode;

typedef enum SiftPrivateField
{
	SIFT_PRIV_INDEX_OID,		/* Oid */
	SIFT_PRIV_MODE,				/* SiftScanMode */
	SIFT_PRIV_K,				/* int64 k hint, 0 = unbounded */
	SIFT_PRIV_HEAP_OID,			/* Oid of the scanned heap */
	SIFT_PRIV_GATE,				/* float8: matches from which the scan builds its filter bitmap child, 0 = from the start */
	SIFT_PRIV_GATE_TO,			/* float8: ... and up to which, infinity = to the end */
	SIFT_PRIV_LATE,				/* int32: rows the scan takes through its quals when it checks them on the rows it hands out (planner.c late_quals), the k hint then holds the hits they take; 0 = every candidate is checked */
	SIFT_PRIV_KEYOPS,			/* List of Const, three per leading sort key: its ordering operator, collation and NULLS FIRST (nil: ranked by score alone) */
	SIFT_PRIV_ATTR,				/* List of int8 Const, per test of an INCLUDE column the ranker applies: column, SiftAttrOp, value, n and the n values of a list (nil: none; planner_attr.c) */
	SIFT_PRIV_SEMI,				/* List, per small table that an inner join keys to an INCLUDE column: its Oid, the column's position, the attribute of the table's key and its own quals (planner_attr.c); nil: none */
	SIFT_PRIV_TIES,				/* int32: 1 = the scan's rows go to an incremental sort under a LIMIT of exactly the k hint rows (planner_ties.c), 0 otherwise */
	SIFT_PRIV_GROUP,			/* int32: 1 + the exec param of the floor the ranked scans under one MergeAppend share, 0 = none (planner_ties.c) */
	SIFT_NPRIV
} SiftPrivateField;

#define SIFT_EXPR_ATTR_PARAMS	5
#define SIFT_EXPR_SECURE		6

extern PGDLLIMPORT const CustomPathMethods sift_scan_path_methods;
extern PGDLLIMPORT const CustomPathMethods sift_count_path_methods;
extern PGDLLIMPORT const CustomScanMethods sift_scan_plan_methods;
extern PGDLLIMPORT const CustomScanMethods sift_count_plan_methods;

/* bm25/cscan/cscan.c: CreateCustomScanState callback */
extern Node *sift_create_scan_state(CustomScan *cscan);

/* An INCLUDE value of an integer-like type as the int64 a segment holds, and back to a Datum (bm25/attr.c) */
extern int64 sift_attr_datum(Oid type, Datum d);
extern Datum sift_attr_to_datum(Oid type, int64 value);
extern int sift_attr_array_set(Datum d, int max_n, int64 **out_set, bool *any_null);

/* true if expr (a Var or an expression, RelabelTypes ignored) is the key of the sift index */
extern bool sift_index_matches_key(IndexOptInfo *index, Node *expr);

/*
 * Is expr the text a sift index holds: its one key column, or sift.sections of all the key columns of one on several? keys[k] is the column of
 * key k, 0 for the next of exprs, the expressions of the index as for range table entry relid
 */
extern bool sift_key_is_whole(int nkey, const int *keys, const List *exprs, Index relid, Node *expr);

/*
 * Clause recognition shared by hooks, amcostestimate and support functions:
 * true if clause is `key @@> q` (or sift.match_idx(key, q, index)) where key
 * matches the index key and q is pseudo-constant; *query receives q.
 */
extern bool sift_match_clause(Node *clause, IndexOptInfo *index, Expr **query);

/*
 * The call of fid with args is sift.match (the @@> operator) or sift.match_idx of a constant index, of a constant query that parses under its analyzer to one with no regular
 * expression, or of NULL: it raises for no document; or sift.score or sift.max_score of the row of a table that the conditions of in (the query of the call) match,
 * which the BM25 scan of the table computes; elsewhere they raise for each row
 */
extern bool sift_bm25_call_quiet(Oid fid, List *args, const Query *in);

/* Does the index answer queries as the analyzer of index `analyzer` (InvalidOid: the default one) does? */
extern bool sift_index_serves(Oid indexoid, Oid analyzer);

/* The name of the junk column of an UPDATE or DELETE that carries a score its RETURNING reads, followed by the order of the score in RETURNING */
#define SIFT_RETURNING_SCORE	"sift_returning_score_"

/* bm25/planner/post.c: the finished plan, node by node (scans: the ones of the planner hook too; a plan made without the hook only has the first kind of fix) */
extern void sift_finish_plan(PlannedStmt *stmt, bool scans);

/* Is the path a Sift BM25 Search or Score Scan, or an Append of them, projected or not? */
extern bool sift_bm25_scans_only(Path *path);

/* true if expr is sift.score(ctid) / sift.max_score(ctid) of rel relid */
extern bool sift_is_score_expr(Node *expr, Index relid, bool *is_max);

/* Do quals of a policy or a security barrier view sit on the rel (a partition or inheritance child carries its parent's in its restrictions)? */
extern bool rel_secured(PlannerInfo *root, RelOptInfo *rel);
extern bool sift_rinfo_pushable(RestrictInfo *ri);
extern uint64 sift_planner_epoch;

#endif							/* SIFT_PLANNER_H */
