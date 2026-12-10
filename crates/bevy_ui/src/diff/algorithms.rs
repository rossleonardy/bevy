use alloc::{vec, vec::Vec};
use bevy_platform::collections::HashMap;

use super::{DiffItem, DiffOp};

pub fn calculate_diff<T: DiffItem>(old: &[T], new: &[T]) -> Vec<DiffOp> {
    let mut ops = Vec::new();

    // 1. Common prefix
    let mut start = 0;
    let min_len = old.len().min(new.len());
    while start < min_len && old[start].id() == new[start].id() {
        if !old[start].content_eq(&new[start]) {
            ops.push(DiffOp::Update { new_index: start });
        }
        start += 1;
    }

    // 2. Common suffix
    let mut old_end = old.len();
    let mut new_end = new.len();
    while old_end > start && new_end > start && old[old_end - 1].id() == new[new_end - 1].id() {
        old_end -= 1;
        new_end -= 1;
        if !old[old_end].content_eq(&new[new_end]) {
            ops.push(DiffOp::Update { new_index: new_end });
        }
    }

    // 3. Fast paths when one middle slice is empty
    if start == old_end {
        for new_index in start..new_end {
            ops.push(DiffOp::Insert { new_index });
        }
        return ops;
    }
    if start == new_end {
        for old_index in start..old_end {
            ops.push(DiffOp::Remove { old_index });
        }
        return ops;
    }

    // 4. Keyed diff + LIS on the remaining middle slice
    let old_mid_len = old_end - start;
    let new_mid_len = new_end - start;

    let mut old_index_by_id: HashMap<&T::Id, usize> = HashMap::with_capacity(old_mid_len);
    for (offset, item) in old[start..old_end].iter().enumerate() {
        old_index_by_id.insert(item.id(), start + offset);
    }

    let mut survivors: Vec<(usize, usize)> = Vec::with_capacity(new_mid_len.min(old_mid_len));
    let mut surviving_old = vec![false; old_mid_len];

    for (offset, item) in new[start..new_end].iter().enumerate() {
        let new_idx = start + offset;
        if let Some(&old_idx) = old_index_by_id.get(item.id()) {
            surviving_old[old_idx - start] = true;
            survivors.push((old_idx, new_idx));
            if !old[old_idx].content_eq(item) {
                ops.push(DiffOp::Update { new_index: new_idx });
            }
        } else {
            ops.push(DiffOp::Insert { new_index: new_idx });
        }
    }

    for (offset, &survived) in surviving_old.iter().enumerate() {
        if !survived {
            ops.push(DiffOp::Remove {
                old_index: start + offset,
            });
        }
    }

    let in_lis: Vec<bool> = longest_increasing_subsequence(&survivors);
    for (&(old_index, new_index), keep) in survivors.iter().zip(in_lis) {
        if !keep {
            ops.push(DiffOp::Move {
                old_index,
                new_index,
            });
        }
    }

    ops
}

fn longest_increasing_subsequence(survivors: &[(usize, usize)]) -> Vec<bool> {
    let mut in_lis = vec![false; survivors.len()];
    if survivors.is_empty() {
        return in_lis;
    }

    // `tails[k]` = index into `survivors` of the smallest `old_idx`
    // that ends an increasing subsequence of length `k + 1`.
    let mut tails: Vec<usize> = Vec::new();
    // `prev[i]` = previous survivor index in the LIS ending at `i`.
    let mut prev: Vec<Option<usize>> = vec![None; survivors.len()];

    for (i, &(old_idx, _)) in survivors.iter().enumerate() {
        let pos = tails.partition_point(|&t| survivors[t].0 < old_idx);
        if pos > 0 {
            prev[i] = Some(tails[pos - 1]);
        }
        if pos == tails.len() {
            tails.push(i);
        } else {
            tails[pos] = i;
        }
    }

    // Backtrack from the end of the longest subsequence
    let mut cur = tails.last().copied();
    while let Some(idx) = cur {
        in_lis[idx] = true;
        cur = prev[idx];
    }

    in_lis
}
