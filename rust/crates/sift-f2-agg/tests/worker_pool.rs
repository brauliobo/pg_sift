use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Instant;

use sift_f2_agg::key_buf::{KeyBuf, KeyPart};
use sift_f2_agg::two_preagg::worker_pool::{
    RawAggAcc, RawTwoKey, ReducedCell, TWO_PAR_REDUCE_MAX_GROUPS, TwoParWorkerState,
};

fn make_raw_key(v: i64) -> RawTwoKey {
    let mut r = [0u8; 16];
    r[..8].copy_from_slice(&v.to_le_bytes());
    r
}

fn make_raw_acc(sum: i64, cnt: i64) -> RawAggAcc {
    let mut r = [0u8; 32];
    r[..8].copy_from_slice(&sum.to_le_bytes());
    r[8..16].copy_from_slice(&cnt.to_le_bytes());
    r
}

fn combine_raw_acc(_idx: usize, dst: &mut RawAggAcc, src: &RawAggAcc) -> Result<(), Infallible> {
    let d0 = i64::from_le_bytes(dst[..8].try_into().unwrap());
    let d1 = i64::from_le_bytes(dst[8..16].try_into().unwrap());
    let s0 = i64::from_le_bytes(src[..8].try_into().unwrap());
    let s1 = i64::from_le_bytes(src[8..16].try_into().unwrap());
    dst[..8].copy_from_slice(&(d0 + s0).to_le_bytes());
    dst[8..16].copy_from_slice(&(d1 + s1).to_le_bytes());
    Ok(())
}

