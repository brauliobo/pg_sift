/*
 * col/f2/cube/dayblock_int.h - internal helpers shared between dayblock.c and dayblock_sparse.c.
 */
#ifndef SIFT_COL_F2_CUBE_DAYBLOCK_INT_H
#define SIFT_COL_F2_CUBE_DAYBLOCK_INT_H

#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

#define SIFT_AGG_USECS_PER_DAY	INT64CONST(86400000000)
#define SIFT_DAYBLOCK_KEY_PACK_MAX_RAW	4096
#define DAYBLOCK_LZ4_MAX_RATIO	255

#define SP_ALL_SINGLETON		(UINT8_C(1) << 0)
#define SP_ALL_MIDNIGHT			(UINT8_C(1) << 1)
#define SP_HAS_BINS				(UINT8_C(1) << 2)
#define SP_HAS_FLOATS			(UINT8_C(1) << 3)
#define SP_MINMAX				(UINT8_C(1) << 4)
#define SP_ALL_NORMAL			(UINT8_C(1) << 5)
#define SP_KNOWN				(SP_ALL_SINGLETON | SP_ALL_MIDNIGHT | SP_HAS_BINS | SP_HAS_FLOATS | SP_MINMAX | SP_ALL_NORMAL)

extern void sift_dayblock_compress_buf(const StringInfoData *raw, char **packed_out, Size *clen_out);
extern bool sift_dayblock_raw(const char *bytes, const SiftScopeDayBlockEntry *entry, char **raw_buf);
extern bool sift_dayblock_put(SiftScopeCubeAcc *out, bool *any, SiftScopeCubeAcc *c);
extern void sift_sday_null_leaves(const SiftScopeShape *s, SiftScopeLeafAgg *leaf, uint32 from, uint64 rows);
extern void sift_sday_widen(SiftScopeDayTable *t, const SiftScopeShape *to);
extern const SiftScopeCubeAcc *sift_scube_align_leaves(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src,
													   SiftScopeCubeAcc *tmp, SiftScopeLeafAgg *wide);

extern uint8 sift_dayblock_sparse_analyze(const SiftScopeDayTable *dt, uint32 start, uint32 nentries);
extern void sift_dayblock_sparse_write_header(StringInfo out, const SiftScopeShape *sh, uint8 vf);
extern void sift_dayblock_sparse_write_day(StringInfo out, const SiftScopeDayTable *dt, uint32 idx, uint8 vf);
extern bool sift_dayblock_sparse_read_header(WireCur *c, SiftScopeShape *sh, uint8 *vf_out);
extern bool sift_dayblock_sparse_read_day(WireCur *c, const SiftScopeShape *sh, uint8 vf, int32 day_id, bool want, SiftScopeCubeAcc *cube_out);
extern bool sift_dayblock_sparse_merge_day(WireCur *c, const SiftScopeShape *sh, uint8 vf, int32 day_id, SiftScopeDayTable *dst);
extern bool sift_dayblock_sparse_key_walk(const char *bytes, const SiftScopeDayBlockEntry *entry, int32 lo_day, int32 hi_day,
										  SiftScopeCubeAcc *out, bool *any, bool per_day, SiftScopeDayTable *dst);
extern void sift_dayblock_lz4_wrap_write_alg(const StringInfoData *raw, uint8 alg_base, StringInfo out);
extern bool sift_dayblock_lz4_wrap_read_ex(const char *bytes, uint32 len, char **raw_out, uint32 *raw_len, bool *owned, bool *is_sparse);

#endif							/* SIFT_COL_F2_CUBE_DAYBLOCK_INT_H */
