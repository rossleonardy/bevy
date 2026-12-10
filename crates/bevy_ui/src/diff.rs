use alloc::{boxed::Box, vec, vec::Vec};
use bevy_derive::{Deref, DerefMut};
use bevy_ecs::{
    entity::EntityHashSet,
    lifecycle::HookContext,
    prelude::*,
    relationship::{
        OrderedRelationshipSourceCollection, Relationship, RelationshipSourceCollection,
        RelationshipTarget,
    },
    world::DeferredWorld,
};
use bevy_log::warn_once;
use bevy_platform::collections::HashMap;
use bevy_scene::prelude::*;
use core::{hash::Hash, marker::PhantomData};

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

#[derive(Component, Debug)]
#[component(on_discard = cleanup_diff_slot::<R>)]
pub struct DiffSlot<R: Relationship = ChildOf> {
    initialized: bool,
    rows: Vec<Entity>,
    _rel: PhantomData<fn() -> R>,
}

impl<R: Relationship> Default for DiffSlot<R> {
    fn default() -> Self {
        Self {
            initialized: false,
            rows: Vec::new(),
            _rel: PhantomData,
        }
    }
}

impl<R: Relationship> Clone for DiffSlot<R> {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl<R: Relationship> DiffSlot<R> {
    pub fn rows(&self) -> &[Entity] {
        &self.rows
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }
}

fn cleanup_diff_slot<R: Relationship>(mut world: DeferredWorld, context: HookContext) {
    let rows: Vec<Entity> = world
        .get::<DiffSlot<R>>(context.entity)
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
    template: F,
) -> impl System<In = In<DiffOutput<T>>, Out = ()>
where
    M: Component,
    T: DiffItem,
    S: Scene,
    F: FnMut(&T) -> S + Send + Sync + 'static,
{
    apply_diff_related::<M, ChildOf, T, S, F>(template)
}

pub fn apply_diff_related<M, R, T, S, F>(
    mut template: F,
) -> impl System<In = In<DiffOutput<T>>, Out = ()>
where
    M: Component,
    R: Relationship,
    <R::RelationshipTarget as RelationshipTarget>::Collection: OrderedRelationshipSourceCollection,
    T: DiffItem,
    S: Scene,
    F: FnMut(&T) -> S + Send + Sync + 'static,
{
    IntoSystem::into_system(
        move |In(diff): In<DiffOutput<T>>,
              mut slots: Query<(Entity, Option<&R>, &mut DiffSlot<R>), With<M>>,
              rels: Query<&R>,
              mut diff_data: Query<&mut DiffData<T>>,
              mut commands: Commands| {
            for (anchor, rel, mut slot) in &mut slots {
                let Some(target) = rel.map(Relationship::get) else {
                    if slot.initialized {
                        slot.initialized = false;
                        for e in slot.rows.drain(..) {
                            commands.entity(e).try_despawn();
                        }
                    } else {
                        warn_once!(
                            "DiffSlot entity {anchor} has no relationship target; \
                             relate DiffSlot to the target container."
                        );
                    }
                    continue;
                };

                let reparented = slot
                    .rows
                    .first()
                    .and_then(|&e| rels.get(e).ok())
                    .is_some_and(|r| r.get() != target);

                let is_reset =
                    !slot.initialized || reparented || matches!(diff.plan, DiffPlan::Reset);
                if is_reset {
                    slot.initialized = true;
                    for e in slot.rows.drain(..) {
                        commands.entity(e).try_despawn();
                    }
                    for item in &diff.items {
                        let e = commands
                            .spawn_scene(template(item))
                            .insert((R::from(target), DiffData(item.clone())))
                            .id();
                        slot.rows.push(e);
                    }
                    splice_after_anchor::<R>(&mut commands, target, anchor, &slot.rows);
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
                                .insert((R::from(target), DiffData(item.clone())))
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
                        let entity = slot.rows[new_index];
                        let item = diff.items[new_index].clone();
                        if let Ok(mut data) = diff_data.get_mut(entity) {
                            data.0 = item;
                        } else {
                            commands.entity(entity).try_insert(DiffData(item));
                        }
                    }
                }

                if order_changed {
                    splice_after_anchor::<R>(&mut commands, target, anchor, &slot.rows);
                }
            }
        },
    )
}

