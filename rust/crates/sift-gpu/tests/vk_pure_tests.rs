use sift_gpu::emit_ops::{EmitRename, encode_vk_op, rename_field, svec_type_to_vk};
use sift_gpu::fast_shape::{FastJobView, SC_NAGG, SC_NPRED, SC_NU, analyze_fast_shape};
use sift_gpu::job_plan::{
    HashSizingInput, HashSizingOut, dcol_words_for, set_chunk_desc, size_hash_plan,
};
use sift_gpu::slab_cache::{
    Ent, Slab, cache_delete_slot, cache_find_idx_raw, compute_ent_sizes, ent_grow_table, slab_for,
    slab_link, vk_key_hash,
};
use sift_gpu::vk_consts::{
    FastShape, SIFT_VK_ACT_CMP, SIFT_VK_ACT_LOAD_COL, SIFT_VK_AK_COUNT_STAR, SIFT_VK_CMP_GT,
    SIFT_VK_FIN_GROUPS, SIFT_VK_NONE8, SIFT_VK_T_I64, SIFT_VK_UNGROUPED, SiftVkAgg, VK_ENT_NONE,
};
use sift_gpu::vk_types::{SIFT_VK_ACT_WORDS, SIFT_VK_CF_ALL_VALID, SiftVkKey};

#[test]
fn fast_shape_and_emit_ops() {
    let mut ops = [0u32; 64 * SIFT_VK_ACT_WORDS];
    let mut nops = 0u32;
    assert!(
        encode_vk_op(
            &mut ops,
            &mut nops,
            SIFT_VK_ACT_LOAD_COL,
            SIFT_VK_T_I64,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0
        )
        .is_some()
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
    let aggs = [SiftVkAgg {
        kind: SIFT_VK_AK_COUNT_STAR,
        vreg: 0,
        freg: SIFT_VK_NONE8,
    }];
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
    let rn = EmitRename {
        roff: 3,
        soff: 5,
        act: 2,
    };
    assert_eq!(rename_field(b'R', 1, &rn), 4);
    assert_eq!(rename_field(b'A', 0, &rn), 2);
    assert_eq!(svec_type_to_vk(2, 1, 2, 3, 4, 5), Some(0));
}

#[test]
fn slab_cache_and_job_plan() {
    let (nent, nent_max) = compute_ent_sizes(4);
    assert!(nent >= 4096 && nent_max >= nent);
    let mut slabs = vec![Slab::default(); 4];
    let mut ent = vec![Ent::default(); 16];
    let mut used = 0u32;
    let mut evict_gen = 0u64;
    let k = SiftVkKey {
        rel: 99,
        granule_id: 7,
        ..SiftVkKey::default()
    };
    let si = slab_for(
        &mut slabs,
        &mut ent,
        4,
        -1,
        0,
        &mut used,
        &mut evict_gen,
        64,
    );
    assert_eq!(si, Some(0));
    let h = vk_key_hash(&k) as u32;
    let slot = (h as usize) & 15;
    ent[slot] = Ent {
        key: k,
        desc: [0; 8],
        hash: h,
        slab: 0,
        slab_prev: VK_ENT_NONE,
        slab_next: VK_ENT_NONE,
        used: 1,
    };
    used = 1;
    slab_link(&mut slabs, &mut ent, slot as u32);
    assert_eq!(cache_find_idx_raw(&ent, &k), Some(slot));
    let delta = ent_grow_table(&mut slabs, &mut ent, 4);
    assert!(delta > 0);
    let new_idx = cache_find_idx_raw(&ent, &k);
    assert!(new_idx.is_some());
    if let Some(i) = new_idx {
        cache_delete_slot(&mut slabs, &mut ent, &mut used, i as u32);
    }
    assert_eq!(cache_find_idx_raw(&ent, &k), None);
    assert_eq!(used, 0);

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
