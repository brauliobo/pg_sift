/*
 * col/f2/scan/prepare.c - the quals of an index scan of format major 2 turned into the predicates, the key plan and the columns it returns (the scan of col/f2/scan/scan.c runs them).
 */
#include "postgres.h"

#include "access/relscan.h"
#include "access/skey.h"
#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "col/am/preds.h"
#include "col/f2/scan/par_int.h"
#include "col/f2/scan/int.h"
#include "col/f2/cache.h"
#include "col/f2/view.h"
#include "col/f2/pred/pred.h"
#include "col/f2/scope/route.h"

/* The attributes an index-only scan returns: those its plan node reads (every one the index can return when no node was seen), and the leaf each is held in */
static void
return_columns(IndexScanDesc scan, F2Scan *s)
{
	/* check-memory: allow nothing reads the catalog between the fetch and the keys */
	const SiftColRel *r = sift_col_rel(scan->indexRelation);

	for (int a = 1; scan->xs_want_itup && a <= r->natts; a++)
		if ((!s->project || bms_is_member(a, s->want)) && sift_f2_amcanreturn(scan->indexRelation, a))
		{
			s->ret_att[s->nret] = a;
			s->ret_leaf[s->nret++] = r->first[a];
		}
}

static int
key_leaf(const void *index, int attno, const char *key, int len)
{
	return sift_f2_key_leaf(sift_f2_rel((Relation) index), attno, key, len);
}

/* A catalog lookup of a qual reloads the entry and frees the state struct (not its leaves): the quals keep the leaves and the index, never the state */
ColKeys
sift_f2_scan_col_keys(Relation index)
{
	/* check-memory: allow the leaves are read at once; they outlive the state */
	const SiftColRel *r = sift_col_rel(index);

	return (ColKeys) {.defs = r->schema->cols,.ndefs = r->schema->ncols,.first = r->first,.idesc = RelationGetDescr(index),.infix = true,.key_leaf = key_leaf,.key_leaf_arg = index};
}

SiftF2KeyRange
sift_f2_scan_lead_range(Relation index, const ScanKeyData *keys, int nkeys)
{
	const SiftF2Rel *f = sift_f2_rel(index);
	ColKeys		ck = sift_f2_scan_col_keys(index);
	SiftColPred pred[1 + SIFT_COL_SHAPE_PREDS];
	SiftF2KeySet ks;

	if (sift_spec_int_keys(&f->spec) > 0)
		for (int i = 0; i < nkeys; i++)
			if (ck.first[keys[i].sk_attno] == f->key_cols[0])
			{
				if (sift_col_key_preds(&keys[i], 1, &ck, pred) && sift_f2_key_set(index, sift_f2_rel(index), pred, 1, &ks))
					return ks.hull;
				break;
			}
	return (SiftF2KeyRange) {0};
}

/*
 * A row comparison (a, b) > ($1, $2) of an ordered scan (the planner offers it as a lossy index clause, f2_cost.c: the heap or the node still tests it): the leading key column leaves a bound
 * for the zones and the partitions as a predicate of its own, and the whole row one range of the key marks. The key of the row comparison is not a predicate of any leaf: it is taken out of the keys
 * the predicates are made of, and its bound is made in place of it. false: the comparison is not on the leading columns of the key order, and the plan is as the other quals leave it.
 */
static bool
row_type(Oid type)
{
	return type == INT2OID || type == INT4OID || type == INT8OID || type == DATEOID || type == TIMESTAMPOID || type == TIMESTAMPTZOID;
}

static bool
row_bound(const SiftColRel *r, const SiftF2Rel *f, TupleDesc desc, const ScanKeyData *rk, SiftRowBound *rb, SiftColPred *lead, SiftColValue *lead_val)
{
	const ScanKeyData *sub = (const ScanKeyData *) DatumGetPointer(rk->sk_argument);
	SiftColValue cv;
	int			n = 0,
				op = rk->sk_strategy;

	if (op < BTLessStrategyNumber || op > BTGreaterStrategyNumber || op == BTEqualStrategyNumber)
		return false;
	for (const ScanKeyData *m = sub;; m++)
	{
		if (n >= f->nkey || r->first[m->sk_attno] != f->key_cols[n] || (m->sk_flags & SK_ISNULL) || !row_type(m->sk_subtype) ||
			xtime_pair(getBaseType(TupleDescAttr(desc, m->sk_attno - 1)->atttypid), m->sk_subtype))
			return false;
		key_value(m->sk_subtype, -1, m->sk_argument, &cv);
		rb->vals[n] = (SiftKeyVal) {.i = cv.v.i};
		if (n++ == 0)
			*lead_val = cv;
		if (m->sk_flags & SK_ROW_END)
			break;
	}
	*lead = (SiftColPred) {.col = f->key_cols[0],.op = op == BTLessStrategyNumber || op == BTLessEqualStrategyNumber ? SIFT_COLOP_LE : SIFT_COLOP_GE,.nvals = 1,.vals = lead_val};
	rb->n = n;
	rb->op = op == BTLessStrategyNumber ? SIFT_KOP_LT : op == BTLessEqualStrategyNumber ? SIFT_KOP_LE : op == BTGreaterEqualStrategyNumber ? SIFT_KOP_GE : SIFT_KOP_GT;
	return true;
}

