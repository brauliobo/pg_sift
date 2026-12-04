/*
 * col/f2/agg/unnest/dict_int.h - private state shared between dict_map.c and dict_emit.c.
 */
#ifndef SIFT_COL_F2_AGG_UNNEST_DICT_INT_H
#define SIFT_COL_F2_AGG_UNNEST_DICT_INT_H

#include "postgres.h"

#include "agg/expr/pg.h"
#include "agg/pipe.h"
#include "col/f2/agg/unnest/int.h"

#define UDM_PAIR_HT_CAP		4096
#define UDM_PAIR_HT_MASK	(UDM_PAIR_HT_CAP - 1)
#define UDM_PAIR_HT_MAXLOAD	3072

typedef struct UnDictDrv
{
	bool		active;
	SiftVecType vtype;
	size_t		width;
	int16		typlen;
	bool		typbyval;
	SiftAggPgExpr *pg;
	int			slot;
	void	   *data;
	uint64	   *valid;
} UnDictDrv;

typedef struct UnDictPairSlot
{
	uint64		attr_val;
	uint32		dict_code;
	uint32		dim_row;
	uint8		multi;
	uint8		used;
} UnDictPairSlot;

typedef struct UnDictJoinExpr
{
	SiftAggPgExpr *pg;
	int			nin;
	int			rcol[SIFT_AGG_MAX_COLS];
	SiftVxOut	out;
} UnDictJoinExpr;

typedef struct UnDictMap
{
	MemoryContext cx;
	MemoryContext gcx;			/* what was made of the dictionary of dict_gen (sift_dict_cache_valid) */
	uint64		dict_gen;
	bool		batch_active;
	const SiftGranuleDict *dict;
	const uint32 *codes;
	const uint64 *valid0;
	SiftStrView *dict_sv;
	uint8	   *seen;
	uint32		codes_out[SIFT_VEC_LEN];
	uint32		todo[SIFT_VEC_LEN];
	uint32		match_buf[SIFT_VEC_LEN];
	bool		need_elem0_sv;
	bool		any_drv;
	UnDictDrv	drv[SIFT_AGG_MAX_DERIVE];
	bool		dim_active;
	bool		dim_1key;
	int			attr_key_idx;
	int			elem_key_idx;
	int			attr_slot;
	SiftAggPgExpr *dim_kexpr;
	SiftVxOut	dim_kout;
	SiftVecType dim_ktype;
	size_t		dim_kwidth;
	int16		dim_ktyplen;
	bool		dim_ktypbyval;
	void	   *kexpr_data;
	uint64	   *kexpr_valid;
	uint32	   *dim_row;
	uint8	   *dim_multi;
	UnDictPairSlot *pair_ht;
	uint32		pair_used;
	SiftVec		pay_vec[SIFT_STAR_MAX_PAY];
	void	   *pay_data[SIFT_STAR_MAX_PAY];
	uint64	   *pay_valid[SIFT_STAR_MAX_PAY];
	int			njoined;
	UnDictJoinExpr *joined;
	SiftVec   **slot_vec;
	SiftVec   **keyvec;
	SiftVec   **argvec;
	uint64		keep_gen;
	uint64	   *dict_keep;
	uint64	   *batch_keep;
	uint32		batch_keep_cap;
} UnDictMap;

static inline bool
udm_bit_at(const uint64 *m, uint32 i)
{
	return m == NULL || ((m[i >> 6] >> (i & 63)) & 1);
}

extern void udm_copy_vec_cell(MemoryContext cx, SiftVecType t, int16 typlen, bool typbyval,
							  void *dst_arr, uint32 dst_idx, const void *src_arr, uint32 src_idx);
extern void udm_prepare_granule(UnRun *u, UnDictMap *dm, const SiftGranuleDict *dict);
extern void udm_use_dict(UnRun *u, UnDictMap *dm, const SiftGranuleDict *dict);
extern void udm_eval_expr_on_todo(MemoryContext dst_cx, SiftAggPgExpr *pg, SiftVecType vtype, int16 typlen, bool typbyval,
								  const SiftStrView *dict_sv, uint32 dict_n, const uint32 *todo, uint32 ntodo,
								  void *dst_data, uint64 *dst_valid, SiftVxOut *out);
extern void udm_probe_1key_todo(UnRun *u, UnDictMap *dm, const uint32 *todo, uint32 ntodo);

#endif							/* SIFT_COL_F2_AGG_UNNEST_DICT_INT_H */
