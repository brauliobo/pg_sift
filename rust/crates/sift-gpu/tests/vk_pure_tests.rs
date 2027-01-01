use sift_gpu::emit_ops::{EmitRename, encode_vk_op, rename_field, svec_type_to_vk};
use sift_gpu::fast_shape::{FastJobView, SC_NAGG, SC_NPRED, SC_NU, analyze_fast_shape};
use sift_gpu::job_plan::{HashSizingInput, HashSizingOut, dcol_words_for, set_chunk_desc, size_hash_plan};
use sift_gpu::vk_consts::{
    FastShape, SIFT_VK_ACT_CMP, SIFT_VK_ACT_LOAD_COL, SIFT_VK_AK_COUNT_STAR, SIFT_VK_CMP_GT, SIFT_VK_FIN_GROUPS,
    SIFT_VK_NONE8, SIFT_VK_T_I64, SIFT_VK_UNGROUPED, SiftVkAgg,
};
use sift_gpu::vk_types::{SIFT_VK_ACT_WORDS, SIFT_VK_CF_ALL_VALID};
use sift_gpu::{GpuCostInput, gpu_cost_cpu_ms, gpu_cost_gpu_ms};

#[test]
fn a_stalled_probe_is_not_a_full_table() {
    let input =
        HashSizingInput { finish: SIFT_VK_FIN_GROUPS, nkeys: 2, naggs: 6, est_groups: 100_000, ..Default::default() };
    let mut plan = HashSizingOut::default();
    assert!(size_hash_plan(&input, 0, 128 << 20, &mut plan));
    let limit = u64::from(plan.ht_maxload);
    assert!(plan.needs_serial_probe(96_590, 0));
    assert!(plan.needs_serial_probe(limit, 0));
    assert!(!plan.needs_serial_probe(limit + 1, 0));
    assert!(!plan.needs_serial_probe(96_590, 1));
}

#[test]
fn fast_shape_and_emit_ops() {
    let mut ops = [0u32; 64 * SIFT_VK_ACT_WORDS];
    let mut nops = 0u32;
    assert!(
        encode_vk_op(&mut ops, &mut nops, SIFT_VK_ACT_LOAD_COL, SIFT_VK_T_I64, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0).is_some()
    );
    assert!(
        encode_vk_op(
            &mut ops,
            &mut nops,
            SIFT_VK_ACT_CMP,
            SIFT_VK_T_I64,
            0,
            1,
            1,
            0,
            0,
            0,
            0,
            0,
            SIFT_VK_CMP_GT as i32,
            42
        )
        .is_some()
    );
    let aggs = [SiftVkAgg { kind: SIFT_VK_AK_COUNT_STAR, vreg: 0, freg: SIFT_VK_NONE8 }];
    let view = FastJobView {
        mode: SIFT_VK_UNGROUPED,
        ncols: 1,
        where_slot: 1,
        nkeys: 0,
        key_reg: &[],
        naggs: 1,
        agg: &aggs,
        dense_span: [0, 0],
        ops: &ops,
        nops: nops as usize,
    };
    let mut out = FastShape::default();
    assert!(analyze_fast_shape(&view, 32768, |_| true, &mut out));
    assert_eq!(out.sc[SC_NU], 1);
    assert_eq!(out.sc[SC_NPRED], 1);
    assert_eq!(out.sc[SC_NAGG], 1);
    assert_eq!(out.imm[0], 42);
    let rn = EmitRename { roff: 3, soff: 5, act: 2 };
    assert_eq!(rename_field(b'R', 1, &rn), 4);
    assert_eq!(rename_field(b'A', 0, &rn), 2);
    assert_eq!(svec_type_to_vk(2, 1, 2, 3, 4, 5), Some(0));
}

#[test]
fn hash_table_and_column_sizes() {
    let inp = HashSizingInput {
        finish: SIFT_VK_FIN_GROUPS,
        nkeys: 1,
        naggs: 2,
        est_groups: 5000,
        dense_span: [0, 0],
        topk: Default::default(),
    };
    let mut out = HashSizingOut::default();
    assert!(size_hash_plan(&inp, 0, 64 << 20, &mut out));
    assert!(out.ht_bytes > 0);
    let (words, vw) = dcol_words_for(8192, 4, SIFT_VK_CF_ALL_VALID);
    assert_eq!(vw, 0);
    let desc = set_chunk_desc(8192, 4, SIFT_VK_CF_ALL_VALID, 123, 0, vw);
    assert_eq!(desc[5], 8192);
    assert!(words > 0);
}

