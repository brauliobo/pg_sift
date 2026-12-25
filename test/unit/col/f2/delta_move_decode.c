/*
 * test/unit/col/f2/delta_move_decode.c - first-patch row-move decoding (core/f2/col_delta/batch_enc.c:sift_col_delta_decode_move)
 * across single records, staged raw bytes (NULL iterator), full batches, header-only batches (NULL record), non-move records,
 * and forward vs reverse slot-move reduction under repeated moves and reused destination TIDs.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

bool		sift_test_col_delta = true;

#include "core/f2/col_delta/col_delta.h"
#include "core/f2/col_delta/batch_enc.h"

static uint64
mk_tid(BlockNumber blk, OffsetNumber off)
{
	return ((uint64) blk << 16) | off;
}

static uint32
encode_move(uint8 *buf, uint64 part_gen, uint32 gran, uint16 ord, uint64 old_tid,
			uint64 new_tid, bool with_leaf, TransactionId xmin)
{
	SiftColDeltaTarget t = {.part_gen = part_gen,.granule_id = gran,.row_ordinal = ord,.tid = old_tid};
	SiftColDeltaCol cols[2] = {0};
	int			ncols = 1;

	cols[0] = (SiftColDeltaCol) {.attnum = SIFT_CD_ATT_TID_REMAP,.kind = SIFT_CELL_INT,.cell = {.i = (int64) new_tid}};
	if (with_leaf)
	{
		cols[1] = (SiftColDeltaCol) {.attnum = 2,.kind = SIFT_CELL_INT,.cell = {.i = (int64) (ord * 10 + 1)}};
		ncols = 2;
	}
	return sift_col_delta_encode(buf, SIFT_COL_DELTA_MAX_REC_BYTES, &t, xmin, 0,
								 SIFT_CDENT_FLAG_LEAF_ADDR, cols, ncols);
}

static uint32
encode_nonmove(uint8 *buf, uint64 part_gen, uint32 gran, uint16 ord, uint64 tid,
			   uint8 flags, TransactionId xmin)
{
	SiftColDeltaTarget t = {.part_gen = part_gen,.granule_id = gran,.row_ordinal = ord,.tid = tid};
	SiftColDeltaCol col = {.attnum = 1,.kind = SIFT_CELL_INT,.cell = {.i = 42}};

	return sift_col_delta_encode(buf, SIFT_COL_DELTA_MAX_REC_BYTES, &t, xmin, 0, flags, &col, 1);
}

static void
test_single_and_nonmoves(void)
{
	uint8		buf[SIFT_COL_DELTA_MAX_REC_BYTES];
	SiftColDeltaEntryHdr h;
	SiftColDeltaMove mv = {0};
	uint32		len;

	/* Staged raw bytes (it == NULL): TID-only and TID + leaf patch */
	for (int with_leaf = 0; with_leaf <= 1; with_leaf++)
	{
		uint64		dst = mk_tid(12 + with_leaf, 7);

		len = encode_move(buf, 5, 3, 19 + with_leaf, mk_tid(1, 4), dst, with_leaf != 0, 100);
		SIFT_CHECKF(len > 0, "encode_move(with_leaf=%d) failed", with_leaf);
		memcpy(&h, buf, sizeof(h));
		SIFT_CHECKF(sift_col_delta_decode_move(NULL, buf, &h, &mv),
					"staged single move(with_leaf=%d) should decode", with_leaf);
		SIFT_CHECKF(mv.part_gen == 5 && mv.granule_id == 3 && mv.row_ordinal == 19 + with_leaf && mv.new_tid == dst,
					"staged single move(with_leaf=%d) fields mismatch", with_leaf);
	}

	/* Table delta (no LEAF_ADDR) is not a move */
	len = encode_nonmove(buf, 5, 3, 21, mk_tid(2, 1), 0, 100);
	SIFT_CHECKF(len > 0, "encode_nonmove(table) failed");
	memcpy(&h, buf, sizeof(h));
	SIFT_CHECKF(!sift_col_delta_decode_move(NULL, buf, &h, &mv), "table delta must not decode as move");

	/* LEAF_ADDR without SIFT_CD_ATT_TID_REMAP as first column is not a move */
	len = encode_nonmove(buf, 5, 3, 22, mk_tid(2, 2), SIFT_CDENT_FLAG_LEAF_ADDR, 100);
	SIFT_CHECKF(len > 0, "encode_nonmove(leaf) failed");
	memcpy(&h, buf, sizeof(h));
	SIFT_CHECKF(!sift_col_delta_decode_move(NULL, buf, &h, &mv), "leaf delta without TID_REMAP must not decode as move");

	/* Zero columns and NULL/NULL inputs */
	h.ncols = 0;
	SIFT_CHECKF(!sift_col_delta_decode_move(NULL, buf, &h, &mv), "ncols == 0 must not decode as move");
	h.ncols = 1;
	SIFT_CHECKF(!sift_col_delta_decode_move(NULL, NULL, &h, &mv), "NULL it and NULL rec must not decode as move");
}

