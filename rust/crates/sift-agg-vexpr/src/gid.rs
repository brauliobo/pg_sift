use sift_vec::VEC_LEN;

pub const SMALL_N: usize = 128;
const SMALL_LINEAR: usize = 8;

/// Numbers the distinct `slots` in the order they are first seen. `address` spreads them over the table.
pub fn map_slots<S: Copy + Eq>(
    slots: &[S],
    rows: &[u16],
    gid_by_row: &mut [u32],
    unique: &mut [S],
    counts: &mut [i64],
    address: impl Fn(S) -> usize,
) -> usize {
    if slots.len() <= SMALL_N {
        map_with_capacity::<_, { 2 * SMALL_N }>(slots, rows, gid_by_row, unique, counts, address)
    } else {
        map_with_capacity::<_, { 2 * VEC_LEN }>(slots, rows, gid_by_row, unique, counts, address)
    }
}

fn map_with_capacity<S: Copy + Eq, const CAP: usize>(
    slots: &[S],
    rows: &[u16],
    gid_by_row: &mut [u32],
    unique: &mut [S],
    counts: &mut [i64],
    address: impl Fn(S) -> usize,
) -> usize {
    let mut ng = 0;
    let mut start = 0;
    if slots.len() <= SMALL_N {
        for (&slot, &row) in slots.iter().zip(rows) {
            let group = match unique[..ng].iter().position(|&s| s == slot) {
                Some(id) => id,
                None if ng < SMALL_LINEAR => {
                    unique[ng] = slot;
                    counts[ng] = 0;
                    ng += 1;
                    ng - 1
                }
                None => break,
            };
            gid_by_row[usize::from(row)] = group as u32;
            counts[group] += 1;
            start += 1;
        }
        if start == slots.len() {
            return ng;
        }
    }
    let capacity = (2 * slots.len()).next_power_of_two().max(32);
    let shift = 64 - capacity.ilog2();
    let hash = |slot: S| (((address(slot) >> 4) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> shift) as usize;
    let mut table = [u16::MAX; CAP];
    let table = &mut table[..capacity];
    for (id, &slot) in unique[..ng].iter().enumerate() {
        let mut h = hash(slot);
        while table[h] != u16::MAX {
            h = (h + 1) & (capacity - 1);
        }
        table[h] = id as u16;
    }
    for (&slot, &row) in slots[start..].iter().zip(&rows[start..]) {
        let mut h = hash(slot);
        while table[h] != u16::MAX && unique[usize::from(table[h])] != slot {
            h = (h + 1) & (capacity - 1);
        }
        if table[h] == u16::MAX {
            table[h] = ng as u16;
            unique[ng] = slot;
            counts[ng] = 0;
            ng += 1;
        }
        let id = table[h];
        gid_by_row[usize::from(row)] = u32::from(id);
        counts[usize::from(id)] += 1;
    }
    ng
}

pub fn try_fast_f64_sum<E>(
    gid_by_row: &[u32],
    rows: &[u16],
    counts: &[i64],
    value: impl Fn(usize) -> Result<f64, E>,
    has_nan: impl Fn(usize) -> bool,
    mut deposit: impl FnMut(usize, f64, i32, u8, i64),
) -> Result<bool, E> {
    if counts.iter().enumerate().any(|(id, &n)| n > 0 && has_nan(id)) {
        return Ok(false);
    }
    let mut sums = [0.0; VEC_LEN];
    let mut positive_zero = [0; VEC_LEN];
    let mut bin = -1;
    for &row in rows {
        let r = usize::from(row);
        let id = gid_by_row[r] as usize;
        let x = value(r)?;
        let bits = x.to_bits();
        if bits << 1 == 0 {
            if bits == 0 {
                positive_zero[id] = 1;
            }
        } else {
            if !crate::group::fsum_fast_bin_ok(bits, &mut bin) {
                return Ok(false);
            }
            sums[id] += x;
        }
    }
    if bin >= 0 && sums[..counts.len()].iter().any(|sum| !sum.is_finite()) {
        return Ok(false);
    }
    for (id, &n) in counts.iter().enumerate() {
        if n > 0 {
            deposit(id, sums[id], bin, positive_zero[id], n);
        }
    }
    Ok(true)
}
