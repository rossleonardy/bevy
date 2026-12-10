use bevy_ecs::prelude::*;
// use bevy_ecs::relationship::Relationship;
use bevy_scene::prelude::*;
use core::hash::Hash;
// use core::marker::PhantomData;
use bevy_derive::{Deref, DerefMut};
use bevy_platform::collections::{HashMap, HashSet};

pub trait DiffItem: Clone + Send + Sync + 'static {
    // Stable identity across frames
    type Id: Eq + Hash + Send + Sync + 'static;
    fn id(&self) -> &Self::Id;

    /// Returns `true` if the item's displayed content is unchanged
    /// (separate from `PartialEq` so you can ignore fields that don't affect rendering).
    fn content_eq(&self, other: &Self) -> bool;
}

#[derive(Component, Debug, Clone, PartialEq, Eq, Deref, DerefMut)]
pub struct DiffData<T>(pub T);

// Diff State
// Diff Target
// Diff Snapshot
// #[derive(Component)]
// // #[component(on_remove = cleanup_related::<T, R>)]
// pub struct DiffTarget<T: DiffItem, R: Relationship = ChildOf> {
//     pub committed: Vec<T>,
//     // Likely needed for Move/Remove indexing and static headers/footers:
//     // pub entities: Vec<Entity>,
//     _rel: PhantomData<fn() -> R>,
// }

// impl<T: DiffItem, R: Relationship> Default for DiffTarget<T, R> {
//     fn default() -> Self {
//         Self { committed: Vec::new(), _rel: PhantomData }
//     }
// }
//
// impl<T: DiffItem, R: Relationship> Clone for DiffTarget<T, R> {
//     fn clone(&self) -> Self {
//         Self { committed: self.committed.clone(), _rel: PhantomData }
//     }
// }


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffOp {
    Remove { old_index: usize },
    Insert { new_index: usize },
    Move { old_index: usize, new_index: usize },
    Update { new_index: usize },
}

pub struct DiffOutput<T> {
    pub items: Vec<T>,
    pub plan: DiffPlan
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DiffPlan {
    /// Nothing to apply
    #[default]
    Unchanged,
    /// Apply an incremental edit script
    Edit(Vec<DiffOp>),
    /// Despawn all managed rows and respawn them
    Reset
}

pub fn run_diff<T>(
    In(new_items): In<Vec<T>>,
    mut prev: Local<Vec<T>>,
) -> DiffOutput<T>
where T: DiffItem,
{
    let ops = calculate_diff(&prev, &new_items);
    let plan = if ops.is_empty() {
        DiffPlan::Unchanged
    } else {
        prev.clone_from(&new_items);
        DiffPlan::Edit(ops)
    };
    DiffOutput {
        items: new_items,
        plan
    }
}

#[derive(Default)]
pub struct ApplyDiffState {
    // Container we last synced onto
    target: Option<Entity>,
    // Managed entities
    rows: Vec<Entity>
}

pub fn apply_diff<M, T, S, F>(
    mut template: F,
) -> impl System<In = In<DiffOutput<T>>, Out = ()>
where
    M: Component,
    T: DiffItem,
    S: Scene,
    F: FnMut(&T) -> S + Send + Sync + 'static,
{
    IntoSystem::into_system(
        move |In(diff): In<DiffOutput<T>>,
              mut state: Local<ApplyDiffState>,
              query: Query<Entity, With<M>>,
            mut commands: Commands| {
            let Ok(target) = query.single() else { return; }; //TODO MULTIPLE
            let plan = if state.target!= Some(target) {
                state.target = Some(target);
                DiffPlan::Reset
            } else {
                diff.plan
            };
            match plan {
                DiffPlan::Unchanged => {
                    // ?
                },
                DiffPlan::Reset => {
                    for e in state.rows.drain(..) {
                        commands.entity(e).try_despawn();
                    }
                    for item in &diff.items {
                        let e =commands.spawn_scene(template(item)).insert((ChildOf(target), DiffData(item.clone()))).id();
                        state.rows.push(e);
                    }
                }
                DiffPlan::Edit(ops) => {
                    let mut old: Vec<Option<Entity>> = state.rows.drain(..).map(Some).collect();
                    let mut next: Vec<Option<Entity>> = vec![None; diff.items.len()];
                    let mut order_changed = false;
                    for &op in &ops {
                        match op {
                            DiffOp::Remove { old_index } => {
                                if let Some(e) = old[old_index].take() {
                                    commands.entity(e).try_despawn();
                                }
                            }
                            DiffOp::Move { old_index, new_index } => {
                                next[new_index] = old[old_index].take();
                                order_changed = true;
                            }
                            DiffOp::Insert { new_index } => {
                                let item = &diff.items[new_index];
                                let e = commands.spawn_scene(template(item)).insert((ChildOf(target), DiffData(item.clone()))).id();
                                next[new_index] = Some(e);
                                order_changed = true;
                            }
                            DiffOp::Update { .. } => {}
                        }
                    }

                    // Place LIS survivors in order
                    let mut unmoved = old.into_iter().flatten();
                    for slot in &mut next {
                        if slot.is_none() {
                            *slot = unmoved.next();
                        }
                    }

                    state.rows = next.into_iter().flatten().collect();

                    for &op in &ops {
                        if let DiffOp::Update { new_index } = op {
                            commands.entity(state.rows[new_index])
                                .insert(DiffData(diff.items[new_index].clone()));
                        }
                    }

                    if order_changed {
                        commands.entity(target).replace_related::<ChildOf>(&state.rows);
                    }
                }
            }
        }
    )
}

pub fn calculate_diff<T: DiffItem>(old: &[T], new: &[T]) -> Vec<DiffOp> {
    let old_index_by_id: HashMap<&T::Id, usize> = old.iter().enumerate().map(|(i, t)| (t.id(), i)).collect();

    let survivors: Vec<(usize, usize)> = new.iter().enumerate().filter_map(|(new_idx, item)| {
        old_index_by_id.get(item.id()).map(|&old_idx| (old_idx, new_idx))
    }).collect();

    let inserts = new.iter().enumerate().filter(|(_, item)| !old_index_by_id.contains_key(item.id()))
        .map(|(new_index, _)| DiffOp::Insert { new_index });

    let updates = survivors.iter().filter(|&&(old_idx, new_idx)|
    !old[old_idx].content_eq(&new[new_idx]))
        .map(|&(_, new_index)| DiffOp::Update { new_index });

    let surviving_old: HashSet<usize> = survivors.iter().map(|&(old_idx, _)|
    old_idx).collect();
    let removes = (0..old.len())
        .filter(|old_idx| !surviving_old.contains(old_idx))
        .map(|old_index| DiffOp::Remove { old_index });

    // 5. Filter survivors not in LIS -> moves
    let in_lis: Vec<bool> = longest_increasing_subsequence(&survivors);
    let moves = survivors.iter().zip(in_lis).filter(|(_, keep)| !keep)
        .map(|(&(old_index, new_index), _)| DiffOp::Move { old_index, new_index});


    removes.chain(inserts).chain(updates).chain(moves).collect()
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