static void
test_full_vs_hdrs_only_batches(void)
{
	SiftColDeltaRun *run = malloc(sizeof(*run));
	SiftColDeltaRecs *it_full = malloc(sizeof(*it_full));
	SiftColDeltaRecs *it_hdrs = malloc(sizeof(*it_hdrs));
	uint8	   *stream = malloc(16 * 1024);
	uint32		stream_len = 0;
	uint8		rec_buf[SIFT_COL_DELTA_MAX_REC_BYTES];
	uint32		batch_count = 0;
	const int	n_moves_batch = 6;
	const int	n_nonmoves_batch = 4;

	sift_col_delta_run_init(run);

	/* 1) Run of 6 move records -> emitted as a SIFT_CDENT_FLAG_BATCH record */
	for (int i = 0; i < n_moves_batch; i++)
	{
		uint32		n = encode_move(rec_buf, 9, 2, (uint16) (10 + i * 3),
									mk_tid(4, (OffsetNumber) (1 + i)),
									mk_tid(20 + i, (OffsetNumber) (5 + i)), true, 200);

		SIFT_CHECKF(n > 0, "batch move encode %d failed", i);
		stream_len += sift_col_delta_run_feed(run, rec_buf, stream + stream_len);
	}
	/* 2) Run of 4 non-move table records -> flushes move batch, emits non-move batch */
	for (int i = 0; i < n_nonmoves_batch; i++)
	{
		uint32		n = encode_nonmove(rec_buf, 9, 2, (uint16) (50 + i),
									   mk_tid(6, (OffsetNumber) (1 + i)), 0, 200);

		SIFT_CHECKF(n > 0, "batch nonmove encode %d failed", i);
		stream_len += sift_col_delta_run_feed(run, rec_buf, stream + stream_len);
	}
	/* 3) Single move record with a different xmin so it stays a single record */
	{
		uint32		n = encode_move(rec_buf, 9, 2, 99, mk_tid(7, 1), mk_tid(33, 9), false, 201);

		SIFT_CHECKF(n > 0, "trailing single move encode failed");
		stream_len += sift_col_delta_run_feed(run, rec_buf, stream + stream_len);
	}
	stream_len += sift_col_delta_run_feed(run, NULL, stream + stream_len);

	/* Verify the stream really contains compressed batch records */
	for (uint32 off = 0; off < stream_len;)
	{
		SiftColDeltaEntryHdr h;

		memcpy(&h, stream + off, sizeof(h));
		if ((h.flags & SIFT_CDENT_FLAG_BATCH) != 0)
		{
			const char *why = sift_col_delta_batch_check(stream + off, stream_len - off, NULL);

			SIFT_CHECKF(why == NULL, "batch check failed: %s", why ? why : "");
			SIFT_CHECKF(sift_col_delta_rec_rows(stream + off) > 1, "batch should hold >1 rows");
			batch_count++;
		}
		off += h.rec_bytes;
	}
	SIFT_CHECKF(batch_count == 2, "expected 2 batch records, got %u", batch_count);

	/* Iterate simultaneously with init (full) and init_hdrs (header-only) */
	sift_col_delta_recs_init(it_full, stream, stream + stream_len);
	sift_col_delta_recs_init_hdrs(it_hdrs, stream, stream + stream_len);

	int			seen_rows = 0,
				seen_moves = 0,
				seen_null_rec = 0;

	for (;;)
	{
		const uint8 *rec_f = NULL,
				   *rec_h = NULL;
		SiftColDeltaEntryHdr hf,
					hh;
		bool		ok_f = sift_col_delta_recs_next(it_full, &rec_f, &hf);
		bool		ok_h = sift_col_delta_recs_next(it_hdrs, &rec_h, &hh);

		SIFT_CHECKF(ok_f == ok_h, "full and hdrs_only iterators disagreed at row %d", seen_rows);
		if (!ok_f)
			break;
		SIFT_CHECKF(rec_f != NULL, "full iterator must return non-NULL rec");
		if (rec_h == NULL)
			seen_null_rec++;

		SiftColDeltaMove mf = {0},
					mh = {0};
		bool		is_f = sift_col_delta_decode_move(it_full, rec_f, &hf, &mf);
		bool		is_h = sift_col_delta_decode_move(it_hdrs, rec_h, &hh, &mh);

		SIFT_CHECKF(is_f == is_h, "move presence mismatch at row %d", seen_rows);
		if (is_f)
		{
			SIFT_CHECKF(mf.part_gen == mh.part_gen && mf.granule_id == mh.granule_id &&
						mf.row_ordinal == mh.row_ordinal && mf.new_tid == mh.new_tid,
						"full vs hdrs_only decoded move mismatch at row %d", seen_rows);
			if (seen_moves < n_moves_batch)
			{
				uint64		want_tid = mk_tid(20 + seen_moves, (OffsetNumber) (5 + seen_moves));

				SIFT_CHECKF(mf.part_gen == 9 && mf.granule_id == 2 &&
							mf.row_ordinal == (uint16) (10 + seen_moves * 3) && mf.new_tid == want_tid,
							"batch move %d mismatch", seen_moves);
			}
			else
			{
				SIFT_CHECKF(mf.part_gen == 9 && mf.granule_id == 2 &&
							mf.row_ordinal == 99 && mf.new_tid == mk_tid(33, 9),
							"trailing single move mismatch");
			}
			seen_moves++;
		}
		seen_rows++;
	}
	SIFT_CHECKF(seen_rows == n_moves_batch + n_nonmoves_batch + 1, "expected 11 rows, got %d", seen_rows);
	SIFT_CHECKF(seen_moves == n_moves_batch + 1, "expected 7 moves, got %d", seen_moves);
	SIFT_CHECKF(seen_null_rec == n_moves_batch + n_nonmoves_batch, "expected 10 header-only batch rows, got %d", seen_null_rec);

	free(stream);
	free(it_hdrs);
	free(it_full);
	free(run);
}

