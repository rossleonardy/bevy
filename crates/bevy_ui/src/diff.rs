use alloc::{boxed::Box, vec, vec::Vec};
use bevy_derive::{Deref, DerefMut};
use bevy_ecs::{
    entity::EntityHashMap,
    lifecycle::HookContext,
    prelude::*,
    world::DeferredWorld,
};
use bevy_log::warn_once;
use bevy_platform::collections::{HashMap, HashSet};
use bevy_scene::prelude::*;
use core::hash::Hash;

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

#[derive(Component, Default, Debug)]
#[component(on_discard = cleanup_diff_slot)]
pub struct DiffSlot {
    parent: Option<Entity>,
    rows: Vec<Entity>,
}

impl Clone for DiffSlot {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl DiffSlot {
    pub fn rows(&self) -> &[Entity] {
        &self.rows
    }
}

fn cleanup_diff_slot(mut world: DeferredWorld, context: HookContext) {
    let rows: Vec<Entity> = world
        .get::<DiffSlot>(context.entity)
        .map(|slot| slot.rows.clone())
        .unwrap_or_default();
    let mut commands = world.commands();
    for row in rows {
        commands.entity(row).try_despawn();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffOp {
    Remove { old_index: usize },
    Insert { new_index: usize },
    Move { old_index: usize, new_index: usize },
    Update { new_index: usize },
}

pub struct DiffOutput<T> {
    pub items: Vec<T>,
    pub plan: DiffPlan,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DiffPlan {
    /// Nothing to apply
    #[default]
    Unchanged,
    /// Apply an incremental edit script
    Edit(Vec<DiffOp>),
    /// Despawn all managed rows and respawn them
    Reset,
}

pub fn run_diff<T>(In(new_items): In<Vec<T>>, mut prev: Local<Vec<T>>) -> DiffOutput<T>
where
    T: DiffItem,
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
        plan,
    }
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
              mut slots: Query<(Entity, Option<&ChildOf>, &mut DiffSlot), With<M>>,
              mut commands: Commands| {
            for (anchor, child_of, mut slot) in &mut slots {
                let Some(parent) = child_of.map(ChildOf::parent) else {
                    if slot.parent.take().is_some() {
                        for e in slot.rows.drain(..) {
                            commands.entity(e).try_despawn();
                        }
                    } else {
                        warn_once!(
                            "DiffSlot entity {anchor} has no ChildOf parent; \
                             place DiffSlot as a child of the target container."
                        );
                    }
                    continue;
                };

                let is_reset = slot.parent != Some(parent) || matches!(diff.plan, DiffPlan::Reset);
                if is_reset {
                    slot.parent = Some(parent);
                    for e in slot.rows.drain(..) {
                        commands.entity(e).try_despawn();
                    }
                    for item in &diff.items {
                        let e = commands
                            .spawn_scene(template(item))
                            .insert((ChildOf(parent), DiffData(item.clone())))
                            .id();
                        slot.rows.push(e);
                    }
                    splice_after_anchor(&mut commands, parent, anchor, &slot.rows);
                    continue;
                }

                let DiffPlan::Edit(ref ops) = diff.plan else {
                    continue;
                };

                let mut old: Vec<Option<Entity>> = slot.rows.drain(..).map(Some).collect();
                let mut next: Vec<Option<Entity>> = vec![None; diff.items.len()];
                let mut order_changed = false;
                for &op in ops {
                    match op {
                        DiffOp::Remove { old_index } => {
                            if let Some(e) = old[old_index].take() {
                                commands.entity(e).try_despawn();
                            }
                        }
                        DiffOp::Move {
                            old_index,
                            new_index,
                        } => {
                            next[new_index] = old[old_index].take();
                            order_changed = true;
                        }
                        DiffOp::Insert { new_index } => {
                            let item = &diff.items[new_index];
                            let e = commands
                                .spawn_scene(template(item))
                                .insert((ChildOf(parent), DiffData(item.clone())))
                                .id();
                            next[new_index] = Some(e);
                            order_changed = true;
                        }
                        DiffOp::Update { .. } => {}
                    }
                }

                // Place LIS survivors in order
                let mut unmoved = old.into_iter().flatten();
                for entry in &mut next {
                    if entry.is_none() {
                        *entry = unmoved.next();
                    }
                }

                slot.rows = next.into_iter().flatten().collect();

                for &op in ops {
                    if let DiffOp::Update { new_index } = op {
                        commands
                            .entity(slot.rows[new_index])
                            .try_insert(DiffData(diff.items[new_index].clone()));
                    }
                }

                if order_changed {
                    splice_after_anchor(&mut commands, parent, anchor, &slot.rows);
                }
            }
        },
    )
}

fn splice_after_anchor(commands: &mut Commands, parent: Entity, anchor: Entity, rows: &[Entity]) {
    if rows.is_empty() {
        return;
    }
    let rows: Box<[Entity]> = rows.into();
    commands.queue(move |world: &mut World| {
        let Ok(mut parent) = world.get_entity_mut(parent) else {
            return;
        };
        let Some(children) = parent.get::<Children>() else {
            return;
        };
        let Some(anchor_pos) = children.iter().position(|e| e == anchor) else {
            return;
        };

        let row_rank: EntityHashMap<usize> = rows
            .iter()
            .enumerate()
            .map(|(i, &e)| (e, i + 1))
            .collect();

        let sort_key = |index: usize, entity: Entity| -> (usize, usize) {
            match row_rank.get(&entity) {
                Some(&rank) => (anchor_pos, rank),
                None => (index, 0),
            }
        };

        if children
            .iter()
            .enumerate()
            .map(|(i, e)| sort_key(i, e))
            .is_sorted()
        {
            return;
        }

        let keys: EntityHashMap<(usize, usize)> = children
            .iter()
            .enumerate()
            .map(|(i, e)| (e, sort_key(i, e)))
            .collect();
        if let Some(mut children) = parent.get_mut::<Children>() {
            children.sort_by_key(|e| keys.get(e).copied().unwrap_or((usize::MAX, 0)));
        }
    });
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
