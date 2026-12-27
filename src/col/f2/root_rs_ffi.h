#ifndef SIFT_COL_F2_ROOT_RS_FFI_H
#define SIFT_COL_F2_ROOT_RS_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

extern uint32_t sift_f2rs_part_id_table_len(int32_t n);
extern void sift_f2rs_build_part_id_table(const uint64_t *part_ids, int32_t n, uint32_t *ht, uint32_t ht_len);
extern void sift_f2rs_match_reused_partlists(const uint64_t *src_pids, const uint64_t *src_gens, int32_t src_n,
											const uint32_t *src_ht, uint32_t src_ht_len, uint32_t src_mask,
											const uint64_t *new_pids, const uint64_t *new_gens, int32_t new_n,
											int32_t *match_out, bool *reused_out);

typedef struct F2RsNativeOrderColC
{
	int16_t		attno;
	int16_t		indkey;
	int16_t		indoption;
	uint16_t	flags;
	int32_t		cell_kind;
	uint8_t		col_type;
	uint8_t		lane;
	uint8_t		col_kind;
	uint8_t		sort_flags;
	bool		path_empty;
	uint8_t		pad[3];
} F2RsNativeOrderColC;

#endif
