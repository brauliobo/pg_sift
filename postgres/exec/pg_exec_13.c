#include "postgres.h"
#include "postgres/pg_storage.h"
#include "core/span.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/datum.h"
#include "agg/ext.h"
#include "agg/gen/gen.h"
#include "agg/par/ffi.h"
#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/ffi.h"
#include "col/granule/filter.h"
#include "col/f2/scan/int.h"
#include "col/pg.h"
#include "core/ffi.h"
#include "core/pg.h"
#include "core/runtime.h"
#include "postgres/ffi.h"
#include "postgres/pg_exec_group.h"

static inline int sift_f2_offer_leaf(const SiftF2GranOffer *o, int leaf) { return o->phys == NULL ? leaf : o->phys[leaf]; }

SiftStatus sift_pg_f2store_sift_preagg_cube_desc(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((bool (*) (const SiftPreaggCubeDesc *, void *)) p_0)((const SiftPreaggCubeDesc *) p_1, p_2))); }
SiftStatus sift_pg_f2store_spec(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);
	PartBind *pb = (PartBind *) (*p_1);
	(void) (({
					  void *result_p0 = (void *) pa->spec;
					  void *result_p1 = pa->group;
					  void *result_p2 = pa->fc;
					  void *result_p3 = (void *) pa->star;
					  void *result_p4 = pb && pb->pp ? (void *) &pb->pp->cube[pb->cube] : NULL;
					  void *result_p5 = pa->kb;
					  void *result_p6 = &pa->dvec;
					  void *result_p7 = pa->ddata;
					  void *result_p8 = pa->scratch;
					  void *result_p9 = (void *) pa->key_type;
					  int32 result_s0 = pa->spec->naggs;
					  int32 result_s1 = pa->spec->nkeys;
					  int32 result_s2 = pa->spec->ext ? pa->spec->ext->ndims : 0;
					  int32 result_s3 = (int32) pa->fold_cap;
					  bool result_b0 = pa->spec->ext != NULL;
					  bool result_b1 = pb && pb->has_dist;
					  (*b_0) = result_b0;
					  (*b_1) = result_b1;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*p_2) = result_p2;
					  (*p_3) = result_p3;
					  (*p_4) = result_p4;
					  (*p_5) = result_p5;
					  (*p_6) = result_p6;
					  (*p_7) = result_p7;
					  (*p_8) = result_p8;
					  (*p_9) = result_p9;
					  (*s_0) = result_s0;
					  (*s_1) = result_s1;
					  (*s_2) = result_s2;
					  (*s_3) = result_s3;
					  (void) 0;
				  }));
	); }
SiftStatus
sift_pg_f2store_key_dim(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6,
						void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint32 *w_0,
						uint32 *w_1, uint32 *w_2, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0,
						bool *b_1, bool *b_2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(PartBind *pb = (PartBind *) (*p_1); (void) (({
					  void *result_p0 = pb->key_dim;
					  void *result_p1 = pb->key_scale;
					  void *result_p2 = pb->dict;
					  void *result_p3 = pb->dist_dict;
					  void *result_p4 = pb->pred_dim;
					  void *result_p5 = pb->qual_dim;
					  void *result_p6 = (void *) pb->quals;
					  void *result_p7 = pb->fcol_dim;
					  void *result_p8 = pb->agg_cell_mode;
					  void *result_p9 = (void *) pb->exc;
					  uint64 result_u0 = pb->eval_fclause_mask;
					  uint64 result_u1 = pb->residual_fclause_mask;
					  uint64 result_u2 = (uint64) (uintptr_t) (pb->pp ? &pb->pp->cube[pb->cube] : NULL);
					  uint32 result_w0 = (uint32) pb->scope.mode;
					  uint32 result_w1 = (uint32) pb->reads.minmax;
					  uint32 result_w2 = (uint32) pb->scope.scope_dim;
					  int32 result_s0 = pb->nquals;
					  int32 result_s1 = pb->nexc;
					  int32 result_s2 = pb->nqual_leaves;
					  int32 result_s3 = pb->map_dim;
					  bool result_b0 = pb->cond_streams && pb->ncond_streams > 0;
					  bool result_b1 = pb->pp && pb->pp->wire_layout == SIFT_PAG_WIRE_SOA;
					  bool result_b2 = pb->has_cond_stream;
					  (*b_0) = result_b0;
					  (*b_1) = result_b1;
					  (*b_2) = result_b2;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*p_2) = result_p2;
					  (*p_3) = result_p3;
					  (*p_4) = result_p4;
					  (*p_5) = result_p5;
					  (*p_6) = result_p6;
					  (*p_7) = result_p7;
					  (*p_8) = result_p8;
					  (*p_9) = result_p9;
					  (*s_0) = result_s0;
					  (*s_1) = result_s1;
					  (*s_2) = result_s2;
					  (*s_3) = result_s3;
					  (*u_0) = result_u0;
					  (*u_1) = result_u1;
					  (*u_2) = result_u2;
					  (*w_0) = result_w0;
					  (*w_1) = result_w1;
					  (*w_2) = result_w2;
					  (void) 0;
				  }));
	); }
SiftStatus sift_pg_f2store_vec(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);

				  (void) (({
					  void *result_p0 = &pa->kb->n;
					  void *result_p1 = pa->kb->vec;
					  void *result_p2 = pa->kb->vp;
					  void *result_p3 = pa->kb->data;
					  void *result_p4 = pa->kb->valid;
					  void *result_p5 = pa->kb->any_null;
					  void *result_p6 = pa->fold_cells;
					  void *result_p7 = pa->fold_acc;
					  void *result_p8 = pa->bin_out;
					  void *result_p9 = (void *) pa->first;
					  uint64 result_u0 = (uint64) (uintptr_t) pa->key_leaf;
					  uint64 result_u1 = (uint64) (uintptr_t) pa->agg_leaf;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*p_2) = result_p2;
					  (*p_3) = result_p3;
					  (*p_4) = result_p4;
					  (*p_5) = result_p5;
					  (*p_6) = result_p6;
					  (*p_7) = result_p7;
					  (*p_8) = result_p8;
					  (*p_9) = result_p9;
					  (*u_0) = result_u0;
					  (*u_1) = result_u1;
					  (void) 0;
				  }));
	); }
