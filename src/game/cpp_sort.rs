//! `std::sort` exactly as the MSVC STL implements it (the official Windows
//! Starbound and our Vanilla reference build): insertion sort up to 32
//! elements, otherwise a quicksort with a median guess (Tukey's ninther above
//! 40) and a three-way partition, falling back to heapsort after about
//! 1.5 log2(N) divisions.
//!
//! `std::sort` is not stable, and Vanilla depends on the order it leaves
//! equal elements in (collision polygons at the same distance are separated
//! in that order, for example). Mirroring a Vanilla `sort(...)` call with a
//! Rust sort would reorder ties differently, so those calls use this.

const ISORT_MAX: usize = 32;

/// `std::sort(first, last, pred)`; `less(a, b)` is the predicate.
pub fn sort_by<T: Clone, F: FnMut(&T, &T) -> bool>(v: &mut [T], mut less: F) {
    let n = v.len();
    sort_unchecked(v, 0, n, n as isize, &mut less);
}

/// `sortByComputedValue`: `std::sort` on a key computed once per element.
pub fn sort_by_key_f32<T: Clone, F: FnMut(&T) -> f32>(v: &mut [T], mut key: F) {
    let mut keyed: Vec<(f32, T)> = v.iter().map(|item| (key(item), item.clone())).collect();
    sort_by(&mut keyed, |a, b| a.0 < b.0);
    for (slot, (_, item)) in v.iter_mut().zip(keyed) {
        *slot = item;
    }
}

fn sort_unchecked<T: Clone, F: FnMut(&T, &T) -> bool>(v: &mut [T], mut first: usize, mut last: usize, mut ideal: isize, less: &mut F) {
    loop {
        if last - first <= ISORT_MAX {
            insertion_sort(v, first, last, less);
            return;
        }
        if ideal <= 0 {
            make_heap(v, first, last, less);
            sort_heap(v, first, last, less);
            return;
        }
        let (mid_first, mid_second) = partition_by_median_guess(v, first, last, less);
        ideal = (ideal >> 1) + (ideal >> 2);
        if mid_first - first < last - mid_second {
            sort_unchecked(v, first, mid_first, ideal, less);
            first = mid_second;
        } else {
            sort_unchecked(v, mid_second, last, ideal, less);
            last = mid_first;
        }
    }
}

fn insertion_sort<T: Clone, F: FnMut(&T, &T) -> bool>(v: &mut [T], first: usize, last: usize, less: &mut F) {
    if first == last {
        return;
    }
    for mid in first + 1..last {
        let value = v[mid].clone();
        if less(&value, &v[first]) {
            v[first..=mid].rotate_right(1);
        } else {
            let mut hole = mid;
            while less(&value, &v[hole - 1]) {
                v[hole] = v[hole - 1].clone();
                hole -= 1;
            }
            v[hole] = value;
        }
    }
}

fn med3<T, F: FnMut(&T, &T) -> bool>(v: &mut [T], first: usize, mid: usize, last: usize, less: &mut F) {
    if less(&v[mid], &v[first]) {
        v.swap(mid, first);
    }
    if less(&v[last], &v[mid]) {
        v.swap(last, mid);
        if less(&v[mid], &v[first]) {
            v.swap(mid, first);
        }
    }
}

/// `_Guess_median_unchecked(first, mid, last)`, `last` inclusive.
fn guess_median<T, F: FnMut(&T, &T) -> bool>(v: &mut [T], first: usize, mid: usize, last: usize, less: &mut F) {
    let count = last - first;
    if count > 40 {
        let step = (count + 1) >> 3;
        let two_step = step << 1;
        med3(v, first, first + step, first + two_step, less);
        med3(v, mid - step, mid, mid + step, less);
        med3(v, last - two_step, last - step, last, less);
        med3(v, first + step, mid, last - step, less);
    } else {
        med3(v, first, mid, last, less);
    }
}

fn partition_by_median_guess<T, F: FnMut(&T, &T) -> bool>(v: &mut [T], first: usize, last: usize, less: &mut F) -> (usize, usize) {
    let mid = first + ((last - first) >> 1);
    guess_median(v, first, mid, last - 1, less);
    let mut pfirst = mid;
    let mut plast = pfirst + 1;
    while first < pfirst && !less(&v[pfirst - 1], &v[pfirst]) && !less(&v[pfirst], &v[pfirst - 1]) {
        pfirst -= 1;
    }
    while plast < last && !less(&v[plast], &v[pfirst]) && !less(&v[pfirst], &v[plast]) {
        plast += 1;
    }
    let mut gfirst = plast;
    let mut glast = pfirst;
    loop {
        while gfirst < last {
            if less(&v[pfirst], &v[gfirst]) {
            } else if less(&v[gfirst], &v[pfirst]) {
                break;
            } else if plast != gfirst {
                v.swap(plast, gfirst);
                plast += 1;
            } else {
                plast += 1;
            }
            gfirst += 1;
        }
        while first < glast {
            if less(&v[glast - 1], &v[pfirst]) {
            } else if less(&v[pfirst], &v[glast - 1]) {
                break;
            } else {
                pfirst -= 1;
                if pfirst != glast - 1 {
                    v.swap(pfirst, glast - 1);
                }
            }
            glast -= 1;
        }
        if glast == first && gfirst == last {
            return (pfirst, plast);
        }
        if glast == first {
            // No room at the bottom: rotate the pivot upward.
            if plast != gfirst {
                v.swap(pfirst, plast);
            }
            plast += 1;
            v.swap(pfirst, gfirst);
            pfirst += 1;
            gfirst += 1;
        } else if gfirst == last {
            // No room at the top: rotate the pivot downward.
            glast -= 1;
            pfirst -= 1;
            if glast != pfirst {
                v.swap(glast, pfirst);
            }
            plast -= 1;
            v.swap(pfirst, plast);
        } else {
            glast -= 1;
            v.swap(gfirst, glast);
            gfirst += 1;
        }
    }
}

