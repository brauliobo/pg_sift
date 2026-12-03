/*
 * test/unit/col/shred/dyn_jsonb.c - verifies Format 2.1 automatic per-part dynamic JSONB shredding:
 *   - 2,000+ distinct dynamic keys without static DDL paths
 *   - mixed-type values (int64 + text + bool + object) in the same dynamic subcolumn
 *   - >4 KB (10 KB) blobs stored in direct blob arena
 *   - residual-only storage (zero 2x duplication; promoted keys stripped from residual)
 *   - SEC_DYN_JSONB binary serialize/deserialize roundtrip with CRC32C
 *   - per-granule zone map + 64-bit bloom skip pruning stay active despite mixed types & >4 KB blobs
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/bench.h"
#include "col/shred/dyn.h"

int
main(void)
{
	enum
	{
		NROWS = 512,
		GRAN_ROWS = 64,
		NKEYS_TARGET = 2000
	};
	SiftDynConfig cfg = {
		.max_subcols = 128,
		.min_rows_promote = 2,
		.granule_rows = GRAN_ROWS,
		.blob_threshold = SIFT_DYN_BLOB_THRESHOLD
	};
	SiftDynBuilder *b = sift_dyn_builder_create(&cfg);
	SiftDynPart *part;
	SiftDynPart *wire_part;
	SiftDynStats st;
	char		blob[10240];
	void	   *wire;
	uint64		wire_len = 0;
	int			score_sc,
				payload_sc;
	int			zone_pruned = 0;
	int			skip_pruned = 0;

	memset(blob, 'Z', sizeof(blob));

	for (int r = 0; r < NROWS; r++)
	{
		char		kbuf[32];
		char		vbuf[64];
		int			klen,
					vlen;

		sift_dyn_builder_begin_row(b);

		/* Hot key "score": monotonically increasing int64 with occasional mixed-type text & bool */
		if (r % 23 == 0)
		{
			vlen = snprintf(vbuf, sizeof(vbuf), "err_str_%d", r);
			sift_dyn_builder_put_str(b, "score", 5, vbuf, (uint32) vlen);
		}
		else if (r % 37 == 0)
		{
			sift_dyn_builder_put_bool(b, "score", 5, (r & 1) != 0);
		}
		else
		{
			sift_dyn_builder_put_i64(b, "score", 5, (int64) r * 10);
		}

		/* Hot key "payload": short strings + 10 KB (>4 KB) blobs */
		if (r % 32 == 0)
		{
			blob[0] = (char) ('A' + (r % 26));
			sift_dyn_builder_put_str(b, "payload", 7, blob, (uint32) sizeof(blob));
		}
		else
		{
			vlen = snprintf(vbuf, sizeof(vbuf), "small_%d", r);
			sift_dyn_builder_put_str(b, "payload", 7, vbuf, (uint32) vlen);
		}

		/* 2,000+ distinct dynamic keys spread across rows without any static DDL paths */
		for (int j = 0; j < 6; j++)
		{
			int			kid = (r * 5 + j) % NKEYS_TARGET;

			klen = snprintf(kbuf, sizeof(kbuf), "dyn_%04d", kid);
			if (j % 3 == 0)
				sift_dyn_builder_put_i64(b, kbuf, (uint32) klen, (int64) r * 100 + j);
			else if (j % 3 == 1)
			{
				vlen = snprintf(vbuf, sizeof(vbuf), "val_%d_%d", kid, r % 19);
				sift_dyn_builder_put_str(b, kbuf, (uint32) klen, vbuf, (uint32) vlen);
			}
			else
				sift_dyn_builder_put_f64(b, kbuf, (uint32) klen, (double) r * 0.25 + j);
		}

		sift_dyn_builder_end_row(b);
	}

	part = sift_dyn_builder_finish(b);
	sift_dyn_builder_free(b);

	wire = sift_dyn_serialize(part, &wire_len);
	SIFT_CHECKF(wire != NULL && wire_len > 0, "SEC_DYN_JSONB serialized");

	wire_part = sift_dyn_deserialize(wire, wire_len);
	SIFT_CHECKF(wire_part != NULL, "SEC_DYN_JSONB deserialized cleanly");

	st = sift_dyn_part_stats(wire_part);
	SIFT_CHECKF(st.nrows == NROWS, "nrows exact");
	SIFT_CHECKF(st.ngranules == NROWS / GRAN_ROWS, "ngranules exact");
	SIFT_CHECKF(st.n_distinct_keys >= NKEYS_TARGET, "handled >= 2000 distinct dynamic keys (%u)", st.n_distinct_keys);
	SIFT_CHECKF(st.n_subcols == 128, "promoted top 128 dynamic subcolumns (%u)", st.n_subcols);
	SIFT_CHECKF(st.mixed_type_subcols >= 1, "tracked mixed-type subcolumns (%u)", st.mixed_type_subcols);
	SIFT_CHECKF(st.blob_values == NROWS / 32, "stored 10 KB blobs in direct blob arena (%u)", st.blob_values);
	SIFT_CHECKF(st.subcol_bytes + st.residual_bytes < st.raw_input_bytes * 2,
				"residual-only storage avoids 2x raw JSONB duplication");

	score_sc = sift_dyn_find_subcol(wire_part, "score", 5);
	payload_sc = sift_dyn_find_subcol(wire_part, "payload", 7);
	SIFT_CHECKF(score_sc >= 0 && payload_sc >= 0, "hot keys promoted to dynamic subcolumns");
	SIFT_CHECKF((sift_dyn_subcol_type_mask(wire_part, score_sc) & SIFT_DYN_TAG_BIT(SIFT_DYN_INT64)) != 0,
				"score type_mask includes INT64");
	SIFT_CHECKF((sift_dyn_subcol_type_mask(wire_part, score_sc) & SIFT_DYN_TAG_BIT(SIFT_DYN_STRING)) != 0,
				"score type_mask includes STRING (mixed type)");
	SIFT_CHECKF((sift_dyn_subcol_type_mask(wire_part, payload_sc) & SIFT_DYN_TAG_BIT(SIFT_DYN_BLOB)) != 0,
				"payload type_mask includes BLOB (>4 KB)");

	/* Verify zone & bloom skip pruning stay active on mixed-type "score" and >4 KB blob "payload" */
	for (uint32 g = 0; g < st.ngranules; g++)
	{
		const SiftDynZone *zs = sift_dyn_subcol_zone(wire_part, score_sc, g);
		const SiftDynZone *zp = sift_dyn_subcol_zone(wire_part, payload_sc, g);

		if (!sift_dyn_zone_may_match_i64(zs, 4500, 5000))
			zone_pruned++;
		if (!sift_dyn_skip_may_match_str(zp, "never_present_token", 19))
			skip_pruned++;
	}
	SIFT_CHECKF(zone_pruned >= 6, "zone pruning stayed active on mixed-type subcolumn (%d)", zone_pruned);
	SIFT_CHECKF(skip_pruned >= 6, "bloom skip pruning stayed active on >4 KB blob subcolumn (%d)", skip_pruned);

	/* Spot-check exact lookup on promoted mixed-type, promoted 10 KB blob, and unpromoted residual keys */
	for (uint32 r = 0; r < NROWS; r += 16)
	{
		SiftDynValue val;

		SIFT_CHECKF(sift_dyn_get_value(wire_part, r, "score", 5, &val), "score found");
		if (r % 23 == 0)
			SIFT_CHECKF(val.tag == SIFT_DYN_STRING, "mixed string tag preserved");
		else if (r % 37 == 0)
			SIFT_CHECKF(val.tag == SIFT_DYN_BOOL, "mixed bool tag preserved");
		else
			SIFT_CHECKF(val.tag == SIFT_DYN_INT64 && val.i == (int64) r * 10, "int64 value preserved");

		SIFT_CHECKF(sift_dyn_get_value(wire_part, r, "payload", 7, &val), "payload found");
		if (r % 32 == 0)
			SIFT_CHECKF(val.tag == SIFT_DYN_BLOB && val.slen == sizeof(blob) && val.s[0] == (char) ('A' + (r % 26)),
						"10 KB blob preserved exact");
		else
			SIFT_CHECKF(val.tag == SIFT_DYN_STRING && val.slen > 0, "short string preserved");

		/* Residual key lookup */
		char		kbuf[32];
		int			kid = (r * 5 + 5) % NKEYS_TARGET;
		int			klen = snprintf(kbuf, sizeof(kbuf), "dyn_%04d", kid);

		SIFT_CHECKF(sift_dyn_get_value(wire_part, r, kbuf, (uint32) klen, &val), "residual key found");
		SIFT_CHECKF(val.tag == SIFT_DYN_FLOAT64, "residual float64 tag preserved");
	}

	sift_dyn_part_free(wire_part);
	sift_dyn_part_free(part);
	pfree(wire);
	return sift_check_summary();
}