SiftStatus
sift_pg_f2store_agg_class(void **p_0, void **p_1, void **p_2, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint32 *w_0,
						  uint32 *w_1, uint32 *w_2, uint32 *w_3, uint32 *w_4, int32 *s_0, int32 *s_1, int32 *s_2,
						  int32 *s_3, bool *b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);
		PartBind   *pb = (PartBind *) (*p_1);
		{
			const int	j = (*s_1);
			const SiftAggSpec *sp = pa ? pa->spec : (const SiftAggSpec *) (*p_2);
			const SiftAggCall *ac = (sp && j >= 0 && j < sp->naggs) ? &sp->agg[j] : NULL;
			const AggBind *ab = (pb && pb->agg && j >= 0) ? &pb->agg[j] : NULL;
			({
				void *result_p0 = (void *) ac;
				void *result_p1 = ab ? (void *) ab->member : NULL;
				uint32 result_w0 = ac ? (uint32) ac->kind : 0;
				uint32 result_w1 = ab ? (uint32) ab->src : 0;
				uint32 result_w2 = ac ? ac->arg.typid : 0;
				uint32 result_w3 = ac ? (uint32) sift_agg_class(ac->arg.typid) : 0;
				uint32 result_w4 = ab ? (uint32) ab->dist_kind : 0;
				int32 result_s0 = ac ? ac->fclause : 0;
				int32 result_s1 = ac ? ac->arg.jleaf : 0;
				int32 result_s2 = ac ? ac->arg.derive : 0;
				int32 result_s3 = ab ? ab->idx : 0;
				uint64 result_u0 = (pa && ac) ? (uint64) pa->agg_leaf[j] : 0;
				uint64 result_u1 = ac ? (uint64) ac->arg.scale : 0;
				uint64 result_u2 = ac ? (uint64) ac->arg.jmember : 0;
				bool result_b0 = ab && ab->linear;
				(*b_0) = result_b0;
				(*p_0) = result_p0;
				(*p_1) = result_p1;
				(*p_2) = 0;
				(*s_0) = result_s0;
				(*s_1) = result_s1;
				(*s_2) = result_s2;
				(*s_3) = result_s3;
				(*u_0) = result_u0;
				(*u_1) = result_u1;
				(*u_2) = result_u2;
				(*w_0) = result_w0;
				(*w_1) = result_w1;
				(*w_2) = result_w2;
				(*w_3) = result_w3;
				(*w_4) = result_w4;
				(void) 0;
			});
		}
	); }
SiftStatus sift_pg_f2store_fold_cells(void *p_0, void *p_2, void *p_3, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggPreagg *pa = (SiftAggPreagg *) p_0;

		(pa->fold_cells = (int *) p_2, pa->fold_acc = (AggAcc *) p_3, (void) (pa->fold_cap = w_1));
	); }
SiftStatus sift_pg_f2store_builtin_ctzll(void *p_1, uint64 u_0, uint32 w_1, int32 s_1, bool b_0, bool b_1, bool b_2, bool b_3, SiftErrBuf *err) { SIFT_LEAF_TRY(PartBind *pb = (PartBind *) p_1;
				  pb->has_cond_stream |= b_0,
				  b_1 ? (pb->agg[s_1] = (AggBind){.src = ASRC_RESIDUAL, .idx = __builtin_ctzll(u_0), .leaf = -1}, 0)
					  : 0,
				  b_2 ? (pb->eval_fclause_mask |= u_0) : 0, b_3 ? (pb->residual_fclause_mask |= u_0) : 0,
				  pb->agg_cell_mode[s_1] = (uint8) w_1;
	); }
SiftStatus sift_pg_f2store_map_dim(void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PartBind   *pb = (PartBind *) p_1;
		(void) (pb->map_dim = s_1);
	); }
SiftStatus sift_pg_f2store_agg(void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		PartBind   *pb = (PartBind *) p_1;
		(void) (pb->agg[s_1].member = (const char *) p_2);
	); }
SiftStatus sift_pg_f2store_star_key_dim(void **p_0, void **p_1, uint32 *w_0, int32 *s_0, int32 *s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);
	PartBind *pb = (PartBind *) (*p_1);
	(void) (({
					  void *result_p0 = pb->star_key_dim[(*s_1)];
					  void *result_p1 = (void *) &pa->spec->ext->dim[(*s_1)];
					  uint32 result_w0 = (uint32) pa->spec->ext->dim[(*s_1)].mode;
					  int32 result_s0 = pa->spec->ext->dim[(*s_1)].nkeys;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*s_0) = result_s0;
					  (*s_1) = 0;
					  (*w_0) = result_w0;
					  (void) 0;
				  }));
	); }