fn splice_after_anchor<R>(commands: &mut Commands, target: Entity, anchor: Entity, rows: &[Entity])
where
    R: Relationship,
    <R::RelationshipTarget as RelationshipTarget>::Collection: OrderedRelationshipSourceCollection,
{
    if rows.is_empty() {
        return;
    }
    let rows: Box<[Entity]> = rows.into();
    commands.queue(move |world: &mut World| {
        let Ok(mut target_ent) = world.get_entity_mut(target) else {
            return;
        };
        let Some(rel_target) = target_ent.get::<R::RelationshipTarget>() else {
            return;
        };
        let collection = rel_target.collection();
        let Some(anchor_pos) = collection.iter().position(|e| e == anchor) else {
            return;
        };

        let start = anchor_pos + 1;
        if collection.len() >= start + rows.len()
            && collection
                .iter()
                .skip(start)
                .take(rows.len())
                .eq(rows.iter().copied())
        {
            return;
        }

        let mut managed = EntityHashSet::with_capacity(rows.len());
        managed.extend(rows.iter().copied());

        let mut present_managed = EntityHashSet::with_capacity(rows.len());
        for child in collection.iter() {
            if managed.contains(&child) {
                present_managed.insert(child);
            }
        }

        let mut reordered = Vec::with_capacity(collection.len());
        for child in collection.iter().take(start) {
            if !managed.contains(&child) {
                reordered.push(child);
            }
        }
        for &row in rows.iter() {
            if present_managed.remove(row) {
                reordered.push(row);
            }
        }
        for child in collection.iter().skip(start) {
            if !managed.contains(&child) {
                reordered.push(child);
            }
        }

        if let Some(mut rel_target) = target_ent.get_mut::<R::RelationshipTarget>() {
            let collection = rel_target.collection_mut_risky();
            collection.clear();
            collection.extend_from_iter(reordered);
        }
    });
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{format, string::String};
    use bevy_app::{App, TaskPoolPlugin, Update};
    use bevy_asset::AssetPlugin;
    use bevy_scene::ScenePlugin;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Item {
        id: u32,
        label: String,
    }

    impl Item {
        fn new(id: u32, label: &str) -> Self {
            Self {
                id,
                label: label.into(),
            }
        }
    }

    impl DiffItem for Item {
        type Id = u32;

        fn id(&self) -> &Self::Id {
            &self.id
        }

        fn content_eq(&self, other: &Self) -> bool {
            self.label == other.label
        }
    }

    #[derive(Resource, Default)]
    struct ItemsA(Vec<Item>);

    #[derive(Resource, Default)]
    struct ItemsB(Vec<Item>);

    #[derive(Component, Default, Clone)]
    #[require(DiffSlot)]
    struct SlotA;

    #[derive(Component, Default, Clone)]
    #[require(DiffSlot)]
    struct SlotB;

    #[derive(Component, Debug, PartialEq, Eq)]
    struct Tag(&'static str);

    #[derive(Component)]
    struct Pinned;

    fn item_scene(item: &Item) -> impl Scene + use<> {
        let name = format!("item-{}", item.id);
        bsn! {
            Name(name)
        }
    }

    fn test_app() -> App {
        let mut app = App::new();
        app.add_plugins((TaskPoolPlugin::default(), AssetPlugin::default(), ScenePlugin))
            .init_resource::<ItemsA>()
            .init_resource::<ItemsB>()
            .add_systems(
                Update,
                (
                    (|items: Res<ItemsA>| items.0.clone())
                        .pipe(run_diff)
                        .pipe(apply_diff::<SlotA, _, _, _>(item_scene)),
                    (|items: Res<ItemsB>| items.0.clone())
                        .pipe(run_diff)
                        .pipe(apply_diff::<SlotB, _, _, _>(item_scene)),
                ),
            );
        app
    }

    fn describe_children(world: &World, parent: Entity) -> Vec<String> {
        world
            .get::<Children>(parent)
            .map(|children| {
                children
                    .iter()
                    .map(|e| {
                        if let Some(tag) = world.get::<Tag>(e) {
                            tag.0.into()
                        } else if let Some(data) = world.get::<DiffData<Item>>(e) {
                            format!("{}:{}", data.id, data.label)
                        } else if world.get::<DiffSlot>(e).is_some() {
                            "slot".into()
                        } else {
                            "other".into()
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn preserves_static_header_and_footer_across_all_diff_ops() {
        let mut app = test_app();
        let container = app.world_mut().spawn_empty().id();
        app.world_mut().spawn((Tag("header"), ChildOf(container)));
        let slot = app.world_mut().spawn((SlotA, ChildOf(container))).id();
        app.world_mut().spawn((Tag("footer"), ChildOf(container)));

        // Initial populate
        app.world_mut().resource_mut::<ItemsA>().0 = vec![
            Item::new(1, "a"),
            Item::new(2, "b"),
            Item::new(3, "c"),
        ];
        app.update();
        assert_eq!(
            describe_children(app.world(), container),
            vec!["header", "slot", "1:a", "2:b", "3:c", "footer"]
        );

        // Mark row 2 with custom local state to confirm identity is preserved across move/update
        let row2 = app.world().get::<DiffSlot>(slot).unwrap().rows()[1];
        app.world_mut().entity_mut(row2).insert(Pinned);

        // Reorder + update + insert + remove simultaneously
        app.world_mut().resource_mut::<ItemsA>().0 = vec![
            Item::new(3, "c"),
            Item::new(4, "d"),
            Item::new(2, "B"),
        ];
        app.update();
        assert_eq!(
            describe_children(app.world(), container),
            vec!["header", "slot", "3:c", "4:d", "2:B", "footer"]
        );
        let new_row2 = app.world().get::<DiffSlot>(slot).unwrap().rows()[2];
        assert_eq!(new_row2, row2);
        assert!(app.world().entity(row2).contains::<Pinned>());

        // Empty list
        app.world_mut().resource_mut::<ItemsA>().0.clear();
        app.update();
        assert_eq!(
            describe_children(app.world(), container),
            vec!["header", "slot", "footer"]
        );

        // Refill after empty
        app.world_mut().resource_mut::<ItemsA>().0 = vec![Item::new(9, "z")];
        app.update();
        assert_eq!(
            describe_children(app.world(), container),
            vec!["header", "slot", "9:z", "footer"]
        );
    }

    #[test]
    fn multiple_slots_in_one_container_stay_isolated() {
        let mut app = test_app();
        let container = app.world_mut().spawn_empty().id();
        app.world_mut().spawn((Tag("header"), ChildOf(container)));
        app.world_mut().spawn((SlotA, ChildOf(container)));
        app.world_mut().spawn((Tag("divider"), ChildOf(container)));
        app.world_mut().spawn((SlotB, ChildOf(container)));
        app.world_mut().spawn((Tag("footer"), ChildOf(container)));

        app.world_mut().resource_mut::<ItemsA>().0 = vec![Item::new(1, "a1"), Item::new(2, "a2")];
        app.world_mut().resource_mut::<ItemsB>().0 = vec![Item::new(10, "b1")];
        app.update();
        assert_eq!(
            describe_children(app.world(), container),
            vec!["header", "slot", "1:a1", "2:a2", "divider", "slot", "10:b1", "footer"]
        );

        // Reorder A and insert into B
        app.world_mut().resource_mut::<ItemsA>().0 = vec![Item::new(2, "a2"), Item::new(1, "a1")];
        app.world_mut().resource_mut::<ItemsB>().0 =
            vec![Item::new(11, "b2"), Item::new(10, "b1")];
        app.update();
        assert_eq!(
            describe_children(app.world(), container),
            vec![
                "header", "slot", "2:a2", "1:a1", "divider", "slot", "11:b2", "10:b1", "footer"
            ]
        );
    }

    #[test]
    fn despawning_slot_cleans_up_its_rows_only() {
        let mut app = test_app();
        let container = app.world_mut().spawn_empty().id();
        app.world_mut().spawn((Tag("header"), ChildOf(container)));
        let slot_a = app.world_mut().spawn((SlotA, ChildOf(container))).id();
        app.world_mut().spawn((Tag("footer"), ChildOf(container)));

        app.world_mut().resource_mut::<ItemsA>().0 = vec![Item::new(1, "a"), Item::new(2, "b")];
        app.update();
        assert_eq!(
            describe_children(app.world(), container),
            vec!["header", "slot", "1:a", "2:b", "footer"]
        );

        app.world_mut().despawn(slot_a);
        app.world_mut().flush();
        assert_eq!(
            describe_children(app.world(), container),
            vec!["header", "footer"]
        );
    }

    #[test]
    fn late_spawned_second_slot_populates_even_when_unchanged() {
        let mut app = test_app();
        let c1 = app.world_mut().spawn_empty().id();
        app.world_mut().spawn((SlotA, ChildOf(c1)));

        app.world_mut().resource_mut::<ItemsA>().0 = vec![Item::new(1, "a"), Item::new(2, "b")];
        app.update();
        assert_eq!(describe_children(app.world(), c1), vec!["slot", "1:a", "2:b"]);

        // Spawn a second container with SlotA while ItemsA is unchanged
        let c2 = app.world_mut().spawn_empty().id();
        app.world_mut().spawn((Tag("h"), ChildOf(c2)));
        app.world_mut().spawn((SlotA, ChildOf(c2)));
        app.world_mut().spawn((Tag("f"), ChildOf(c2)));
        app.update();

        assert_eq!(
            describe_children(app.world(), c2),
            vec!["h", "slot", "1:a", "2:b", "f"]
        );
    }

    #[test]
    fn reparenting_slot_moves_rows_to_new_container() {
        let mut app = test_app();
        let c1 = app.world_mut().spawn_empty().id();
        let c2 = app.world_mut().spawn_empty().id();
        let slot = app.world_mut().spawn((SlotA, ChildOf(c1))).id();
        app.world_mut().spawn((Tag("f"), ChildOf(c2)));

        app.world_mut().resource_mut::<ItemsA>().0 = vec![Item::new(1, "a")];
        app.update();
        assert_eq!(describe_children(app.world(), c1), vec!["slot", "1:a"]);

        // Reparent slot to c2 (insert before footer by setting ChildOf; splice places row after slot)
        app.world_mut().entity_mut(slot).insert(ChildOf(c2));
        app.update();
        assert!(describe_children(app.world(), c1).is_empty());
        assert_eq!(describe_children(app.world(), c2), vec!["f", "slot", "1:a"]);
    }

    #[test]
    fn randomized_transitions_match_expected_order_and_data() {
        let mut app = test_app();
        let container = app.world_mut().spawn_empty().id();
        app.world_mut().spawn((Tag("header"), ChildOf(container)));
        let slot = app.world_mut().spawn((SlotA, ChildOf(container))).id();
        app.world_mut().spawn((Tag("footer"), ChildOf(container)));

        let mut seed: u64 = 0x1234_5678_9abc_def0;
        let mut next_rand = || -> u64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed >> 33
        };

        let mut prev_entities_by_id: HashMap<u32, Entity> = HashMap::new();

        for step in 0..80 {
            let len = (next_rand() % 16) as usize;
            let mut ids: Vec<u32> = (0..20).collect();
            // Fisher-Yates shuffle
            for i in (1..ids.len()).rev() {
                let j = (next_rand() as usize) % (i + 1);
                ids.swap(i, j);
            }
            ids.truncate(len);

            let items: Vec<Item> = ids
                .into_iter()
                .map(|id| Item::new(id, &format!("v{}", (next_rand() % 4) + (step % 2))))
                .collect();

            app.world_mut().resource_mut::<ItemsA>().0 = items.clone();
            app.update();

            let mut expected = vec![String::from("header"), String::from("slot")];
            for item in &items {
                expected.push(format!("{}:{}", item.id, item.label));
            }
            expected.push(String::from("footer"));
            assert_eq!(describe_children(app.world(), container), expected);

            // Verify surviving items kept their exact entity IDs
            let rows = app.world().get::<DiffSlot>(slot).unwrap().rows();
            assert_eq!(rows.len(), items.len());
            let mut cur_entities_by_id = HashMap::new();
            for (item, &entity) in items.iter().zip(rows.iter()) {
                if let Some(&prev_entity) = prev_entities_by_id.get(&item.id) {
                    assert_eq!(entity, prev_entity, "survivor entity should be preserved");
                }
                cur_entities_by_id.insert(item.id, entity);
            }
            prev_entities_by_id = cur_entities_by_id;
        }
    }

    #[derive(Component)]
    #[relationship(relationship_target = Members)]
    struct MemberOf(Entity);

    #[derive(Component)]
    #[relationship_target(relationship = MemberOf)]
    struct Members(Vec<Entity>);

    #[derive(Component, Default, Clone)]
    #[require(DiffSlot<MemberOf>)]
    struct CustomSlot;

    #[test]
    fn custom_relationship_slot_splices_and_cleans_up() {
        let mut app = App::new();
        app.add_plugins((TaskPoolPlugin::default(), AssetPlugin::default(), ScenePlugin))
            .init_resource::<ItemsA>()
            .add_systems(
                Update,
                (|items: Res<ItemsA>| items.0.clone())
                    .pipe(run_diff)
                    .pipe(apply_diff_related::<CustomSlot, MemberOf, _, _, _>(
                        item_scene,
                    )),
            );

        let group = app.world_mut().spawn_empty().id();
        let header = app.world_mut().spawn((Tag("h"), MemberOf(group))).id();
        let slot = app.world_mut().spawn((CustomSlot, MemberOf(group))).id();
        let footer = app.world_mut().spawn((Tag("f"), MemberOf(group))).id();

        app.world_mut().resource_mut::<ItemsA>().0 = vec![Item::new(1, "a"), Item::new(2, "b")];
        app.update();

        let members = app.world().get::<Members>(group).unwrap();
        let rows = app.world().get::<DiffSlot<MemberOf>>(slot).unwrap().rows();
        assert_eq!(members.collection(), &[header, slot, rows[0], rows[1], footer]);

        app.world_mut().resource_mut::<ItemsA>().0 = vec![Item::new(2, "b"), Item::new(1, "a")];
        app.update();
        let members = app.world().get::<Members>(group).unwrap();
        let rows = app.world().get::<DiffSlot<MemberOf>>(slot).unwrap().rows();
        assert_eq!(members.collection(), &[header, slot, rows[0], rows[1], footer]);

        app.world_mut().despawn(slot);
        app.world_mut().flush();
        let members = app.world().get::<Members>(group).unwrap();
        assert_eq!(members.collection(), &[header, footer]);
    }
}
