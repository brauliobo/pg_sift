/*
 * col/f2/agg/unnest/par.h - the aggregate scan of a LATERAL unnest (col/f2/agg/unnest/run.h) on the compute threads of the backend (core/par/pool.h).
 *
 * The leader reads the batches of the index and says which rows of each take part (the serial run's source below), and feeds them to a ring of slots that the threads expand and fold into
 * agg/par/group.h (agg/par/unnest.h). A slot a thread cannot fold exactly is folded by the leader, the same way the serial run does. When the groups are more than the threads fold (the table of a
 * thread outgrows SIFT_PAR_GROUP_LOW, a stream or an arena fills), what the threads folded is dropped and the serial run reads the batches again that they had: the answer is the serial run's.
 */
#ifndef SIFT_COL_F2_AGG_UNNEST_PAR_H
#define SIFT_COL_F2_AGG_UNNEST_PAR_H

#include "postgres.h"

#include "agg/par/unnest.h"
#include "col/f2/sink/ext.h"

struct UnRun;
struct UnDictSnap;

typedef struct UnParSlotKexpr
{
	bool		active;
	void	   *data;
	uint64	   *valid;
	size_t		width;
	SiftVecType type;
	Oid			restype;
	int16		typlen;
	bool		typbyval;
} UnParSlotKexpr;

/* One batch of rows with their arrays, immutable from the leader's feed until the release of its slot */
typedef struct UnParSlot
{
	SiftUnSlot	base;
	struct UnDictSnap *ed_snap[SIFT_UN_ELEMS_MAX];
	bool		serial_only;
	bool		has_dict;
	uint32		dict_n;
	uint32	   *dict_codes;		/* [SIFT_UN_CHUNK_ELEMS] */
	uint32		dict_dim_mask;	/* bit d set: dim_row[d]/dim_multi[d] populated */
	uint32	   *dim_row[SIFT_STAR_MAX_DIMS];	/* [dict_n + 1] */
	uint8	   *dim_multi[SIFT_STAR_MAX_DIMS];	/* [dict_n + 1] */
	uint32		dict_cap;
	int			ndrv;
	void	   *drv_data[SIFT_AGG_MAX_DERIVE];
	uint64	   *drv_valid[SIFT_AGG_MAX_DERIVE];
	size_t		drv_width[SIFT_AGG_MAX_DERIVE];
	SiftVecType drv_type[SIFT_AGG_MAX_DERIVE];
	UnParSlotKexpr kexpr[SIFT_STAR_MAX_DIMS];
} UnParSlot;

typedef struct SiftAggUnnestSrc
{
	/* The next batch of the index with at least one row to expand, its columns as the statement reads them (*cols[i]: column i, valid until the next call) and the rows of it that take
	 * part (the rows the index cannot hold are folded by next, from the heap); false after the last */
	bool		(*next) (void *arg, const SiftF2ExtBatch **b, const SiftVec **cols, uint64 *mask);
	/* The scan of the index starts over; next gives the batches again, and not their rows of the heap */
	void		(*redo) (void *arg);
	/* The elements of the batch that pass the quals of the element, bit i for element i of its layout; NULL: all of them. Valid until the next call of next */
	const uint64 *(*elem_keep) (void *arg, const SiftF2ExtBatch *b);
	/* Fold one filled slot on the leader (fallback or redo when generalized unnest runs) */
	void		(*fold_slot) (void *arg, const UnParSlot *sl);
	SiftUnPairs *pairs;			/* the pairs into the pipe of the statement */
	const SiftAggPipe *pipe;		/* the pipe of the statement: its fact slots are ncols batch columns, then nel element columns */
	int			ncols;
	int			nel;
	uint32		eused;			/* the columns of the element the statement reads, one bit each */
	bool		left;
	struct UnRun *run;			/* owner UnRun for generalized parallel shape, dict_map slot fill, and dim access */
	void	   *arg;
} SiftAggUnnestSrc;

/* false: the statement is not one the threads take (nothing was read). true: every row is in the groups of g */
extern bool sift_agg_unnest_par(const SiftAggSpec *spec, SiftAggGroup *g, Relation index, const SiftAggUnnestSrc *src);

#endif							/* SIFT_COL_F2_AGG_UNNEST_PAR_H */