SiftStatus sift_pg_f2store_agg_spec_nvec(void **p_0, void **p_1, void **p_2, uint64 *u_0, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);

				  (void) (({
					  void *result_p0 = (void *) (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->fcol;
					  void *result_p1 = (void *) (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->filter;
					  uint64 result_u0 = sizeof(SiftClause);
					  int32 result_s0 = (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->nfcols;
					  int32 result_s1 = (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->nfilters;
					  int32 result_s2 = sift_agg_spec_nvec(pa ? pa->spec : (const SiftAggSpec *) (*p_2));
					  int32 result_s3 = sift_agg_spec_fvec(pa ? pa->spec : (const SiftAggSpec *) (*p_2));
					  bool result_b0 = (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->scope_weights != NULL;
					  (*b_0) = result_b0;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*p_2) = 0;
					  (*s_0) = result_s0;
					  (*s_1) = result_s1;
					  (*s_2) = result_s2;
					  (*s_3) = result_s3;
					  (*u_0) = result_u0;
					  (void) 0;
				  }));
	); }
SiftStatus sift_pg_f2store_kind(void **p_0, void **p_1, int64 *i_0, uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, bool *b_1, bool *b_2, double *f_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0)		? ({
		void *result_p0 = (*p_0);
		void *result_p1 = (void *) ((const SiftPred *) (*p_0))->s.bytes;
		int64 result_i0 = ((const SiftPred *) (*p_0))->i;
		uint32 result_w0 = (uint32) ((const SiftPred *) (*p_0))->op;
		uint32 result_w1 = (uint32) ((const SiftPred *) (*p_0))->kind;
		uint32 result_w2 = ((const SiftPred *) (*p_0))->set.n;
		uint32 result_w3 = ((const SiftPred *) (*p_0))->s.len;
		int32 result_s0 = 0;
		int32 result_s1 = ((const SiftPred *) (*p_0))->group;
		int32 result_s2 = ((const SiftPred *) (*p_0))->vec;
		double result_f0 = ((const SiftPred *) (*p_0))->f;
		bool result_b0 = ((const SiftPred *) (*p_0))->empty_array;
		bool result_b1 = ((const SiftPred *) (*p_0))->set.empty;
		bool result_b2 = ((const SiftPred *) (*p_0))->set.has_nan;
		(*b_0) = result_b0;
		(*b_1) = result_b1;
		(*b_2) = result_b2;
		(*f_0) = result_f0;
		(*i_0) = result_i0;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*s_0) = result_s0;
		(*s_1) = result_s1;
		(*s_2) = result_s2;
		(*w_0) = result_w0;
		(*w_1) = result_w1;
		(*w_2) = result_w2;
		(*w_3) = result_w3;
		(void) 0;
	})
						  : (*s_2) >= 0 ? ({
								void *result_p0 = (void *) &((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)];
								void *result_p1 =
									(void *) ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].s.bytes;
								int64 result_i0 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].i;
								uint32 result_w0 = (uint32) ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].op;
								uint32 result_w1 = (uint32) ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].kind;
								uint32 result_w2 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].set.n;
								uint32 result_w3 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].s.len;
								int32 result_s0 = ((const SiftClause *) (*p_0))[(*s_1)].npred;
								int32 result_s1 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].group;
								int32 result_s2 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].vec;
								double result_f0 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].f;
								bool result_b0 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].empty_array;
								bool result_b1 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].set.empty;
								bool result_b2 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].set.has_nan;
								(*b_0) = result_b0;
								(*b_1) = result_b1;
								(*b_2) = result_b2;
								(*f_0) = result_f0;
								(*i_0) = result_i0;
								(*p_0) = result_p0;
								(*p_1) = result_p1;
								(*s_0) = result_s0;
								(*s_1) = result_s1;
								(*s_2) = result_s2;
								(*w_0) = result_w0;
								(*w_1) = result_w1;
								(*w_2) = result_w2;
								(*w_3) = result_w3;
								(void) 0;
							})
										: ({
											  int32 result_s0 = ((const SiftClause *) (*p_0))[(*s_1)].npred;
											  (*b_0) = 0;
											  (*b_1) = 0;
											  (*b_2) = 0;
											  (*f_0) = 0;
											  (*i_0) = 0;
											  (*p_0) = 0;
											  (*p_1) = 0;
											  (*s_0) = result_s0;
											  (*s_1) = 0;
											  (*s_2) = 0;
											  (*w_0) = 0;
											  (*w_1) = 0;
											  (*w_2) = 0;
											  (*w_3) = 0;
											  (void) 0;
										  })));
}
SiftStatus sift_pg_f2store_set(void *p_0, void *p_1, uint32 w_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(memset(p_1, 0, sizeof(SiftColValue)),
				  b_0 ? (void) (((SiftColValue *) p_1)->v.i = ((const SiftPred *) p_0)->set.values[w_1].i)
					  : (void) (((SiftColValue *) p_1)->v.f = ((const SiftPred *) p_0)->set.values[w_1].f));
}
SiftStatus sift_pg_f2store_col_def_is_wide(void **p_0, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		bool result_b0 = sift_col_def_is_wide((const SiftColDef *) (*p_0));
		bool result_b1 = sift_col_def_has_path((const SiftColDef *) (*p_0));
		(*b_0) = result_b0;
		(*b_1) = result_b1;
		(*p_0) = 0;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_cols(void **p_0, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = (void *) ((const SiftColSchema *) (*p_0))->cols;
		int32 result_s0 = ((const SiftColSchema *) (*p_0))->ncols;
		(*p_0) = result_p0;
		(*s_0) = result_s0;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_poison(void **p_0, void **p_1, void **p_2, uint32 *w_0, uint32 *w_1, int32 *s_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2Pull *pull = *p_0;
		*p_0 = pull->poison;
		*p_1 = &pull->gv;
		*p_2 = (void *) pull->gm;
		*w_0 = pull->n;
		*w_1 = (uint32) pull->spec.group[(*s_1)].image;
		*s_0 = pull->spec.group[(*s_1)].leaf;
		*s_1 = 0;
	); }
SiftStatus sift_pg_f2store_grp(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, uint32 w_1, uint32 w_2, uint32 w_3, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) (((SiftF2Pull *) p_0)->grp[s_1] = (PullGroup){.doc_valid = (uint64 *) p_1,
																	   .lay = {.n_parents = w_1,
																			   .n_elems = w_2,
																			   .block_elem_off = (uint32 *) p_2,
																			   .lengths = (uint32 *) p_3,
																			   .offsets = (uint32 *) p_4},
																	   .has_layout = true,
																	   .every_elem = true,
																	   .n_elems = w_2,
																	   .child_data = {p_5},
																	   .child_valid = {(uint64 *) p_6},
																	   .child_type = {(SiftVecType) w_3}}));
}
SiftStatus sift_pg_f2store_star_in(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = (void *) ((TwoPreaggCtx *) (*p_0))->u->ps.pred;
		void *result_p1 = ((TwoPreaggCtx *) (*p_0))->pb.eb.pred_dim;
		void *result_p2 = ((TwoPreaggCtx *) (*p_0))->pb.dict;
		void *result_p3 = ((TwoPreaggCtx *) (*p_0))->star_in;
		void *result_p4 = ((TwoPreaggCtx *) (*p_0))->gcx;
		void *result_p5 = &((TwoPreaggCtx *) (*p_0))->validation_mem;
		int32 result_s0 = ((TwoPreaggCtx *) (*p_0))->u->ps.npred;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*p_3) = result_p3;
		(*p_4) = result_p4;
		(*p_5) = result_p5;
		(*s_0) = result_s0;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_star_in_106_3(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((TwoPreaggCtx *) p_0)->star_in = (TwoStarIn *) p_1)); }
