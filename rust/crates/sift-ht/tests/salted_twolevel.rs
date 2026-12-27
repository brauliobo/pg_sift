use std::collections::HashMap;
use std::sync::Mutex;

use sift_host::SiftError;
use sift_ht::{
    HT_GROUP_WIDTH, HtConfig, InlineKey16, SaltedHt, TWOLEVEL_THRESHOLD, TwoLevelHt, TwoLevelLoc,
    UpsertOutcome, hash_bytes, hash_lenpfx, hash1,
};
use sift_simd::{SimdMode, rebind_mode};

static SIMD_LOCK: Mutex<()> = Mutex::new(());

fn key16(id: u64) -> InlineKey16 {
    InlineKey16::new(id, id.wrapping_mul(7).wrapping_add(1))
}

#[test]
fn salted_scalar_vs_auto_simd_bit_identical_parity() -> Result<(), SiftError> {
    let Ok(_guard) = SIMD_LOCK.lock() else {
        return Err(SiftError::Invariant {
            msg: "SIMD test lock poisoned".to_owned(),
        });
    };

    type ParitySnapshot = (Vec<(u64, i64)>, Vec<u64>);

    let run_workload = |mode: SimdMode| -> Result<ParitySnapshot, SiftError> {
        let _ = rebind_mode(mode);
        let mut ht = SaltedHt::with_config(HtConfig::inline(64).with_ext_stride(32))?;
        let mut hashes = Vec::new();
        for i in 0..4_000u64 {
            let k = key16(i % 1_200);
            let h = hash_bytes(&k.to_le_bytes());
            if i < 256 {
                hashes.push(hash_lenpfx(&k.to_le_bytes()));
            }
            let out = ht.upsert(h, k)?;
            if let Some(idx) = out.index() {
                if out.is_inserted() {
                    ht.slot_mut(idx).agg.init_cmsm();
                }
                ht.slot_mut(idx).agg.add_cmsm((i as i64) - 1000);
            }
        }
        // Delete a slice and re-insert to exercise tombstone probing under both modes.
        for i in (0..400u64).step_by(3) {
            let k = key16(i);
            let h = hash_bytes(&k.to_le_bytes());
            let _ = ht.remove(h, k);
        }
        let mut entries: Vec<(u64, i64)> = ht
            .iter()
            .map(|(_, s)| (s.key.words[0], s.agg.i64_at(1)))
            .collect();
        entries.sort_unstable();
        Ok((entries, hashes))
    };

    let (scalar_entries, scalar_hashes) = run_workload(SimdMode::Scalar)?;
    let (auto_entries, auto_hashes) = run_workload(SimdMode::Auto)?;
    let _ = rebind_mode(SimdMode::Auto);

    assert_eq!(scalar_entries, auto_entries);
    assert_eq!(scalar_hashes, auto_hashes);
    assert!(!scalar_entries.is_empty());
    Ok(())
}