fn make_heap<T: Clone, F: FnMut(&T, &T) -> bool>(v: &mut [T], first: usize, last: usize, less: &mut F) {
    let bottom = last - first;
    let mut hole = bottom >> 1;
    while hole > 0 {
        hole -= 1;
        let value = v[first + hole].clone();
        pop_heap_hole_by_index(v, first, hole, bottom, value, less);
    }
}

fn sort_heap<T: Clone, F: FnMut(&T, &T) -> bool>(v: &mut [T], first: usize, mut last: usize, less: &mut F) {
    while last - first >= 2 {
        // _Pop_heap_unchecked(first, last)
        let end = last - 1;
        let value = v[end].clone();
        v[end] = v[first].clone();
        pop_heap_hole_by_index(v, first, 0, end - first, value, less);
        last -= 1;
    }
}

fn pop_heap_hole_by_index<T: Clone, F: FnMut(&T, &T) -> bool>(v: &mut [T], first: usize, mut hole: usize, bottom: usize, value: T, less: &mut F) {
    let top = hole;
    let mut idx = hole;
    let max_non_leaf = (bottom.wrapping_sub(1)) >> 1;
    while idx < max_non_leaf {
        idx = 2 * idx + 2;
        if less(&v[first + idx], &v[first + idx - 1]) {
            idx -= 1;
        }
        v[first + hole] = v[first + idx].clone();
        hole = idx;
    }
    if idx == max_non_leaf && bottom % 2 == 0 {
        v[first + hole] = v[first + bottom - 1].clone();
        hole = bottom - 1;
    }
    // _Push_heap_by_index(first, hole, top, value)
    while top < hole {
        let parent = (hole - 1) >> 1;
        if !less(&v[first + parent], &value) {
            break;
        }
        v[first + hole] = v[first + parent].clone();
        hole = parent;
    }
    v[first + hole] = value;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(seed: &mut u32) -> u32 {
        *seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        *seed >> 16
    }

    #[test]
    fn sorts_like_a_sort() {
        let mut seed = 99u32;
        for n in 0..400 {
            let mut v: Vec<u32> = (0..n).map(|_| lcg(&mut seed) % 50).collect();
            let mut expected = v.clone();
            expected.sort();
            sort_by(&mut v, |a, b| a < b);
            assert_eq!(v, expected);
        }
    }

    /// Orders produced by MSVC 19.4x `std::sort` (cl /O2 /std:c++17) on
    /// (key, index) pairs compared by key only.
    #[test]
    fn ties_follow_msvc_order() {
        let mut seed = 7u32;
        let mut v: Vec<(u32, usize)> = (0..200).map(|i| (lcg(&mut seed) % 7, i)).collect();
        sort_by(&mut v, |a, b| a.0 < b.0);
        let order: Vec<usize> = v.iter().map(|x| x.1).collect();
        assert_eq!(order, MSVC_200_MOD7.to_vec());
    }

    const MSVC_200_MOD7: [usize; 200] = [0, 130, 92, 51, 93, 129, 128, 55, 108, 97, 58, 79, 195, 178, 176, 15, 172, 171, 166, 150, 67, 105, 102, 23, 199, 137, 28, 60, 3, 141, 148, 32, 175, 179, 9, 185, 36, 189, 38, 14, 87, 17, 40, 88, 20, 21, 174, 24, 25, 119, 121, 30, 104, 4, 160, 6, 35, 152, 155, 188, 53, 31, 138, 190, 151, 122, 46, 49, 167, 62, 164, 181, 162, 126, 192, 37, 107, 42, 43, 44, 124, 99, 183, 106, 7, 131, 127, 177, 117, 118, 11, 173, 169, 143, 63, 101, 125, 85, 13, 16, 75, 120, 72, 2, 157, 159, 170, 84, 191, 196, 22, 198, 27, 33, 45, 50, 52, 54, 56, 64, 71, 73, 110, 112, 114, 77, 95, 94, 132, 135, 90, 140, 100, 145, 86, 153, 8, 154, 165, 156, 116, 66, 136, 65, 144, 133, 68, 147, 111, 89, 134, 161, 78, 61, 91, 113, 83, 98, 82, 48, 139, 184, 41, 186, 39, 29, 80, 115, 197, 103, 10, 12, 18, 59, 57, 19, 26, 1, 81, 142, 180, 163, 182, 146, 109, 76, 158, 187, 74, 96, 34, 47, 70, 193, 194, 69, 123, 168, 5, 149];
}