SiftStatus sift_pg_f2store_star_in_106_3_2(void **p_0, void **p_1, uint32 *w_0, int32 *s_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = (void *) ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].src;
		void *result_p1 = (void *) ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].vals;
		uint32 result_w0 = ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].n;
		int32 result_s0 = ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].nsrc;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*s_0) = result_s0;
		(*s_1) = 0;
		(*w_0) = result_w0;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_star_in_106_3_3(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) (((TwoPreaggCtx *) p_0)->star_in[s_1] = (TwoStarIn){
					.src = (const SiftColValue *) p_1, .nsrc = s_2, .vals = (int64 *) p_2, .n = (uint16) w_1}));
}
SiftStatus sift_pg_f2store_cells(void **p_0, void **p_1, uint32 *w_0, uint32 *w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftPreaggGran *gran = *p_0;
		*p_0 = gran->cells;
		*p_1 = (void *) gran->soa;
		*w_0 = gran->ncells;
		*w_1 = gran->granule;
		*b_0 = gran->pruned_all;
	); }
SiftStatus sift_pg_f2store_rel_106_4(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, uint64 *u_0, uint32 *w_0, uint32 *w_1, uint32 *w_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = ((const SiftF2GranOffer *) (*p_0))->rel;
		void *result_p1 = (void *) ((const SiftF2GranOffer *) (*p_0))->part;
		void *result_p2 = (void *) ((const SiftF2GranOffer *) (*p_0))->gd;
		void *result_p3 = (void *) ((const SiftF2GranOffer *) (*p_0))->patch;
		void *result_p4 = (void *) ((const SiftF2GranOffer *) (*p_0))->patch_attno;
		void *result_p5 = (void *) ((const SiftF2GranOffer *) (*p_0))->schema;
		uint64 result_u0 =
			((const SiftF2GranOffer *) (*p_0))->patch ? ((const SiftF2GranOffer *) (*p_0))->patch->attnum_bloom : 0;
		uint32 result_w0 = ((const SiftF2GranOffer *) (*p_0))->g;
		uint32 result_w1 =
			((const SiftF2GranOffer *) (*p_0))->gd ? ((const SiftF2GranOffer *) (*p_0))->gd->nrows : 0;
		uint32 result_w2 =
			((const SiftF2GranOffer *) (*p_0))->part ? ((const SiftF2GranOffer *) (*p_0))->part->hdr.ncols : 0;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*p_3) = result_p3;
		(*p_4) = result_p4;
		(*p_5) = result_p5;
		(*u_0) = result_u0;
		(*w_0) = result_w0;
		(*w_1) = result_w1;
		(*w_2) = result_w2;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_unconstify(void **p_0, void **p_1, void **p_2, uint32 *w_0, uint32 *w_1, int32 *s_1, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*b_0) ? (void) (unconstify(SiftPart *, ((const SiftF2GranOffer *) (*p_0))->part)->zone_cache =
							 (void **) (*p_1))
		: (*b_1)
			? (void) (unconstify(SiftPart *, ((const SiftF2GranOffer *) (*p_0))->part)->zone_cache[(*s_1)] = (*p_1))
			: (void) (({
				  void *result_p0 = unconstify(SiftPart *, ((const SiftF2GranOffer *) (*p_0))->part);
				  void *result_p1 = ((const SiftF2GranOffer *) (*p_0))->part->zone_cache;
				  void *result_p2 = (((const SiftF2GranOffer *) (*p_0))->part->zone_cache && (*s_1) >= 0 &&
									 (uint32) (*s_1) < ((const SiftF2GranOffer *) (*p_0))->part->hdr.ncols)
										? ((const SiftF2GranOffer *) (*p_0))->part->zone_cache[(*s_1)]
										: NULL;
				  uint32 result_w0 = ((const SiftF2GranOffer *) (*p_0))->part->hdr.ncols;
				  uint32 result_w1 = ((const SiftF2GranOffer *) (*p_0))->part->hdr.ngranules;
				  (*b_0) = 0;
				  (*b_1) = 0;
				  (*p_0) = result_p0;
				  (*p_1) = result_p1;
				  (*p_2) = result_p2;
				  (*s_1) = 0;
				  (*w_0) = result_w0;
				  (*w_1) = result_w1;
				  (void) 0;
			  })));
}
SiftStatus sift_pg_f2store_f2_offer_leaf(void *p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = sift_f2_offer_leaf((const SiftF2GranOffer *) p_0, (*s_1)))); }
SiftStatus sift_pg_f2store_scan(void **p_0, void **p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = ((const AggScan *) (*p_0))->scan;
		void *result_p1 = ((const AggScan *) (*p_0))->host;
		void *result_p2 = ((const AggScan *) (*p_0))->scan ? ((const AggScan *) (*p_0))->scan->xs_snapshot : NULL;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_check_for_serializable_conflict_out_needed(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = CheckForSerializableConflictOutNeeded((Relation) p_0, (Snapshot) p_1))); }