/* The zones, the partitions and the key ranges of the predicates and the row comparisons, from the state the entry holds after the quals (their catalog lookups reload it) */
static void
plan_keys(IndexScanDesc scan, F2Scan *s, const ScanKeyData **rows, int nrows)
{
	const SiftF2Rel *f = sift_f2_rel(scan->indexRelation);
	/* check-memory: allow nothing reads the catalog between the fetch and the keys */
	const SiftColRel *r = sift_col_rel(scan->indexRelation);
	SiftKeySpec spec;
	MemoryContext old = MemoryContextSwitchTo(s->cx);

	for (int i = 0; s->possible && i < nrows && s->nrowcmp < SIFT_ROW_BOUNDS_MAX; i++)
		if (row_bound(r, f, RelationGetDescr(scan->indexRelation), rows[i], &s->rowcmp[s->nrowcmp], &s->preds[s->npreds], MemoryContextAlloc(s->cx, sizeof(SiftColValue))))
		{
			s->npreds++;
			s->nrowcmp++;
		}
	s->possible = s->possible && sift_f2_key_set(scan->indexRelation, f, s->preds, s->npreds, &s->keys) && sift_f2_time_window(f, s->preds, s->npreds, &s->time);
	if (s->possible)
		sift_f2_key_plan(f, r->schema->cols, s->preds, s->npreds, &s->keys, &s->keyplan);
	for (int i = 0; i < s->nrowcmp && sift_f2_rel_key_spec(f, &spec); i++)
		sift_key_plan_row_bound(&spec, &s->keyplan, s->rowcmp[i].op, s->rowcmp[i].vals, s->rowcmp[i].n);
	s->possible = s->possible && s->keyplan.state != SIFT_KEY_PLAN_EMPTY;
	MemoryContextSwitchTo(old);
}

void
sift_f2_scan_prepare(IndexScanDesc scan, F2Scan *s)
{
	ColKeys		ck = sift_f2_scan_col_keys(scan->indexRelation);
	ScanKeyData plain_buf[32];
	ScanKey		all = scan->keyData,
				plain = scan->numberOfKeys <= 32 ? plain_buf : palloc(scan->numberOfKeys * sizeof(ScanKeyData));
	const ScanKeyData *rows[SIFT_KEY_COLS_MAX];
	int			nall = scan->numberOfKeys,
				nrows = 0;
	MemoryContext old;

	bool		byval_ok = true;

	for (int k = 0; k < nall; k++)
		if ((all[k].sk_flags & SK_ROW_HEADER) && nrows < lengthof(rows))
		{
			rows[nrows++] = &all[k];
			byval_ok = false;
		}
		else
		{
			plain[k - nrows] = all[k];
			if (all[k].sk_flags & SK_SEARCHARRAY)
				byval_ok = false;
			else if (!(all[k].sk_flags & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL)))
			{
				if (all[k].sk_attno < 1 || all[k].sk_attno > s->itupdesc->natts)
					byval_ok = false;
				else
				{
					const Form_pg_attribute attr = TupleDescAttr(s->itupdesc, all[k].sk_attno - 1);

					if (!attr->attbyval || (all[k].sk_subtype != InvalidOid && all[k].sk_subtype != attr->atttypid))
						byval_ok = false;
				}
			}
		}
	s->rescan_keys_byval = byval_ok;
	old = MemoryContextSwitchTo(s->cx);
	scan->keyData = plain;
	scan->numberOfKeys = nall - nrows;
	s->preds = MemoryContextAlloc(s->cx, Max(nall * (1 + SIFT_COL_SHAPE_PREDS) + s->n_ext_preds, 1) * sizeof(SiftColPred));
	s->npreds = scan->numberOfKeys;
	s->possible = scan_preds(scan, &ck, s->preds);
	scan->keyData = all;
	scan->numberOfKeys = nall;
	if (plain != plain_buf)
		pfree(plain);
#ifdef SIFT_TESTING
	sift_col_test_inval(scan->indexRelation);	/* the catalog lookups of the quals can take a lock that reloads the entry */
#endif
	s->npreds = s->possible ? sift_f2_scan_append_ext(s, sift_f2_net_lane_preds(ck.defs, s->preds, sift_col_preds_keep(s->preds, s->npreds))) : s->npreds;
	plan_keys(scan, s, rows, nrows);
	if (s->possible && s->union_keys != NULL)
	{
		for (int i = 0; i < s->union_keys->n; i++)
			if (s->union_keys->span[i].hi - 1 != s->union_keys->span[i].lo)
			{
				sift_f2_key_set_union(sift_f2_rel(scan->indexRelation), s->union_keys, &s->keys, s->cx);
				s->keyplan.state = SIFT_KEY_PLAN_FULL;
				break;
			}
	}
	if (s->possible && s->router == NULL)
		s->router = sift_f2_scope_member_router(scan->indexRelation, scan->xs_snapshot, s->preds, s->npreds, s->cx);
	return_columns(scan, s);
	s->recheck_all = ck.recheck;
	s->prepared = true;
	MemoryContextSwitchTo(old);
}