#[test]
fn two_par_worker_state_equivalence_and_bench() {
    const NGRANS: usize = 200;
    const CELLS_PER_GRAN: usize = 256;
    const NKEYS: usize = 3;
    const NAGGS: usize = 2;
    const RESET_EVERY: usize = 8;

    let str_pool: Vec<String> = (0..32).map(|i| format!("dim1_val_{i:02}")).collect();

    // Pre-build 200 granules x 256 cells with composite keys (i64, i64, string)
    // mapping into ~128 distinct groups per batch so merges happen heavily.
    struct CellData {
        k0: i64,
        k1: i64,
        s_idx: usize,
        valid: u32,
        keys: [RawTwoKey; NKEYS],
        accs: [RawAggAcc; NAGGS],
    }

    let mut grans: Vec<Vec<CellData>> = Vec::with_capacity(NGRANS);
    for g in 0..NGRANS {
        let mut cells = Vec::with_capacity(CELLS_PER_GRAN);
        for c in 0..CELLS_PER_GRAN {
            let gid = (g * 17 + c * 5) % 128;
            let k0 = (gid % 16) as i64;
            let k1 = (gid / 16) as i64;
            let s_idx = gid % str_pool.len();
            let valid = if gid % 11 == 0 { 0b101 } else { 0b111 };
            let keys = [make_raw_key(k0), make_raw_key(k1), make_raw_key(s_idx as i64)];
            let accs = [make_raw_acc((c as i64) + 1, 1), make_raw_acc(((g + c) as i64) * 3, 2)];
            cells.push(CellData { k0, k1, s_idx, valid, keys, accs });
        }
        grans.push(cells);
    }

    let mut worker = TwoParWorkerState::new();
    let mut ref_map: BTreeMap<Vec<u8>, (u32, [RawTwoKey; NKEYS], [RawAggAcc; NAGGS])> = BTreeMap::new();
    let mut ref_kb = KeyBuf::default();
    let mut total_cells = 0u64;

    let reduce_gran_cells = |worker: &mut TwoParWorkerState, cells: &[CellData]| {
        let ok = worker.reduce_gran(
            NKEYS,
            NAGGS,
            cells.len(),
            true,
            |si, kb| {
                let cd = &cells[si];
                kb.push(KeyPart::Word(cd.k0 as u64));
                if (cd.valid & 0b010) != 0 {
                    kb.push(KeyPart::Word(cd.k1 as u64));
                } else {
                    kb.push(KeyPart::Null);
                }
                kb.push(KeyPart::Bytes(str_pool[cd.s_idx].as_bytes()));
                Some(ReducedCell { valid: cd.valid, keys: &cd.keys, accs: &cd.accs })
            },
            combine_raw_acc,
        );
        assert_eq!(ok, Ok(true));
    };

    // 1. Equivalence verification pass against BTreeMap reference across repeated resets.
    for (gi, cells) in grans.iter().enumerate() {
        if gi % RESET_EVERY == 0 {
            if gi > 0 {
                assert_eq!(worker.ngroups, ref_map.len());
                let mut got_map: BTreeMap<Vec<u8>, (u32, [RawTwoKey; NKEYS], [RawAggAcc; NAGGS])> = BTreeMap::new();
                for g in 0..worker.ngroups {
                    let v = worker.valids[g];
                    let ks: [RawTwoKey; NKEYS] = worker.raw_keys[g * NKEYS..(g + 1) * NKEYS].try_into().unwrap();
                    let acs: [RawAggAcc; NAGGS] = worker.raw_accs[g * NAGGS..(g + 1) * NAGGS].try_into().unwrap();
                    ref_kb.clear();
                    ref_kb.push(KeyPart::Word(u64::from_le_bytes(ks[0][..8].try_into().unwrap())));
                    if (v & 0b010) != 0 {
                        ref_kb.push(KeyPart::Word(u64::from_le_bytes(ks[1][..8].try_into().unwrap())));
                    } else {
                        ref_kb.push(KeyPart::Null);
                    }
                    let s_idx = i64::from_le_bytes(ks[2][..8].try_into().unwrap()) as usize;
                    ref_kb.push(KeyPart::Bytes(str_pool[s_idx].as_bytes()));
                    got_map.insert(ref_kb.as_slice().to_vec(), (v, ks, acs));
                }
                assert_eq!(got_map, ref_map);
            }
            worker.reset();
            ref_map.clear();
        }

        reduce_gran_cells(&mut worker, cells);

        for cd in cells {
            ref_kb.clear();
            ref_kb.push(KeyPart::Word(cd.k0 as u64));
            if (cd.valid & 0b010) != 0 {
                ref_kb.push(KeyPart::Word(cd.k1 as u64));
            } else {
                ref_kb.push(KeyPart::Null);
            }
            ref_kb.push(KeyPart::Bytes(str_pool[cd.s_idx].as_bytes()));
            let key_vec = ref_kb.as_slice().to_vec();
            ref_map
                .entry(key_vec)
                .and_modify(|(_, _, accs)| {
                    for j in 0..NAGGS {
                        combine_raw_acc(j, &mut accs[j], &cd.accs[j]).unwrap();
                    }
                })
                .or_insert((cd.valid, cd.keys, cd.accs));
        }
    }
    assert_eq!(worker.ngroups, ref_map.len());

    // 2. Pure benchmark pass for TwoParWorkerState::reduce_gran.
    worker.reset();
    let t0 = Instant::now();
    for (gi, cells) in grans.iter().enumerate() {
        if gi % RESET_EVERY == 0 {
            worker.reset();
        }
        reduce_gran_cells(&mut worker, cells);
        total_cells += cells.len() as u64;
    }
    let elapsed = t0.elapsed();
    let ns_per_cell = elapsed.as_nanos() as f64 / total_cells as f64;
    eprintln!(
        "[bench] TwoParWorkerState::reduce_gran ({NGRANS} grans x {CELLS_PER_GRAN} cells = {total_cells} cells): {:.2} ms ({ns_per_cell:.1} ns/cell)",
        elapsed.as_secs_f64() * 1000.0
    );

    // Overflow check: ngroups + nsel > TWO_PAR_REDUCE_MAX_GROUPS returns false cleanly.
    worker.reset();
    let big_nsel = TWO_PAR_REDUCE_MAX_GROUPS + 1;
    let overflow_ok = worker.reduce_gran(
        1,
        1,
        big_nsel,
        true,
        |_, _| unreachable!("should reject before iterating"),
        combine_raw_acc,
    );
    assert_eq!(overflow_ok, Ok(false));
    assert_eq!(worker.ngroups, 0);

    // Fill up to TWO_PAR_REDUCE_MAX_GROUPS exactly, then reject 1 more.
    let ks = [make_raw_key(0)];
    let acs = [make_raw_acc(1, 1)];
    let exact_ok = worker.reduce_gran(
        1,
        1,
        TWO_PAR_REDUCE_MAX_GROUPS,
        true,
        |si, kb| {
            kb.push(KeyPart::Word(si as u64));
            Some(ReducedCell { valid: 1, keys: &ks, accs: &acs })
        },
        combine_raw_acc,
    );
    assert_eq!(exact_ok, Ok(true));
    assert_eq!(worker.ngroups, TWO_PAR_REDUCE_MAX_GROUPS);
    let one_more_ok = worker.reduce_gran(1, 1, 1, true, |_, _| unreachable!(), combine_raw_acc);
    assert_eq!(one_more_ok, Ok(false));
    assert_eq!(worker.ngroups, TWO_PAR_REDUCE_MAX_GROUPS);
}

#[test]
fn a_failed_combine_reaches_the_caller() {
    #[derive(Debug, PartialEq)]
    struct Overflow(usize);
    let (keys, accs) = ([make_raw_key(1)], [make_raw_acc(1, 1), make_raw_acc(i64::MAX, 1)]);
    let mut worker = TwoParWorkerState::new();
    let mut reduce = |nsel| {
        worker.reduce_gran(
            1,
            2,
            nsel,
            true,
            |_, kb| {
                kb.push(KeyPart::Word(1));
                Some(ReducedCell { valid: 1, keys: &keys, accs: &accs })
            },
            |j, dst, src| {
                let [a, b] = [&*dst, src].map(|acc| i64::from_le_bytes(acc[..8].try_into().unwrap()));
                dst[..8].copy_from_slice(&a.checked_add(b).ok_or(Overflow(j))?.to_le_bytes());
                Ok(())
            },
        )
    };
    assert_eq!(reduce(1), Ok(true));
    assert_eq!(reduce(1), Err(Overflow(1)));
}
