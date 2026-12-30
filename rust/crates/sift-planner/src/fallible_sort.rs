//! Pure-Rust fallible introsort (insertion + median-of-three quicksort + heapsort)
//! and two-way merge kernels shared by `SiftBlockSort` and `Sift Sort`.

/// Fallible introsort with optional cooperative cancellation check `stopped`.
pub fn fallible_introsort_stoppable<T, E, Cmp, Stop>(
    slice: &mut [T],
    depth: i32,
    cmp: &mut Cmp,
    stopped: &mut Stop,
) -> Result<(), E>
where
    Cmp: FnMut(&T, &T) -> Result<i32, E>,
    Stop: FnMut() -> Result<bool, E>,
{
    introsort_impl(slice, depth, cmp, stopped)
}

/// Fallible introsort without an external stop flag.
pub fn fallible_sort<T, E, Cmp>(slice: &mut [T], cmp: &mut Cmp) -> Result<(), E>
where
    Cmp: FnMut(&T, &T) -> Result<i32, E>,
{
    let n = slice.len();
    if n <= 1 {
        return Ok(());
    }
    let depth = 2 * (usize::BITS - n.leading_zeros()) as i32;
    introsort_impl(slice, depth, cmp, &mut || Ok(false))
}

fn insertion_sort<T, E, Cmp>(slice: &mut [T], cmp: &mut Cmp) -> Result<(), E>
where
    Cmp: FnMut(&T, &T) -> Result<i32, E>,
{
    for i in 1..slice.len() {
        let mut j = i;
        while j > 0 && cmp(&slice[j], &slice[j - 1])? < 0 {
            slice.swap(j, j - 1);
            j -= 1;
        }
    }
    Ok(())
}

fn sift_down<T, E, Cmp>(slice: &mut [T], n: usize, mut i: usize, cmp: &mut Cmp) -> Result<(), E>
where
    Cmp: FnMut(&T, &T) -> Result<i32, E>,
{
    loop {
        let mut largest = i;
        let l = 2 * i + 1;
        let r = l + 1;
        if l < n && cmp(&slice[l], &slice[largest])? > 0 {
            largest = l;
        }
        if r < n && cmp(&slice[r], &slice[largest])? > 0 {
            largest = r;
        }
        if largest == i {
            break;
        }
        slice.swap(i, largest);
        i = largest;
    }
    Ok(())
}

fn heapsort<T, E, Cmp>(slice: &mut [T], cmp: &mut Cmp) -> Result<(), E>
where
    Cmp: FnMut(&T, &T) -> Result<i32, E>,
{
    let n = slice.len();
    for i in (0..(n / 2)).rev() {
        sift_down(slice, n, i, cmp)?;
    }
    for i in (1..n).rev() {
        slice.swap(0, i);
        sift_down(slice, i, 0, cmp)?;
    }
    Ok(())
}

fn introsort_impl<T, E, Cmp, Stop>(
    mut slice: &mut [T],
    mut depth: i32,
    cmp: &mut Cmp,
    stopped: &mut Stop,
) -> Result<(), E>
where
    Cmp: FnMut(&T, &T) -> Result<i32, E>,
    Stop: FnMut() -> Result<bool, E>,
{
    while slice.len() > 24 {
        if stopped()? {
            return Ok(());
        }
        if depth <= 0 {
            return heapsort(slice, cmp);
        }
        depth -= 1;
        let last = slice.len() - 1;
        let mid = slice.len() / 2;
        if cmp(&slice[mid], &slice[0])? < 0 {
            slice.swap(0, mid);
        }
        if cmp(&slice[last], &slice[mid])? < 0 {
            slice.swap(mid, last);
            if cmp(&slice[mid], &slice[0])? < 0 {
                slice.swap(0, mid);
            }
        }
        slice.swap(mid, last - 1);
        let pivot_idx = last - 1;
        let mut i = 0usize;
        let mut j = pivot_idx;
        loop {
            loop {
                i += 1;
                if i >= pivot_idx || cmp(&slice[i], &slice[pivot_idx])? >= 0 {
                    break;
                }
            }
            loop {
                if j == 0 {
                    break;
                }
                j -= 1;
                if j <= i || cmp(&slice[pivot_idx], &slice[j])? >= 0 {
                    break;
                }
            }
            if i >= j {
                break;
            }
            slice.swap(i, j);
        }
        slice.swap(i, pivot_idx);
        let (left, rest) = slice.split_at_mut(i);
        let right = &mut rest[1..];
        if left.len() < right.len() {
            introsort_impl(left, depth, cmp, stopped)?;
            slice = right;
        } else {
            introsort_impl(right, depth, cmp, stopped)?;
            slice = left;
        }
    }
    insertion_sort(slice, cmp)
}

/// Merges two adjacent sorted runs `left` and `right` into `dst` (which must have length
/// `left.len() + right.len()`).
pub fn merge_sorted_slices<T: Copy>(
    left: &[T],
    right: &[T],
    dst: &mut [T],
    mut cmp: impl FnMut(&T, &T) -> i32,
) {
    let (mut l, mut r) = (left, right);
    let mut k = 0usize;
    while let (Some(&lv), Some(&rv)) = (l.first(), r.first()) {
        if cmp(&lv, &rv) <= 0 {
            dst[k] = lv;
            l = &l[1..];
        } else {
            dst[k] = rv;
            r = &r[1..];
        }
        k += 1;
    }
    if !l.is_empty() {
        dst[k..k + l.len()].copy_from_slice(l);
    } else if !r.is_empty() {
        dst[k..k + r.len()].copy_from_slice(r);
    }
}
