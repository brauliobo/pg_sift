#ifndef SIFT_TABLE_F1_FFI_H
#define SIFT_TABLE_F1_FFI_H

#include "postgres.h"
#include "storage/lockdefs.h"
#include "utils/relcache.h"
#include "col/f1/ffi.h"
#include "col/f1/reader.h"
#include "table/f1/table.h"

/* Called from sift_tbl_f1_init */
extern void sift_tbl_f1_cost_init(void);

/* The table is a sift_table of Format 1 */
extern bool sift_f1_tbl_owns(Oid relid);

/* The relation of a source (the index, or the table) and the heap its rows belong to (the table itself for a sift_table); AccessShareLock held until sift_f1_rel_close */
typedef struct SiftF1Rel
{
	Relation	rel;
	Relation	heap;
} SiftF1Rel;

extern SiftF1Rel sift_f1_rel_open(Oid relid, bool is_table);
extern void sift_f1_rel_close(const SiftF1Rel *r);

extern SiftSrcLayout *sift_f1_tbl_layout(Relation rel);
extern void sift_f1_tbl_stats(Relation rel, SiftSrcStats *st);
extern void sift_f1_tbl_preagg(Relation rel, SiftSrcPreagg *pa);

extern void sift_f1_tbl_read(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcVec *vec);
extern bool sift_f1_tbl_dict_match(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *lut);
extern bool sift_f1_tbl_filter_text(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, bool negate, uint64 *bits, bool *left);

#endif