typedef struct SlotEntry
{
	uint64		part_gen;
	uint32		granule_id;
	uint16		row_ordinal;
	uint64		new_tid;
	uint64		seq;
} SlotEntry;

static void
reduce_put(SlotEntry *slots, int *nslots, const SiftColDeltaMove *mv, uint64 seq)
{
	for (int i = 0; i < *nslots; i++)
	{
		if (slots[i].part_gen == mv->part_gen &&
			slots[i].granule_id == mv->granule_id &&
			slots[i].row_ordinal == mv->row_ordinal)
		{
			if (slots[i].seq < seq)
			{
				slots[i].new_tid = mv->new_tid;
				slots[i].seq = seq;
			}
			return;
		}
	}
	slots[(*nslots)++] = (SlotEntry) {
		.part_gen = mv->part_gen,
		.granule_id = mv->granule_id,
		.row_ordinal = mv->row_ordinal,
		.new_tid = mv->new_tid,
		.seq = seq,
	};
}

static const SlotEntry *
find_by_slot(const SlotEntry *slots, int nslots, uint64 gen, uint32 gran, uint16 ord)
{
	for (int i = 0; i < nslots; i++)
		if (slots[i].part_gen == gen && slots[i].granule_id == gran && slots[i].row_ordinal == ord)
			return &slots[i];
	return NULL;
}

static const SlotEntry *
find_by_new_tid(const SlotEntry *slots, int nslots, uint64 tid)
{
	const SlotEntry *best = NULL;

	for (int i = 0; i < nslots; i++)
		if (slots[i].new_tid == tid && (best == NULL || best->seq < slots[i].seq))
			best = &slots[i];
	return best;
}