#[test]
fn a_scan_of_resident_columns_costs_less_on_the_device() {
    let input = GpuCostInput {
        rows: 10_000_000.0,
        scan_rows: 10_000_000.0,
        enc_bytes: 50_000_000.0,
        cold_share: 0.0,
        ncols: 2,
        nops: 2,
        ..GpuCostInput::default()
    };
    let (cpu_ms, gpu_ms) = (gpu_cost_cpu_ms(&input), gpu_cost_gpu_ms(&input));
    assert!(cpu_ms > gpu_ms && gpu_ms > 0.0);
}

/// The value of `#define NAME VALUE` in a shader, comments and the suffix of an unsigned number left out.
fn shader_define(source: &str, name: &str) -> Option<u32> {
    let value = source.lines().find_map(|line| {
        let mut words = line.strip_prefix("#define")?.split_whitespace();
        (words.next()? == name).then(|| words.next())?
    })?;
    value.trim_end_matches('u').parse().ok()
}

#[test]
fn shaders_and_driver_share_constants() {
    use sift_gpu::vk_consts as rust;
    const DECODE: &str = include_str!("../../../../shaders/vk/common_decode.glsl");
    const GRANULE: &str = include_str!("../../../../shaders/vk/common_gran.glsl");
    const UNGROUPED: &str = include_str!("../../../../shaders/vk/common_ungrouped.glsl");
    const KERNELS: [&str; 7] = [
        include_str!("../../../../shaders/vk/ungrouped.comp"),
        include_str!("../../../../shaders/vk/dense.comp"),
        include_str!("../../../../shaders/vk/hash.comp"),
        include_str!("../../../../shaders/vk/topn.comp"),
        include_str!("../../../../shaders/vk/fast_ungrouped.comp"),
        include_str!("../../../../shaders/vk/fast_dense.comp"),
        include_str!("../../../../shaders/vk/fast_hash.comp"),
    ];
    let shared = [
        (UNGROUPED, "MAXSG", rust::SIFT_VK_MAXSG),
        (GRANULE, "WG", rust::SIFT_VK_WG),
        (DECODE, "RES_ERR", rust::SIFT_VK_RES_ERR as u32),
        (DECODE, "RES_OVF", rust::SIFT_VK_RES_OVF as u32),
        (DECODE, "RES_HTUSED", rust::SIFT_VK_RES_HTUSED as u32),
        (DECODE, "RES_NCAND", rust::SIFT_VK_RES_NCAND as u32),
        (DECODE, "RES_NCOMP", rust::SIFT_VK_RES_NCOMP as u32),
        (DECODE, "RES_DEC_OFF", rust::SIFT_VK_RES_DEC_OFF),
        (DECODE, "RES_DEC_CAP", rust::SIFT_VK_RES_DEC_CAP),
        (DECODE, "J_GT", rust::SIFT_VK_J_GT as u32),
        (DECODE, "J_DT", rust::SIFT_VK_J_DT as u32),
        (DECODE, "J_KEYREG", rust::SIFT_VK_J_KEYREG as u32),
        (DECODE, "J_AGGKIND", rust::SIFT_VK_J_AGGKIND as u32),
        (DECODE, "J_AGGVREG", rust::SIFT_VK_J_AGGVREG as u32),
        (DECODE, "J_AGGFREG", rust::SIFT_VK_J_AGGFREG as u32),
        (DECODE, "J_HT_MASK", rust::SIFT_VK_J_HT_MASK as u32),
        (DECODE, "J_CAND_CAP", rust::SIFT_VK_J_CAND_CAP as u32),
        (DECODE, "J_FAST_IMM", rust::SIFT_VK_J_FAST_IMM as u32),
        (DECODE, "J_CNT_ROWS", rust::SIFT_VK_J_CNT_ROWS as u32),
        (DECODE, "J_HDR_WORDS", rust::SIFT_VK_J_HDR_WORDS),
    ];
    for (source, name, expected) in shared {
        assert_eq!(shader_define(source, name), Some(expected), "{name}");
    }
    let local_size = format!("layout(local_size_x = {}) in;", rust::SIFT_VK_WG);
    assert!(KERNELS.iter().all(|kernel| kernel.contains(&local_size)));
    assert_eq!(rust::SIFT_VK_SUBGROUP_MIN * rust::SIFT_VK_MAXSG, rust::SIFT_VK_WG);
}