SiftStatus sift_pg_f2store_agg_key_bin_107_0(void **p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_key_bin((const SiftAggSpec *) (*p_0), (int) u_0))); }
SiftStatus sift_pg_f2store_agg_correction_view_107_0(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftGranuleView *) (*p_2) = sift_agg_correction_view((const SiftF2GranOffer *) p_0, (const bool *) p_1))); }
SiftStatus sift_pg_f2store_preagg_part_open_section(void **p_0, void *p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_part_open_section((Relation) (*p_0), (const SiftPart *) p_1, (uint16) u_0))); }
SiftStatus sift_pg_f2store_preagg_cond_open(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_cond_open((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2store_preagg_cd_read(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_cd_read((Relation) (*p_0), (const SiftDerivedRecord *) p_1, (const SiftPart *) p_2))); }
SiftStatus sift_pg_f2store_preagg_cd_granule_digest(void *p_0, void *p_1, void *p_2, void **p_3, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftPreaggCdDigest *) (*p_3) = sift_preagg_cd_granule_digest(
							  p_0, u_0, (const Bitmapset *) p_1, (const SiftF2Store *) p_2)));
}
SiftStatus sift_pg_f2store_preagg_packed_dv(void **p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_packed_dv((*p_0), p_1, p_2, (uint32) u_0, u_1,
																  (const SiftGranuleDesc *) p_3)));
}
SiftStatus sift_pg_f2store_f2_deletes_heard(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_deletes_heard((Relation) p_0, (Relation) p_1, (Snapshot) p_2))); }
SiftStatus sift_pg_f2store_stage_flush(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_stage_flush((Relation) p_0)); }
SiftStatus sift_pg_f2store_agg_note_preagg_used(uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_note_preagg_used((Oid) u_0)); }
SiftStatus sift_pg_f2store_derived_cursor_open(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_derived_cursor_open((Relation) (*p_0), (const SiftColMetaPageData *) p_1,
															(SiftDerivedLedger *) p_2)));
}
SiftStatus sift_pg_f2store_agg_qual_plan_optional(void *p_0, void *p_1, void *p_2, void *p_3, int32 *s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_qual_plan_optional((const SiftAggSpec *) p_0, (Relation) p_1,
															   (List **) p_2, (List **) p_3, s_1)));
}
SiftStatus sift_pg_f2store_f2_pin_dv_granule(void *p_0, void *p_1, void *p_2, void **p_4, uint64 u_0, uint64 u_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*p_4) = (void *) sift_f2_pin_dv_granule((Relation) p_0, (SiftF2PartPin *) p_1, (uint32) u_0),
				  (void) ((*b_0) = p_2 && (u_1 || sift_pdel_idx_may_hit_granule(
													  (const SiftPendDelIndex *) p_2,
													  &sift_f2_pin_tidx((Relation) p_0,
																		(SiftF2PartPin *) p_1)[(uint32) u_0]))));
}
SiftStatus sift_pg_f2store_open(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_4) = ((SiftDeltaReader *) p_0)->source, ((SiftDeltaReader *) p_0)->source = NULL,
				  sift_f2_delta_ops.open((SiftDeltaReader *) p_0,
										 &(SiftDeltaPart){(Relation) p_1, (const SiftPartitionEntry *) p_2,
														  (const SiftPartTailView *) p_3, u_0,
														  (const SiftPart *) (uintptr_t) u_1, (*p_4), NULL}));
}

typedef struct SiftRsScanState {
	CustomScanState css;
	void *rs;
} SiftRsScanState;
static inline uint64 ile_stmt(int k, void *p) {
	if (k == 0)
		pgstat_count_index_scan((Relation)p);
	else if (k == 1)
		pgstat_count_heap_scan((Relation)p);
	else if (k == 2)
		SIFT_COL_OPEN_GATE();
	else if (k == 3)
		ResetExprContext((ExprContext *)p);
	else
		CHECK_FOR_INTERRUPTS();
	return 0;
}
static const SiftHybridStore agg_text_store = {.host = SIFT_HYB_HOST_TABLE};

SiftStatus sift_ile_switch(MemoryContextData *arg0, uint64 *out) {
	out[0] = (U(MemoryContextSwitchTo(arg0)));
	return SIFT_STATUS_OK;
}

SiftStatus
sift_ile_alloc(MemoryContext ctx, uint64 size, bool zero, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	status;
	MemoryContext mcx = ctx ? ctx : CurrentMemoryContext;

	if (likely(size <= MaxAllocSize))
	{
		void	   *p = sift_host_alloc((HostMemCtx *) mcx, NULL, size, 0, zero, err);

		if (likely(p != NULL))
		{
			out[0] = U(p);
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, status)
	{
		out[0] = U(MemoryContextAllocExtended(mcx, size, zero ? MCXT_ALLOC_ZERO : 0));
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ile_free(void *arg0, uint64 *out, SiftErrBuf *err)
{
	(void) err;
	pfree(arg0);
	out[0] = 0;
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_owned(uint64 arg0, void *arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((
			arg3 != 0 ? ((P(SiftRsOwned, arg0)->ptr = NULL), 0)
					  : U(sift_rs_own(P(MemoryContextData, arg0), arg1, (void (*)(void *))(uintptr_t)arg2))));
	); }

SiftStatus sift_ile_reset(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((arg0 == 2   ? (MemoryContextReset(P(MemoryContextData, arg1)), 0)
				   : arg0 == 3 ? (MemoryContextDelete(P(MemoryContextData, arg1)), 0)
				   : arg0 == 0 ? U(sift_mem_allocset_create(P(MemoryContextData, arg1),
															arg2 == 0	? "sift agg sip"
															: arg2 == 1 ? "sift agg sip par"
															: arg2 == 2 ? "sift agg text"
																		: "sift agg text recheck"))
							   : U(AllocSetContextCreateInternal(CurrentMemoryContext,
																 arg1 == 0 ? "sift periodic calendar"
																		   : "sift agg sip rescan",
																 ALLOCSET_SMALL_SIZES))));
	); }

SiftStatus sift_ile_hooks(uint64 arg0, PlannerInfo *arg1, uint64 arg2, RelOptInfo *arg3, uint64 arg4, void *arg5, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] = ((
			arg0 == 0
				? (sift_agg_topn_upper_paths(arg1, (UpperRelationKind)arg2, arg3, P(RelOptInfo, arg4), arg5),
				   sift_agg_window_upper_paths(arg1, (UpperRelationKind)arg2, arg3, P(RelOptInfo, arg4),
											   arg5),
				   sift_agg_first_upper_paths(arg1, (UpperRelationKind)arg2, arg3, P(RelOptInfo, arg4), arg5),
				   sift_agg_stream_upper_paths(arg1, (UpperRelationKind)arg2, arg3, P(RelOptInfo, arg4),
											   arg5),
				   0)
				: ((arg0 == 1 ? sift_agg_two_upper_paths(arg1, (UpperRelationKind)arg2, arg3,
														 P(RelOptInfo, arg4), arg5)
							  : sift_agg_batch_agg_paths(arg1, P(RelOptInfo, arg2), arg3,
														 P(GroupPathExtraData, arg4))),
				   0)));
	); }