static void
test_repeated_moves_and_reused_tids(void)
{
	const uint64 tid_a = mk_tid(0, 10);
	const uint64 tid_b = mk_tid(1, 1);
	const uint64 tid_c = mk_tid(1, 2);
	const uint64 tid_d = mk_tid(0, 11);
	const uint64 tid_e = mk_tid(0, 12);
	const uint64 tid_f = mk_tid(1, 3);

	/*
	 * Two pages of moves in chronological order (page 0 older, page 1 newer):
	 *   Page 0: S1 (A -> B), S2 (D -> A, reusing S1's old TID), S3 (E -> F)
	 *   Page 1: S1 (B -> C, second move), S2 (A -> B, reusing S1's intermediate TID)
	 */
	uint8		page[2][4096];
	uint32		plen[2] = {0, 0};

	plen[0] += encode_move(page[0] + plen[0], 7, 2, 10, tid_a, tid_b, true, 300);
	plen[0] += encode_move(page[0] + plen[0], 7, 2, 11, tid_d, tid_a, true, 301);
	plen[0] += encode_move(page[0] + plen[0], 7, 2, 12, tid_e, tid_f, false, 302);

	plen[1] += encode_move(page[1] + plen[1], 7, 2, 10, tid_b, tid_c, true, 303);
	plen[1] += encode_move(page[1] + plen[1], 7, 2, 11, tid_a, tid_b, true, 304);

	SlotEntry	fwd[8],
				rev[8];
	int			nfwd = 0,
				nrev = 0;
	SiftColDeltaRecs *it = malloc(sizeof(*it));

	/* Forward walk (oldest page -> newest page, like sift_cd_remap_build) */
	for (int p = 0; p < 2; p++)
	{
		const uint8 *rec;
		SiftColDeltaEntryHdr h;
		uint64		seq = (uint64) p << 32;

		sift_col_delta_recs_init_hdrs(it, page[p], page[p] + plen[p]);
		for (; sift_col_delta_recs_next(it, &rec, &h); seq++)
		{
			SiftColDeltaMove mv;

			if (sift_col_delta_decode_move(it, rec, &h, &mv))
				reduce_put(fwd, &nfwd, &mv, seq);
		}
	}

	/* Reverse walk (newest page -> oldest page, like validate.c:part_moves_page) */
	for (int p = 1; p >= 0; p--)
	{
		const uint8 *rec;
		SiftColDeltaEntryHdr h;
		uint64		seq = (uint64) p << 32;

		sift_col_delta_recs_init_hdrs(it, page[p], page[p] + plen[p]);
		for (; sift_col_delta_recs_next(it, &rec, &h); seq++)
		{
			SiftColDeltaMove mv;

			if (sift_col_delta_decode_move(it, rec, &h, &mv))
				reduce_put(rev, &nrev, &mv, seq);
		}
	}

	SIFT_CHECKF(nfwd == 3 && nrev == 3, "expected 3 reduced slots, got fwd=%d rev=%d", nfwd, nrev);

	const uint16 ords[3] = {10, 11, 12};
	const uint64 want[3] = {tid_c, tid_b, tid_f};

	for (int i = 0; i < 3; i++)
	{
		const SlotEntry *f = find_by_slot(fwd, nfwd, 7, 2, ords[i]);
		const SlotEntry *r = find_by_slot(rev, nrev, 7, 2, ords[i]);

		SIFT_CHECKF(f != NULL && r != NULL, "missing slot ord=%u", ords[i]);
		SIFT_CHECKF(f->new_tid == want[i] && r->new_tid == want[i],
					"slot ord=%u mismatch: fwd=%llu rev=%llu want=%llu",
					ords[i], (unsigned long long) f->new_tid,
					(unsigned long long) r->new_tid, (unsigned long long) want[i]);
	}

	/* Reused destination TIDs resolve to their latest owner, never an earlier occupant */
	SIFT_CHECKF(find_by_new_tid(fwd, nfwd, tid_c)->row_ordinal == 10, "tid_c must belong to S1");
	SIFT_CHECKF(find_by_new_tid(fwd, nfwd, tid_b)->row_ordinal == 11, "reused tid_b must belong to S2");
	SIFT_CHECKF(find_by_new_tid(fwd, nfwd, tid_a) == NULL, "vacated tid_a must have no active owner");
	SIFT_CHECKF(find_by_new_tid(rev, nrev, tid_c)->row_ordinal == 10, "reverse: tid_c must belong to S1");
	SIFT_CHECKF(find_by_new_tid(rev, nrev, tid_b)->row_ordinal == 11, "reverse: reused tid_b must belong to S2");
	SIFT_CHECKF(find_by_new_tid(rev, nrev, tid_a) == NULL, "reverse: vacated tid_a must have no active owner");

	free(it);
}

int
main(void)
{
	test_single_and_nonmoves();
	test_full_vs_hdrs_only_batches();
	test_repeated_moves_and_reused_tids();
	return sift_check_summary();
}
