#ifndef SIFT_COL_AM_FFI_H
#define SIFT_COL_AM_FFI_H
#include "postgres.h"
#include "access/htup_details.h"
#include "utils/rel.h"
#include "access/relscan.h"
#include "catalog/pg_type_d.h"
#include "nodes/pathnodes.h"
#include "col/col.h"
#include "col/api/journal.h"
#include "col/ffi.h"
#include "col/codec/codec.h"
typedef struct SiftChainRoots
{
	Oid			rel;
	RelFileNumber relnumber;
	BlockNumber blk;
	CommandId	cid;
	bool		roots_read;
	OffsetNumber roots[MaxHeapTuplesPerPage];
} SiftChainRoots;
extern OffsetNumber sift_chain_root(SiftChainRoots *memo, Relation heap, ItemPointer tid);
typedef struct ColKeys
{
	const SiftColDef *defs;		/* the leaves of the index */
	int			ndefs;			/* the number of leaves */
	const int  *first;			/* first[attno]: the leaf of attribute attno */
	TupleDesc	idesc;
	bool		bare_bytea;
	bool		whole_jsonb;		/* a table stores the whole document in its first leaf */
	bool		infix;			/* a LIKE with no literal prefix but a literal run is a substring test of the leaf (the skipping indexes of format major 2 keep the three byte windows) */
	int			(*key_leaf) (const void *arg, int attno, const char *key, int len);	/* the leaf that answers jsonb_exists(document, key) (-1: none keeps it); NULL: the index cannot */
	const void *key_leaf_arg;
	bool		recheck;		/* a key replaced by IS NOT NULL because the leaf cannot test its constant exactly: the heap scan applies the clause */
} ColKeys;
#define COL_STRAT_NE			6
#define COL_STRAT_LIKE			7
#define COL_STRAT_NOT_LIKE		9
extern const Var *sift_col_or_consts(const Node *q, Oid *opno, Datum **vals, int *nvals);
extern int	sift_col_shape_op(const SiftColDef *def, StrategyNumber s);
extern void key_value(Oid argtype, int32 typmod, Datum d, SiftColValue *v);
extern bool xtime_pair(Oid coltype, Oid argtype);
extern int	xtime_bound(Oid coltype, Oid argtype, Datum d, int *strat, int64 *v);
extern Selectivity sift_col_handed_sel(PlannerInfo *root, const IndexPath *path, bool infix);
extern bool sift_col_key_preds(const ScanKeyData *keys, int nkeys, ColKeys *k, SiftColPred *preds);
extern int	sift_col_preds_keep(SiftColPred *preds, int n);
extern bool scan_preds(IndexScanDesc scan, ColKeys *k, SiftColPred *preds);
typedef struct SiftColJournalOps
{
	bool		accepts_auto_key;
	bool		(*ready) (Relation heap, Relation index);
	bool		(*on) (Relation index);
	SiftConnWhy (*take) (Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp);
	SiftConnWhy (*vouches) (Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
	uint64		(*inserted_rows) (Relation heap, Relation index, const SiftConnStamp *stamp);
	SiftConnWhy (*changed) (Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint32 cap, bool heap_rows, SiftConnKeys *out);
	bool		(*unchanged) (Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
	bool		(*state) (Relation index, uint64 *lineage, uint64 *records);
	void		(*alter) (Relation heap, Relation index);
	Datum		(*fill) (Relation index, FunctionCallInfo fcinfo);
} SiftColJournalOps;
extern Datum sift_conn_fill_none(Relation index, FunctionCallInfo fcinfo);
extern bool sift_jrnl_on(Relation index);
extern bool sift_jrnl_covers_rows(Relation heap, Relation index);
extern SiftConnWhy sift_jrnl_take(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp);
extern SiftConnStamp sift_scope_journal_read_stamp(Relation rel, const SiftConnStamp *stamp, Snapshot snap);
extern bool sift_jrnl_unchanged(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap);
typedef struct SiftConnParent
{
	Oid			table;
	Oid			index;
	const SiftConnSpec *spec;
} SiftConnParent;
extern int sift_conn_parents(Relation heap, Relation index, const SiftConnSpecs *specs, SiftConnParent *out);
extern Oid	sift_conn_route_serving(Relation heap, Relation index, const SiftConnSpec *s, Relation *parent);
extern void sift_conn_route_check_parents(Relation heap, Relation index, uint16 major);
extern uint64 am_leaf_plan;
extern uint32 sift_col_sketch_columns(const char *sketches, SiftKllSpecCol *cols);
extern void sift_col_parse_compression(Relation index, char **names, int n, SiftCcPolicy *policies);
extern void sift_col_alter_reconcile(Relation index);
extern void sift_list_lookup_format1(Relation index);
extern bytea *	am_col_amoptions(Datum reloptions, bool validate);
#ifdef SIFT_TESTING
extern void sift_col_test_gucs(void);
#endif
#endif	/* SIFT_COL_AM_FFI_H */