SiftStatus sift_ile_store_stats(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftStoreStats st = {0};
		out[0] =
			(arg0 == 7	 ? (P(const SiftStoreOps, arg1)
								->par->source_plan(P(EState, arg2), P(const SiftAggInput, arg3),
												   P(SiftParPlan, arg4)),
							0)
			 : arg0 == 0 ? P(const SiftStoreOps, arg1)
							   ->leaf_holds((Oid)arg2, arg3 != 0, (int)arg4, (SiftAggClass)arg5)
			 : arg0 == 1
				 ? P(const SiftOrderOps, arg1)->sorted_by((Oid)arg2, arg3 != 0, P(const int, arg4), (int)arg5)
			 : arg0 == 2 ? (P(const SiftStoreOps, arg1)->card_view != NULL
								? U(P(const SiftStoreOps, arg1)->card_view((Oid)arg2, arg3 != 0))
								: 0)
			 : arg0 == 3 ? (uint64)(int64)(P(const SiftStoreOps, arg1)->card_leaf != NULL
											   ? P(const SiftStoreOps, arg1)->card_leaf((Oid)arg2, (int)arg3)
											   : -1)
			 : arg0 == 4 ? F64U(P(const SiftStoreOps, arg1)->stats((Oid)arg2, arg3 != 0, &st)
									? (arg4 != 0 ? st.addr_frac : st.row_frac)
									: 0.0)
			 : arg0 == 5 ? U(sift_store_ops_require((Oid)arg1, arg2 != 0)
								 ->open(P(EState, arg3), P(const SiftAggInput, arg4),
										P(const SiftAggVexpr, arg5), arg6 != 0))
						 : (P(const SiftStoreOps, arg1)->par != NULL &&
							P(const SiftStoreOps, arg1)->par->source_plan != NULL));
	); }

SiftStatus sift_ile_card(const SiftCardStatsView *arg0, uint64 arg1, uint64 *out) {
	const SiftColCardStats *cs = sift_card_col(arg0, (uint32)arg1);
	out[0] =
		((cs != NULL ? p5(out, 1, cs->total_rows, cs->null_rows, (uint64)cs->min_i64, (uint64)cs->max_i64)
					 : 0));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_unpack(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] =
			((arg0 == 1	  ? (sift_agg_derive_unpack(P(SiftAggSpec, arg1), P(const List, arg2), (int)arg3), 0)
			  : arg0 == 3 ? (sift_agg_part_prune_unpack(P(List, arg1), P(SiftAggSpec, arg2)), 0)
			  : arg0 == 8 ? (sift_agg_bind_params(P(SiftAggSpec, arg1), P(ParamListInfoData, arg2)), 0)
			  : arg0 == 0 ? U(sift_agg_derive_pack(P(List, arg1), P(const SiftAggSpec, arg2)))
			  : arg0 == 2 ? U(sift_agg_part_prune_pack(P(const SiftAggSpec, arg1)))
			  : arg0 == 4 ? U(sift_agg_marker_pack(P(const SiftAggMarker, arg1)))
			  : arg0 == 5 ? U(sift_agg_marker_unpack(P(const List, arg1)))
			  : arg0 == 6 ? U(sift_agg_scope_route_pack(P(const SiftAggScopeRoute, arg1)))
			  : arg0 == 7 ? U(sift_agg_scope_route_unpack(P(const List, arg1)))
						  : P(const ParamListInfoData, arg1)->numParams));
	); }

SiftStatus sift_ile_bind(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, SiftAggVexpr *arg6, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] =
			((arg0 == 3	  ? (sift_agg_input_bind(P(SiftAggInput, arg1), P(EState, arg2)), 0)
			  : arg0 == 0 ? (uint64)(int64)sift_agg_input_add_var(P(SiftAggInput, arg1), P(const Var, arg2))
			  : arg0 == 1 ? (uint64)(int64)sift_agg_input_add_text(P(SiftAggInput, arg1), P(const Var, arg2))
			  : arg0 == 2 ? (uint64)(int64)sift_agg_input_add_value(P(SiftAggInput, arg1), P(const Var, arg2))
			  : arg0 == 4 ? sift_agg_vexpr_quals(P(MemoryContextData, arg1), P(const List, arg2), (Index)arg3,
												 P(ParamListInfoData, arg4), P(SiftAggInput, arg5), arg6)
						  : (uint64)sift_agg_vec_datum(P(const SiftVec, arg1), (uint16)arg2, (Oid)arg3,
													   (int16)arg4, P(bool, arg5))));
	); }

SiftStatus
sift_ile_close(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		out[0] = ((arg0 == 1   ? (table_close(P(RelationData, arg1), (LOCKMODE)arg2), 0)
				   : arg0 == 3 ? (index_close(P(RelationData, arg1), (LOCKMODE)arg2), 0)
				   : arg0 == 6 ? ile_stmt(0, P(RelationData, arg1))
				   : arg0 == 0 ? U(table_open((Oid)arg1, (LOCKMODE)arg2))
				   : arg0 == 2 ? U(index_open((Oid)arg1, (LOCKMODE)arg2))
				   : arg0 == 4 ? p3(out, RelationGetRelid(P(RelationData, arg1)),
									(uint64)RelationGetNumberOfAttributes(P(RelationData, arg1)),
									U(RelationGetDescr(P(RelationData, arg1))))
							   : p3(out, TupleDescAttr(P(TupleDescData, arg1), (int)arg2 - 1)->atttypid,
									TupleDescAttr(P(TupleDescData, arg1), (int)arg2 - 1)->attisdropped,
									TupleDescAttr(P(TupleDescData, arg1), (int)arg2 - 1)->attnotnull)));
	); }

