/*
 * table/f1/seg_int.h - shared between the pieces of the column groups of a sift_table.
 */
#ifndef SIFT_SEG_INT_H
#define SIFT_SEG_INT_H

#include "col/codec/codec.h"
#include "col/pg.h"
#include "core/memtrack.h"
#include "table/f1/table.h"

struct SiftTblLayout {
	SiftColSchema *schema;
	int natts;
	int *leaf;
	int exc;
	SiftColShredAdapter *shred;
	int *first;
};

typedef struct VerGroup {
	uint64 gen;
	uint32 nsb;
	uint32 *sb;
	SiftColVerSum *sum;
} VerGroup;

#define SIFT_TBL_FETCH_SCANS 256

struct SiftTblGroupCache {
	uint64 pkey;
	SiftColLeafStats *pls;
};

typedef struct SealWriter {
	Relation rel;
	const SiftTblLayout *l;
	const SiftCcPolicy *policy;
	MemoryContext cxt;
	SiftColBatch *batch;
	SiftWriteTarget *wt;
	SiftColSegWriter *w;
	uint64 expect;
	int format;
	Size budget;
} SealWriter;

extern void sift_rs_f1_gcache_drop(void *st);
extern void *sift_rs_f1_gcache_schema_by_gen(const void *st, uint64 gen);
extern void *sift_rs_f1_gcache_schema_by_hash(const void *st, uint64 hash);
extern void sift_rs_f1_gcache_schema_put(const void *st, uint64 gen, uint64 hash, void *schema);
extern bool sift_rs_f1_gcache_vg_get(const void *st, uint64 gen, uint32 *nsb_out, const uint32 **sbs_out, const SiftColVerSum **sums_out);
extern uint32 sift_rs_f1_gcache_vg_copy(const void *st, uint64 gen, uint32 *sbs_dst, SiftColVerSum *sums_dst, uint32 cap);
extern void sift_rs_f1_gcache_vg_put(const void *st, uint64 gen, const uint32 *sbs, const SiftColVerSum *sums, uint32 nsb);
extern void sift_rs_f1_gcache_vg_retain(const void *st, const uint64 *live_gens, int n);
extern bool sift_rs_f1_pwb_needs_page(const void *st, uint64 gen, uint32 page_idx, uint16 nrows, int ncols);
extern void sift_rs_f1_pwb_finish_page(const void *st, uint64 gen, uint32 page_idx, uint16 nrows, const bool *ovf, const bool *jnull, int ncols);
extern void sift_rs_f1_pwb_merge(const void *st, uint64 gen, bool *wovf, bool *wjnull, int ncols);
extern void sift_rs_f1_pwb_retain(const void *st, const uint64 *live_gens, int n);
extern bool sift_rs_f1_fcache_valid(const void *st, uint32 dir_version, TransactionId tx_xmin, uint32 (*live_ver_cb)(void *), void *rel);
extern void *sift_rs_f1_fcache_find(const void *st, uint32 sb);
extern int sift_rs_f1_fcache_drain_all(const void *st, void **dst, int cap);
extern void sift_rs_f1_fcache_slots(const void *st, void **dst);
extern int sift_rs_f1_fcache_pick(const void *st, const uint64 *bytes, uint64 budget, bool begin);
extern void *sift_rs_f1_fcache_take(const void *st, int idx);
extern void sift_rs_f1_fcache_install(const void *st, int idx, void *scan, uint32 sb, uint32 dir_version, TransactionId tx_xmin);
extern void sift_rs_f1_fcache_push_dropped(const void *st, void *scan);
extern void sift_rs_f1_fcache_sweep_dropped(const void *st, bool all, bool (*can_free)(void *), void (*free_cb)(void *));

extern SiftCcPolicy *layout_policy(Relation rel, const SiftTblLayout *l);
extern const SiftTblLayout *layout_of(Relation rel, SiftTblRel *st);
extern void row_in(const SiftTblLayout *l, TupleDesc desc, ItemPointer tid, const Datum *values, const bool *isnull, SiftColRow *row);
extern Datum image_datum(Form_pg_attribute att, const char *p, uint32 len);
extern Datum value_out(const SiftColDef *def, Form_pg_attribute att, const SiftColVec *vec, uint32 i);
extern SiftColSchema *schema_of(Relation rel, SiftTblRel *st, const SiftSegEntry *e);
extern bool seg_page(Relation rel, SiftTblSeg *seg, uint32 idx, Page copy);
extern void seal_flush(SealWriter *sw);

static inline int tbl_col_format(bool vers) {
	return vers ? Max(sift_col_format_minor, SIFT_COL_FORMAT_VERS) : sift_col_format_minor;
}

static inline bool any_vers(const SiftSegEntry *sel, int n) {
	for (int i = 0; i < n; i++)
		if ((sel[i].flags & SIFT_SEG_VERS) || (sel[i].format < SIFT_COL_FORMAT_VERS && sel[i].reserved != 0))
			return true;
	return false;
}

static inline struct SiftTblGroupCache *gcache_of(SiftTblRel *st) {
	if (st->gcache == NULL)
		st->gcache = MemoryContextAllocZero(st->cxt, sizeof(struct SiftTblGroupCache));
	return st->gcache;
}

static inline bool dir_pressure(const SiftTblRel *st) {
	return st->dir->nsegs > sift_tbl_max_segments / 2;
}

static inline bool dir_backpressure(const SiftTblRel *st) {
	int bp = sift_tbl_opt_int(st, SIFT_TBLOPT_BACKPRESSURE);
	return bp > 0 && st->dir->nsegs * 100 > bp * sift_tbl_max_segments;
}

#endif
