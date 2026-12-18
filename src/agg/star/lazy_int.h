/*
 * agg/star/lazy_int.h - shared internals for lazy B-tree dimension probing (agg/star/lazy.c, agg/star/lazy_probe.c).
 */
#ifndef SIFT_AGG_STAR_LAZY_INT_H
#define SIFT_AGG_STAR_LAZY_INT_H

#include "postgres.h"

#include "access/genam.h"
#include "executor/executor.h"
#include "utils/sortsupport.h"

#include "agg/star/int.h"
#include "agg/star/lazy.h"
#include "agg/star/row.h"

#define LAZY_MEMO_INIT 64

typedef struct LazyMemoKey
{
	int64		ival[SIFT_STAR_MAX_KEYS];
	uint32		soff[SIFT_STAR_MAX_KEYS];
	uint32		slen[SIFT_STAR_MAX_KEYS];
} LazyMemoKey;

typedef struct LazyMemoEntry
{
	uint64		hash;
	uint32		row;			/* 0 = cached miss, >= 1 = 1-based row in SiftStarDim */
	bool		used;
	LazyMemoKey key;
} LazyMemoEntry;

typedef struct LazySharedEnt
{
	uint64		hash;
	bool		used;
	bool		found;
	ItemPointerData tid;
	uint32		pay_valid;
	LazyMemoKey key;
	bool		pay_null[SIFT_STAR_MAX_PAY];
	int64		pay_i[SIFT_STAR_MAX_PAY];
	uint32		pay_off[SIFT_STAR_MAX_PAY];
	uint32		pay_len[SIFT_STAR_MAX_PAY];
} LazySharedEnt;

typedef struct LazyShared
{
	struct LazyShared *next;
	MemoryContext cx;
	Oid			heap_relid, index_relid;
	Snapshot	snapshot;
	ScanDirection dir;
	int			nkeys, npay, ntb, nconst;
	AttrNumber	key_attnum[SIFT_STAR_MAX_KEYS];
	Oid			key_typid[SIFT_STAR_MAX_KEYS], key_coll[SIFT_STAR_MAX_KEYS];
	uint8		key_cls[SIFT_STAR_MAX_KEYS];
	AttrNumber	pay_attnum[SIFT_STAR_MAX_PAY];
	uint8		pay_cls[SIFT_STAR_MAX_PAY];
	AttrNumber	tb_attnum[SIFT_STAR_MAX_KEYS];
	Oid			tb_op[SIFT_STAR_MAX_KEYS], tb_coll[SIFT_STAR_MAX_KEYS];
	bool		tb_nulls_first[SIFT_STAR_MAX_KEYS];
	List	   *qual_nodes;
	LazySharedEnt *ht;
	uint32		cap, used;
	char	   *arena;
	uint64		arena_used, arena_cap, budget;
} LazyShared;

struct SiftStarLazy
{
	MemoryContext cx, dim_cx, probe_cx;
	Relation	heap, index;
	bool		close_index;
	Oid			heap_relid, index_relid;
	PlanState  *limit_ps, *iss_ps;
	Snapshot	snapshot;
	ScanDirection dir;
	IndexScanDesc iscan;
	IndexScanDesc range_iscan;
	bool		can_range;
	RegProcedure range_ge_proc, range_le_proc;
	TupleTableSlot *slot, *best_slot;
	ExprContext *econtext;
	ExprState  *qual;
	List	   *qual_nodes;
	StarRead	rd;
	int			nkeys, npay, nconst;
	ScanKeyData const_skey[SIFT_STAR_MAX_KEYS];
	AttrNumber	key_attnum[SIFT_STAR_MAX_KEYS], idx_col[SIFT_STAR_MAX_KEYS];
	uint8		col_to_key[SIFT_STAR_MAX_KEYS];
	Oid			key_typid[SIFT_STAR_MAX_KEYS], key_coll[SIFT_STAR_MAX_KEYS];
	RegProcedure key_eq_proc[SIFT_STAR_MAX_KEYS];
	AttrNumber	pay_attnum[SIFT_STAR_MAX_PAY];
	int			ntb;
	AttrNumber	tb_attnum[SIFT_STAR_MAX_KEYS];
	Oid			tb_op[SIFT_STAR_MAX_KEYS], tb_coll[SIFT_STAR_MAX_KEYS];
	bool		tb_nulls_first[SIFT_STAR_MAX_KEYS];
	SortSupportData tb_ssup[SIFT_STAR_MAX_KEYS];
	LazyMemoEntry *memo;
	uint32		memo_cap;
	uint32		memo_used;
	char	   *memo_arena;
	uint64		memo_arena_used, memo_arena_cap, orig_budget;
	LazyShared *shared;
	bool		shared_hit;
	int8		shared_pay_map[SIFT_STAR_MAX_PAY];
	uint32		shared_pay_mask;
};

extern void sift_star_lazy_shared_bind(SiftStarLazy *lz, const EState *estate, uint64 budget);
extern const Var *sift_star_lazy_resolve_ios_var(PlanState *scan_ps, const Var *v);
extern Node *sift_star_lazy_rewrite_ios_expr(Node *node, void *ctx);
extern bool sift_star_lazy_match_index_keys_at(Relation ix, int offset, int nkeys, const AttrNumber *key_attnum,
											   const Oid *key_typid, const Oid *key_coll,
											   AttrNumber *idx_col, RegProcedure *eq_proc);
extern bool sift_star_lazy_match_const_col(Relation ix, int col, const Node *ix_expr, Index scanrelid,
										   List *static_quals, ScanKeyData *skey_out);
extern void sift_star_lazy_set_index(SiftStarLazy *lz, Relation ix, const AttrNumber *idx_col, const RegProcedure *eq_proc,
									 int nconst, const ScanKeyData *const_skey, ScanDirection dir);

#endif							/* SIFT_AGG_STAR_LAZY_INT_H */