SiftStatus sift_ile_custom_state(uint64 arg0, uint64 arg1, void *arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		CustomScanState *css = P(CustomScanState, arg0);
		const CustomScan *cs = arg1 == 2   ? P(const CustomScan, arg0)
							   : arg1 == 0 ? (const CustomScan *)css->ss.ps.plan
										   : NULL;
		out[0] =
			((arg1 == 0	  ? p8(out, U(((SiftRsScanState *)css)->rs), U(cs), U(css->ss.ss_currentRelation),
							   U(css->ss.ps.state), U(css->ss.ss_ScanTupleSlot), U(css->ss.ps.ps_ExprContext),
							   U(cs->custom_private), cs->scan.plan.parallel_aware)
			  : arg1 == 1 ? ((((SiftRsScanState *)css)->rs = arg2), 0)
			  : arg1 == 2 ? p3(out, U(cs->scan.plan.targetlist), U(cs->scan.plan.qual), cs->scan.scanrelid)
			  : arg1 == 3 ? p3(out, U(P(EState, arg0)->es_query_cxt), U(P(EState, arg0)->es_snapshot),
							   U(P(EState, arg0)->es_param_list_info))
			  : arg1 == 4 ? U(P(ExprContext, arg0)->ecxt_per_tuple_memory)
			  : arg1 == 5 ? U(ExecInitQual(P(List, arg0), NULL))
						  : (sift_cscan_rescan(css), 0)));
	); }

SiftStatus
sift_ile_slot(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, const bool *arg4, uint64 arg5, uint64 *out,
			  SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		{
			bool nl = false;
			uint64 rv = 0;
			if (arg0 == 7) {
				TupleTableSlot *sl = P(TupleTableSlot, arg1);
				ExecClearTuple(sl);
				memset(sl->tts_isnull, true, sl->tts_tupleDescriptor->natts * sizeof(bool));
				for (int i = 0; i < (int)arg5; i++)
					sl->tts_values[P(const AttrNumber, arg2)[i] -
								   1] = P(const Datum, arg3)[i],
								   sl->tts_isnull[P(const AttrNumber, arg2)[i] - 1] = arg4[i];
				{
					out[0] = (U(ExecStoreVirtualTuple(sl)));
					goto done;
				}
			}
			{
				out[0] =
					(arg0 == 4 ? ((rv = (uint64)slot_getattr(P(TupleTableSlot, arg1), (AttrNumber)arg2, &nl)),
								  p2(out, rv, nl))
					 : arg0 == 0
						 ? U(sift_table_beginscan(P(RelationData, arg1), P(SnapshotData, arg2), 0, NULL))
					 : arg0 == 1 ? U(table_slot_create(P(RelationData, arg1), NULL))
					 : arg0 == 2 ? table_scan_getnextslot(P(TableScanDescData, arg1), ForwardScanDirection,
														  P(TupleTableSlot, arg2))
					 : arg0 == 3 ? ((P(ExprContext, arg1)->ecxt_scantuple = P(TupleTableSlot, arg2)),
									arg3 == 0 || ExecQual(P(ExprState, arg3), P(ExprContext, arg1)))
					 : arg0 == 5 ? (ile_stmt(3, P(ExprContext, arg1)), ile_stmt(4, NULL))
								 : (ExecDropSingleTupleTableSlot(P(TupleTableSlot, arg1)),
									table_endscan(P(TableScanDescData, arg2)), 0));
				goto done;
			}
		}
	done:
		(void)0;
	); }

SiftStatus sift_ile_explain(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		out[0] =
			(arg0 == 6
				 ? (arg2 == 0	? (sift_agg_explain_index(P(ExplainState, arg1), (Oid)arg3, arg4 != 0), 0)
					: arg2 == 1 ? (ExplainPropertyList("Lookup Joins", list_make1(get_rel_name((Oid)arg3)),
													   P(ExplainState, arg1)),
								   0)
					: arg2 == 2
						? (ExplainPropertyInteger("Join Key Filters", NULL, 1, P(ExplainState, arg1)), 0)
					: arg2 == 3 ? (ExplainPropertyUInteger("Rows Reread From Heap", NULL, arg3,
														   P(ExplainState, arg1)),
								   0)
					: arg2 == 4
						? (sift_agg_explain_count(P(ExplainState, arg1), P(const char, arg3), (int64)arg4), 0)
						: P(ExplainState, arg1)->analyze)
			 : arg0 == 0
				 ? U(sift_agg_source_open((Oid)arg1, arg2 != 0, (LOCKMODE)arg3, P(SiftAggInput, arg4)))
			 : arg0 == 1 ? (sift_agg_source_enter(P(RelationData, arg1), arg2 != 0, P(SnapshotData, arg3)), 0)
			 : arg0 == 2 ? (sift_agg_source_close(P(RelationData, arg1), arg2 != 0, (LOCKMODE)arg3), 0)
			 : arg0 == 3 ? sift_sip_budget_bytes()
			 : arg0 == 4
				 ? sift_sip_is_empty(P(const SiftSipFilter, arg1))
				 : p2(out, P(const SiftSipFilter, arg1)->n_blocks, P(const SiftSipFilter, arg1)->key_type));
	); }

