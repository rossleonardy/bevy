pub mod algorithms;
pub mod operators;

pub use algorithms::*;
pub use operators::*;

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
    world::{CommandQueue, DeferredWorld},
};
use bevy_log::warn_once;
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

pub trait DiffHandler<T: DiffItem>: Send + Sync + 'static {
    fn insert(&mut self, item: &T, world: &World, commands: &mut Commands) -> Entity;

    fn update(
        &mut self,
        _entity: Entity,
        _old: &T,
        _new: &T,
        _world: &World,
        _commands: &mut Commands,
    ) -> Option<Entity> {
        None
    }

    fn remove(&mut self, entity: Entity, _world: &World, commands: &mut Commands) {
        commands.entity(entity).try_despawn();
    }

    fn moved(
        &mut self,
        _entity: Entity,
        _old_index: usize,
        _new_index: usize,
        _world: &World,
        _commands: &mut Commands,
    ) {
    }
}

struct SceneHandler<F, S> {
    template: F,
    _scene: PhantomData<fn() -> S>,
}

impl<T, S, F> DiffHandler<T> for SceneHandler<F, S>
where
    T: DiffItem,
    S: Scene,
    F: FnMut(&T) -> S + Send + Sync + 'static,
{
    fn insert(&mut self, item: &T, _world: &World, commands: &mut Commands) -> Entity {
        commands.spawn_scene((self.template)(item)).id()
    }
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

    pub fn clear(&mut self) {
        self.initialized = false;
        self.rows.clear();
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
    template: F,
) -> impl System<In = In<DiffOutput<T>>, Out = ()>
where
    M: Component,
    R: Relationship,
    <R::RelationshipTarget as RelationshipTarget>::Collection: OrderedRelationshipSourceCollection,
    T: DiffItem,
    S: Scene,
    F: FnMut(&T) -> S + Send + Sync + 'static,
{
    apply_diff_related_with::<M, R, T, _>(SceneHandler {
        template,
        _scene: PhantomData,
    })
}

pub fn apply_diff_with<M, T, H>(
    handler: H,
) -> impl System<In = In<DiffOutput<T>>, Out = ()>
where
    M: Component,
    T: DiffItem,
    H: DiffHandler<T>,
{
    apply_diff_related_with::<M, ChildOf, T, H>(handler)
}

pub fn apply_diff_related_with<M, R, T, H>(
    mut handler: H,
) -> impl System<In = In<DiffOutput<T>>, Out = ()>
where
    M: Component,
    R: Relationship,
    <R::RelationshipTarget as RelationshipTarget>::Collection: OrderedRelationshipSourceCollection,
    T: DiffItem,
    H: DiffHandler<T>,
{
    let mut slot_query: Option<QueryState<(Entity, Option<&R>), With<M>>> = None;

    IntoSystem::into_system(move |In(diff): In<DiffOutput<T>>, world: &mut World| {
        let query = slot_query.get_or_insert_with(|| world.query_filtered());
        let anchors: Vec<(Entity, Option<Entity>)> = query
            .iter(world)
            .map(|(anchor, rel)| (anchor, rel.map(Relationship::get)))
            .collect();

        for (anchor, target_opt) in anchors {
            let Some(mut slot_comp) = world.get_mut::<DiffSlot<R>>(anchor) else {
                continue;
            };
            let mut initialized = slot_comp.initialized;
            let mut rows = core::mem::take(&mut slot_comp.rows);

            let Some(target) = target_opt else {
                if initialized {
                    initialized = false;
                    let mut queue = CommandQueue::default();
                    {
                        let mut commands = Commands::new(&mut queue, world);
                        for e in rows.drain(..) {
                            handler.remove(e, world, &mut commands);
                        }
                    }
                    if let Some(mut slot_comp) = world.get_mut::<DiffSlot<R>>(anchor) {
                        slot_comp.initialized = initialized;
                        slot_comp.rows = rows;
                    }
                    queue.apply(world);
                } else {
                    if let Some(mut slot_comp) = world.get_mut::<DiffSlot<R>>(anchor) {
                        slot_comp.rows = rows;
                    }
                    warn_once!(
                        "DiffSlot entity {anchor} has no relationship target; \
                         relate DiffSlot to the target container."
                    );
                }
                continue;
            };

            let reparented = rows
                .first()
                .and_then(|&e| world.get::<R>(e))
                .is_some_and(|r| r.get() != target);

            let is_reset = !initialized || reparented || matches!(diff.plan, DiffPlan::Reset);
            if !is_reset && !matches!(diff.plan, DiffPlan::Edit(_)) {
                if let Some(mut slot_comp) = world.get_mut::<DiffSlot<R>>(anchor) {
                    slot_comp.rows = rows;
                }
                continue;
            }

            let mut queue = CommandQueue::default();
            let mut in_place_updates: Vec<(Entity, T)> = Vec::new();
            {
                let mut commands = Commands::new(&mut queue, world);
                if is_reset {
                    initialized = true;
                    for e in rows.drain(..) {
                        handler.remove(e, world, &mut commands);
                    }
                    for item in &diff.items {
                        let e = handler.insert(item, world, &mut commands);
                        commands
                            .entity(e)
                            .insert((R::from(target), DiffData(item.clone())));
                        rows.push(e);
                    }
                    splice_after_anchor::<R>(&mut commands, target, anchor, &rows);
                } else if let DiffPlan::Edit(ref ops) = diff.plan {
                    let mut old: Vec<Option<Entity>> = rows.drain(..).map(Some).collect();
                    let mut next: Vec<Option<Entity>> = vec![None; diff.items.len()];
                    let mut order_changed = false;
                    for &op in ops {
                        match op {
                            DiffOp::Remove { old_index } => {
                                if let Some(e) = old[old_index].take() {
                                    handler.remove(e, world, &mut commands);
                                }
                            }
                            DiffOp::Move {
                                old_index,
                                new_index,
                            } => {
                                if let Some(e) = old[old_index].take() {
                                    handler.moved(e, old_index, new_index, world, &mut commands);
                                    next[new_index] = Some(e);
                                }
                                order_changed = true;
                            }
                            DiffOp::Insert { new_index } => {
                                let item = &diff.items[new_index];
                                let e = handler.insert(item, world, &mut commands);
                                commands
                                    .entity(e)
                                    .insert((R::from(target), DiffData(item.clone())));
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

                    rows = next.into_iter().flatten().collect();

                    for &op in ops {
                        if let DiffOp::Update { new_index } = op {
                            let entity = rows[new_index];
                            let new_item = &diff.items[new_index];
                            let replacement = if let Some(data) = world.get::<DiffData<T>>(entity) {
                                handler.update(entity, &data.0, new_item, world, &mut commands)
                            } else {
                                None
                            };
                            if let Some(new_entity) = replacement {
                                commands
                                    .entity(new_entity)
                                    .insert((R::from(target), DiffData(new_item.clone())));
                                rows[new_index] = new_entity;
                                order_changed = true;
                            } else {
                                in_place_updates.push((entity, new_item.clone()));
                            }
                        }
                    }

                    if order_changed {
                        splice_after_anchor::<R>(&mut commands, target, anchor, &rows);
                    }
                }
            }

            if let Some(mut slot_comp) = world.get_mut::<DiffSlot<R>>(anchor) {
                slot_comp.initialized = initialized;
                slot_comp.rows = rows;
            }
            for (entity, new_item) in in_place_updates {
                if let Some(mut data) = world.get_mut::<DiffData<T>>(entity) {
                    data.0 = new_item;
                } else if let Ok(mut ent) = world.get_entity_mut(entity) {
                    ent.insert(DiffData(new_item));
                }
            }
            queue.apply(world);
        }
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{format, string::String};
    use bevy_app::{App, TaskPoolPlugin, Update};
    use bevy_asset::AssetPlugin;
    use bevy_platform::collections::HashMap;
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

        let row2 = app.world().get::<DiffSlot>(slot).unwrap().rows()[1];
        app.world_mut().entity_mut(row2).insert(Pinned);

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

        app.world_mut().resource_mut::<ItemsA>().0.clear();
        app.update();
        assert_eq!(
            describe_children(app.world(), container),
            vec!["header", "slot", "footer"]
        );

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
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed >> 33
        };

        let mut prev_entities_by_id: HashMap<u32, Entity> = HashMap::new();

        for step in 0..80 {
            let len = (next_rand() % 16) as usize;
            let mut ids: Vec<u32> = (0..20).collect();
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
        assert_eq!(
            members.collection(),
            &[header, slot, rows[0], rows[1], footer]
        );

        app.world_mut().resource_mut::<ItemsA>().0 = vec![Item::new(2, "b"), Item::new(1, "a")];
        app.update();
        let members = app.world().get::<Members>(group).unwrap();
        let rows = app.world().get::<DiffSlot<MemberOf>>(slot).unwrap().rows();
        assert_eq!(
            members.collection(),
            &[header, slot, rows[0], rows[1], footer]
        );

        app.world_mut().despawn(slot);
        app.world_mut().flush();
        let members = app.world().get::<Members>(group).unwrap();
        assert_eq!(members.collection(), &[header, footer]);
    }

    #[test]
    fn custom_handler_replaces_updates_and_tracks_moves() {
        #[derive(Clone, Debug, PartialEq, Eq)]
        struct Card {
            id: u32,
            version: u32,
            value: u32,
        }

        impl DiffItem for Card {
            type Id = u32;
            fn id(&self) -> &u32 {
                &self.id
            }
            fn content_eq(&self, other: &Self) -> bool {
                self.version == other.version && self.value == other.value
            }
        }

        #[derive(Component)]
        struct MovedMarker;

        struct CardHandler;

        impl DiffHandler<Card> for CardHandler {
            fn insert(&mut self, card: &Card, _world: &World, commands: &mut Commands) -> Entity {
                let name = format!("card-{}-v{}-{}", card.id, card.version, card.value);
                commands.spawn_scene(bsn! { Name(name) }).id()
            }

            fn update(
                &mut self,
                entity: Entity,
                old: &Card,
                new: &Card,
                world: &World,
                commands: &mut Commands,
            ) -> Option<Entity> {
                if old.version != new.version {
                    self.remove(entity, world, commands);
                    Some(self.insert(new, world, commands))
                } else {
                    let prev_name = world.get::<Name>(entity).map(Name::as_str).unwrap_or("");
                    let next_name = format!("{prev_name}->{}", new.value);
                    commands.entity(entity).insert(Name::new(next_name));
                    None
                }
            }

            fn moved(
                &mut self,
                entity: Entity,
                _old_index: usize,
                _new_index: usize,
                _world: &World,
                commands: &mut Commands,
            ) {
                commands.entity(entity).insert(MovedMarker);
            }
        }

        #[derive(Resource, Default)]
        struct Cards(Vec<Card>);

        #[derive(Component, Default, Clone)]
        #[require(DiffSlot)]
        struct CardSlot;

        let mut app = App::new();
        app.add_plugins((TaskPoolPlugin::default(), AssetPlugin::default(), ScenePlugin))
            .init_resource::<Cards>()
            .add_systems(
                Update,
                from_resource(|c: &Cards| c.0.clone())
                    .pipe(run_diff)
                    .pipe(apply_diff_with::<CardSlot, _, _>(CardHandler)),
            );

        let container = app.world_mut().spawn_empty().id();
        let slot = app.world_mut().spawn((CardSlot, ChildOf(container))).id();

        app.world_mut().resource_mut::<Cards>().0 = vec![
            Card { id: 1, version: 1, value: 10 },
            Card { id: 2, version: 1, value: 20 },
            Card { id: 3, version: 1, value: 30 },
        ];
        app.update();
        let initial_rows = app.world().get::<DiffSlot>(slot).unwrap().rows().to_vec();

        // Update id=1 value in-place, replace id=2 (version bump), move id=3 to front
        app.world_mut().resource_mut::<Cards>().0 = vec![
            Card { id: 3, version: 1, value: 30 },
            Card { id: 1, version: 1, value: 11 },
            Card { id: 2, version: 2, value: 20 },
        ];
        app.update();
        let next_rows = app.world().get::<DiffSlot>(slot).unwrap().rows().to_vec();

        assert_eq!(next_rows[0], initial_rows[2]);
        assert!(app.world().entity(next_rows[0]).contains::<MovedMarker>());
        assert_eq!(next_rows[1], initial_rows[0]);
        assert_ne!(next_rows[2], initial_rows[1]);
        assert!(app.world().get_entity(initial_rows[1]).is_err());
        assert_eq!(app.world().get::<DiffData<Card>>(next_rows[1]).unwrap().value, 11);
        assert_eq!(
            app.world().get::<Name>(next_rows[1]).unwrap().as_str(),
            "card-1-v1-10->11"
        );
        assert_eq!(
            app.world().get::<Name>(next_rows[2]).unwrap().as_str(),
            "card-2-v2-20"
        );
        assert_eq!(
            app.world().get::<Children>(container).unwrap().iter().collect::<Vec<_>>(),
            vec![slot, next_rows[0], next_rows[1], next_rows[2]]
        );
    }
}
