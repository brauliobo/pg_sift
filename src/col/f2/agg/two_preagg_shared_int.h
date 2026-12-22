#ifndef SIFT_TWO_PREAGG_SHARED_INT_H
#define SIFT_TWO_PREAGG_SHARED_INT_H

#include "col/f2/agg/two_preagg_int.h"

typedef struct TwoSharedPayload
{
	Oid			relid;
	uint64		part_gen;
	uint16		sec_tag;
	int			cube;
	uint32		slot;
	uint64		spec_key;
	SiftPreaggGran gran;
} TwoSharedPayload;

typedef struct TwoSharedGranKey
{
	Oid			relid;
	uint64		part_gen;
	uint16		sec_tag;
	int			cube;
	uint32		slot;
	uint64		spec_key;
} TwoSharedGranKey;

typedef struct TwoSharedSelEntry
{
	TwoSharedGranKey key;
	int			nn_meas;
	bool		is_list;
	bool		use_vq_cells;
	bool		partial;
	int			nmonths;
	uint64		mapped_notnull;
	TwoSharedSel *sel;
} TwoSharedSelEntry;

typedef struct TwoSharedCompEntry
{
	Oid			relid;
	uint64		part_gen;
	int			comp_cube;
	uint32		slot;
	int			filter_dim;
	int			ndims;
	int			dim_map[SIFT_PREAGG_MAX_DIMS];
	TwoSharedComp *comp;
} TwoSharedCompEntry;

typedef struct TwoSharedDimEntry
{
	TwoSharedGranKey key;
	int			dim;
	uint8		vec_type;
	bool		is_month;
	uint8		month_unit;
	bool		month_shifted;
	int64		cal_stride;
	Oid			cal_typid;
	bool		cal_date_source;
	Interval	month_shift;
	const TwoSharedSel *ssel;
	TwoSharedDim *d;
} TwoSharedDimEntry;

typedef struct TwoSharedDistEntry
{
	Oid			relid;
	uint64		part_gen;
	int			cube;
	uint32		slot;
	uint64		spec_key;
	uint8		dim;
	uint8		bin;
	uint32		cap;
	const TwoSharedSel *ssel;
	TwoSharedDist *d;
} TwoSharedDistEntry;

typedef struct TwoSharedPartEntry
{
	Oid			relid;
	uint64		derived_gen;
	uint16		sec_tag;
	const SiftPart *part;
	SiftDerivedListPart *derived;
	const SiftPreaggPart *pp;
} TwoSharedPartEntry;

struct TwoSharedScan
{
	TwoPreaggCtx *ctxs;
	int			narms;
	int			lead_idx;
	bool	   *active;
	bool	   *missed;
	bool	   *arm_bailed;
	bool	   *arm_uncovered;
	struct TwoGranSet **served;
	SiftTwoCoverage *cov;
	bool		deferred_stream;
	bool		allow_bail_all;
	bool		bailed_all;
	uint64	  **whole_gens;
	int		   *whole_n;
	int		   *whole_cap;
	uint32	  **whole_ht;
	uint32	   *whole_hmask;
	TwoSharedPayload cache[16];
	int			ncache;
	TwoSharedSelEntry sel_cache[16];
	int			nsel_cache;
	TwoSharedCompEntry comp_cache[16];
	int			ncomp_cache;
	TwoSharedDimEntry dim_cache[32];
	int			ndim_cache;
	TwoSharedDistEntry dist_cache[32];
	int			ndist_cache;
	TwoSharedPartEntry part_cache[16];
	int			npart_cache;
	List	   *mvcc_cache;
	MemoryContext cache_cx;
	MemoryContext span_cx;
	MemoryContext part_cx;
};

extern void two_preagg_shared_reset_cache(TwoSharedScan *sh);
extern void two_preagg_shared_flush_all(void *arg);
extern bool two_preagg_shared_arm_whole_done(const TwoSharedScan *sh, int i, uint64 gen);
extern void two_preagg_shared_arm_whole_add(TwoSharedScan *sh, int i, uint64 gen);

#endif