SiftStatus
sift_ile_rank(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		{
			ItemPointerData tid;
			float4 sc = 0;
			if (arg0 == 2) {
				List *qs = P(List, arg2);
				SiftQuery **q = palloc(Max(list_length(qs), 1) * sizeof(SiftQuery *));
				int n = 0;
				foreach_node (Const, c, qs)
				{
					if (c->constisnull) {
						out[0] = (0);
						goto done;
					}
					q[n++] =
						sift_state_query(P(SiftIndexState, arg1), VARDATA_ANY(DatumGetTextPP(c->constvalue)),
										 VARSIZE_ANY_EXHDR(DatumGetTextPP(c->constvalue)));
				}
				{
					out[0] = (U(sift_plan_bind(P(SiftIndexState, arg1), q, n, (int)arg3)));
					goto done;
				}
			}
			{
				out[0] =
					(arg0 == 11 ? (sift_rank_next(P(SiftRanker, arg1), &tid, &sc)
									   ? ((*P(SiftKey, arg2) = sift_f2_tid(&tid)), (*P(float4, arg3) = sc), 1)
									   : 0)
					 : arg0 == 0 ? U(sift_state_open(P(RelationData, arg1), P(MemoryContextData, arg2)))
					 : arg0 == 1 ? sift_agg_spec_reads_score(P(const SiftAggSpec, arg1))
					 : arg0 == 3 ? sift_plan_recheck_needed(P(const SiftPlan, arg1))
					 : arg0 == 4 ? U(sift_rank_begin(P(SiftPlan, arg1), 0, (SiftVerifyFn)(uintptr_t)arg2,
													 P(void, arg3)))
					 : arg0 == 5 ? U(sift_iter_begin(P(SiftPlan, arg1)))
					 : arg0 == 6 ? sift_iter_next(P(SiftMatchIter, arg1), P(SiftPageMatch, arg2))
					 : arg0 == 7
						 ? U(sift_hybrid_begin(P(MemoryContextData, arg1), SIFT_HYB_BM25_TO_COL,
											   &agg_text_store, (Size)work_mem * 1024 / 2, NULL, NULL))
					 : arg0 == 8
						 ? sift_hybrid_b_chunk(P(SiftHybridRun, arg1), (SiftHybridHitFn)(uintptr_t)arg2,
											   P(void, arg3), arg4 != 0)
					 : arg0 == 9
						 ? U(P(SiftHybridRun, arg1)->br)
						 : sift_match_page_next(P(SiftPageMatch, arg1), P(int, arg2), P(SiftKey, arg3)));
				goto done;
			}
		}
	done:
		(void)0;
	); }

SiftStatus
sift_ile_visibility(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6,
					uint64 arg7, uint64 arg8, SiftPlan *arg9, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		{
			if (arg0 == 4) {
				out[0] =
					(arg1 == 0 ? (sift_agg_input_init_table(P(SiftAggInput, arg2), P(RelationData, arg3)), 0)
					 : arg1 == 1 ? (sift_agg_input_init_info(P(SiftAggInput, arg2), P(IndexOptInfo, arg3)), 0)
					 : arg1 == 2 ? (sift_agg_input_init_rel(P(SiftAggInput, arg2), P(RelationData, arg3)), 0)
					 : arg1 == 3 ? (ile_stmt(1, P(RelationData, arg2)), ile_stmt(2, NULL))
					 : arg1 == 4 ? (sift_quarantine_net(P(RelationData, arg2),
														sift_meta_peek_format(P(RelationData, arg2)).flags),
									ile_stmt(0, P(RelationData, arg2)))
					 : arg1 == 5 ? IsolationIsSerializable()
					 : arg1 == 6 ? (PredicateLockRelation(P(RelationData, arg2), P(SnapshotData, arg3)), 0)
					 : arg1 == 7 ? (sift_pg_propagate_params(P(PlanState, arg2), P(Bitmapset, arg3)), 0)
								 : (ExecReScan(P(PlanState, arg2)), 0));
				goto done;
			}
			if (arg0 == 0) {
				SiftVis *vis = palloc0(sizeof(SiftVis));
				{
					out[0] =
						(sift_vis_begin(vis, P(RelationData, arg1), P(SnapshotData, arg3),
										P(RelationData, arg2),
										sift_plan_dir_version(P(const SiftPlan, arg4))),
						 p4(out, U(vis), U(BuildIndexInfo(P(RelationData, arg2))), U(CreateExecutorState()),
							U(table_slot_create(P(RelationData, arg1), NULL))));
					goto done;
				}
			}
			if (arg0 == 1 || arg0 == 2) {
				ItemPointerData tid;
				text *doc = NULL;
				bool ok;
				if (arg0 == 1)
					ItemPointerSet(&tid, (BlockNumber)arg7, (OffsetNumber)arg8);
				ok = sift_vis_fetch(P(SiftVis, arg1), arg0 == 1 ? &tid : P(ItemPointerData, arg6),
									P(TupleTableSlot, (arg0 == 1 ? arg5 : arg4)));
				if (ok)
					doc = sift_bm25_slot_doc(
						P(RelationData, arg2), P(RelationData, arg3), P(IndexInfo, (arg0 == 1 ? arg4 : arg7)),
						P(TupleTableSlot, (arg0 == 1 ? arg5 : arg4)), P(EState, (arg0 == 1 ? arg6 : arg5)));
				ResetPerTupleExprContext(P(EState, (arg0 == 1 ? arg6 : arg5)));
				{
					out[0] = (arg0 == 1 ? (doc != NULL && sift_plan_recheck(arg9, doc))
										: p2(out, ok && doc != NULL, U(doc)));
					goto done;
				}
			}
			{
				out[0] = ((arg1 ? (sift_rank_end(P(SiftRanker, arg1)), 0) : 0),
						  (arg2 ? (sift_iter_end(P(SiftMatchIter, arg2)), 0) : 0),
						  (arg3 ? (ExecDropSingleTupleTableSlot(P(TupleTableSlot, arg3)),
								   FreeExecutorState(P(EState, arg4)), sift_vis_end(P(SiftVis, arg5)), 0)
								: 0),
						  (arg6 ? (sift_hybrid_end(P(SiftHybridRun, arg6)), 0) : 0),
						  (arg7 ? (sift_state_close(P(SiftIndexState, arg7)), 0) : 0), 0);
				goto done;
			}
		}
	done:
		(void)0;
	); }
