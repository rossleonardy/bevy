//! Keeping the details panel in sync with the selected entity.

use alloc::{
    boxed::Box,
    string::{String, ToString},
    vec::Vec,
};

use bevy_app::{Propagate, PropagateOver};
use bevy_color::Srgba;
use bevy_dev_tools::inspection::{
    component_inspection::{ComponentDetailLevel, ComponentInspectionSettings},
    entity_inspection::EntityInspectionSettings,
    extension_methods::WorldInspectionExtensionTrait,
};
use bevy_ecs::{
    change_detection::ComponentTicks,
    component::{Component, ComponentId, ComponentInfo},
    entity::Entity,
    hierarchy::{ChildOf, Children},
    query::{Added, With},
    reflect::{AppTypeRegistry, ReflectComponent},
    resource::IsResource,
    schedule::{IntoScheduleConfigs, ScheduleConfigs, SystemSet},
    system::{Commands, IntoSystem, Query, Res, ResMut, ScheduleSystem},
    world::World,
};
use bevy_feathers::{
    constants::{fonts, size},
    controls::FeathersDisclosureToggle,
    display::caption,
    font_styles::InheritableFont,
    theme::{
        InheritableThemeTextColor, SurfaceLevel, ThemeBackgroundColor, ThemeBorderColor,
        ThemeContext, ThemeTextColor, ThemedText,
    },
    tokens,
};
use bevy_input_focus::InputFocus;
use bevy_platform::collections::HashSet;
use bevy_reflect::PartialReflect;
use bevy_scene::{bsn, on, CommandsSceneExt, Scene};
use bevy_text::{FontSourceTemplate, FontStyle, FontWeight, LineBreak, TextFont, TextLayout};
use bevy_time::{Real, Time};
use bevy_ui::{
    diff::{apply_diff_with, run_diff, DiffData, DiffHandler, DiffItem},
    px,
    widget::Text,
    AlignItems, BoxShadow, Checked, Display, FlexDirection, JustifyContent, Node, Overflow, UiRect,
};

use bevy_utils::memory_size::MemorySize;

use super::{
    annotations::FieldAnnotations,
    edit::same_value,
    entity_section::prepend_entity_section,
    inspector_details_toggled,
    rows::{apply_value, descendant_with, spawn_fields, uses_segments},
    store_column_splits,
    ticks::{
        show_bar, spawn_ticks_row, sync_details_ticks_text, update_written_by_app,
        InspectorDetailsTicks, UNWRITTEN_BAR, WRITE_BAR_WIDTH,
    },
    walk::field_entries,
    ComponentDetails, ComponentKey, DetailsCardRefs, DetailsCollapsed, DetailsColumnSplits,
    DetailsPanelSync, DetailsSlot, DetailsSyncState, EmptyState, FieldEntry, FieldValue,
    InspectorDetailsBody, InspectorDetailsComponent, InspectorDetailsFields, CARD_PADDING,
    CARD_RADIUS,
};
use crate::{
    column_split::ColumnSplit, details_panel_visible, entity_tree::InspectorUi, sync_when_shown,
    InspectableEntity, InspectorSelection, InspectorSource,
};

/// System set containing the details panel synchronization pipeline.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct DetailsPanelSyncSystems;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum DetailsItemId {
    Empty(EmptyState),
    Component(ComponentKey),
}

#[derive(Debug, Clone)]
pub(crate) struct ComponentCardData {
    pub(crate) target: InspectableEntity,
    pub(crate) details: ComponentDetails,
    pub(crate) expanded: bool,
    written: bool,
    force_replace: bool,
    revert_revision: u64,
}

#[derive(Debug, Clone)]
pub(crate) enum DetailsItemKind {
    Empty(EmptyState),
    Component(ComponentCardData),
}

#[derive(Debug, Clone)]
pub(crate) struct DetailsItem {
    id: DetailsItemId,
    pub(crate) kind: DetailsItemKind,
}

fn same_row_layout(a: &FieldEntry, b: &FieldEntry) -> bool {
    a.path == b.path
        && a.label == b.label
        && a.depth == b.depth
        && a.value.kind() == b.value.kind()
        && a.limit == b.limit
        && a.annotations == b.annotations
        && a.unit_enum == b.unit_enum
}

fn same_fields_layout(a: &[FieldEntry], b: &[FieldEntry]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_row_layout(x, y))
}

fn ticks_pair(ticks: Option<ComponentTicks>) -> Option<(bevy_ecs::change_detection::Tick, bevy_ecs::change_detection::Tick)> {
    ticks.map(|t| (t.added, t.changed))
}

impl DiffItem for DetailsItem {
    type Id = DetailsItemId;

    fn id(&self) -> &Self::Id {
        &self.id
    }

    fn content_eq(&self, other: &Self) -> bool {
        match (&self.kind, &other.kind) {
            (DetailsItemKind::Empty(a), DetailsItemKind::Empty(b)) => a == b,
            (DetailsItemKind::Component(old), DetailsItemKind::Component(new)) => {
                !new.force_replace
                    && old.revert_revision == new.revert_revision
                    && old.target == new.target
                    && old.expanded == new.expanded
                    && old.written == new.written
                    && ticks_pair(old.details.ticks) == ticks_pair(new.details.ticks)
                    && old.details.name == new.details.name
                    && old.details.memory == new.details.memory
                    && (!old.expanded || same_fields_layout(&old.details.fields, &new.details.fields))
                    && old.details.fields.len() == new.details.fields.len()
                    && old
                        .details
                        .fields
                        .iter()
                        .zip(&new.details.fields)
                        .all(|(a, b)| a.path == b.path && same_value(&a.value, &b.value))
            }
            _ => false,
        }
    }
}

struct DetailsCardHandler;

impl DetailsCardHandler {
    fn spawn_item(
        &self,
        item: &DetailsItem,
        changed_indices: Vec<usize>,
        commands: &mut Commands,
    ) -> Entity {
        let group = commands.spawn_scene(details_item_scene(item)).id();
        if let DetailsItemKind::Component(card) = &item.kind {
            let card = card.clone();
            commands.queue(move |world: &mut World| {
                populate_group(world, group, &card, &changed_indices);
            });
        }
        group
    }
}

impl DiffHandler<DetailsItem> for DetailsCardHandler {
    fn insert(&mut self, item: &DetailsItem, _world: &World, commands: &mut Commands) -> Entity {
        self.spawn_item(item, Vec::new(), commands)
    }

    fn update(
        &mut self,
        group: Entity,
        old: &DetailsItem,
        new: &DetailsItem,
        world: &World,
        commands: &mut Commands,
    ) -> Option<Entity> {
        let (DetailsItemKind::Component(old_card), DetailsItemKind::Component(new_card)) =
            (&old.kind, &new.kind)
        else {
            return None;
        };

        let same_layout = same_fields_layout(&old_card.details.fields, &new_card.details.fields);
        let non_segmented_variant_changed = old_card.expanded
            && new_card.expanded
            && same_layout
            && old_card
                .details
                .fields
                .iter()
                .zip(&new_card.details.fields)
                .any(|(o, n)| {
                    matches!(n.value, FieldValue::Variant { .. })
                        && !uses_segments(n)
                        && !same_value(&o.value, &n.value)
                });

        let should_respawn = new_card.force_replace
            || old_card.expanded != new_card.expanded
            || (old_card.expanded && old_card.details.ticks.is_some())
                != (new_card.expanded && new_card.details.ticks.is_some())
            || (old_card.expanded && !same_layout)
            || non_segmented_variant_changed;

        if should_respawn {
            let changed_indices = if new_card.written {
                if same_layout {
                    old_card
                        .details
                        .fields
                        .iter()
                        .zip(&new_card.details.fields)
                        .enumerate()
                        .filter_map(|(idx, (o, n))| (!same_value(&o.value, &n.value)).then_some(idx))
                        .collect()
                } else {
                    new_card
                        .details
                        .fields
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, new_entry)| {
                            old_card
                                .details
                                .fields
                                .iter()
                                .find(|old_entry| old_entry.path == new_entry.path)
                                .is_some_and(|old_entry| !same_value(&old_entry.value, &new_entry.value))
                                .then_some(idx)
                        })
                        .collect()
                }
            } else {
                Vec::new()
            };
            self.remove(group, world, commands);
            return Some(self.spawn_item(new, changed_indices, commands));
        }

        let Some(refs) = world.get::<DetailsCardRefs>(group) else {
            return None;
        };

        if ticks_pair(old_card.details.ticks) != ticks_pair(new_card.details.ticks)
            && let (Some(ticks_entity), Some(new_ticks)) = (refs.ticks, new_card.details.ticks)
        {
            commands
                .entity(ticks_entity)
                .insert(InspectorDetailsTicks(new_ticks));
        }

        if old_card.written != new_card.written
            && let Some(header) = refs.header
        {
            let written = new_card.written;
            commands.queue(move |world: &mut World| {
                show_bar(world, header, written);
            });
        }

        if new_card.expanded {
            let revert_all = old_card.revert_revision != new_card.revert_revision;
            let update_bars = old_card.written || new_card.written;
            let mut value_updates: Vec<(Entity, Option<Entity>, FieldValue)> = Vec::new();
            let mut marked_rows: HashSet<Entity> = HashSet::new();

            for field_ref in &refs.fields {
                let Some(new_entry) = new_card.details.fields.get(field_ref.field_index) else {
                    continue;
                };
                let is_changed = old_card
                    .details
                    .fields
                    .get(field_ref.field_index)
                    .is_some_and(|old_entry| !same_value(&old_entry.value, &new_entry.value));
                if is_changed || revert_all {
                    value_updates.push((field_ref.widget, field_ref.text, new_entry.value.clone()));
                }
                if new_card.written
                    && is_changed
                    && let Some(row) = field_ref.row
                {
                    marked_rows.insert(row);
                }
            }

            let bar_updates: Vec<(Entity, bool)> = if update_bars {
                let mut seen_rows: HashSet<Entity> = HashSet::new();
                refs.fields
                    .iter()
                    .filter_map(|field_ref| {
                        let row = field_ref.row?;
                        seen_rows.insert(row).then(|| (row, marked_rows.contains(&row)))
                    })
                    .collect()
            } else {
                Vec::new()
            };

            if !value_updates.is_empty() || !bar_updates.is_empty() {
                commands.queue(move |world: &mut World| {
                    for (entity, text, value) in value_updates {
                        apply_value(world, entity, text, &value);
                    }
                    for (row, marked) in bar_updates {
                        show_bar(world, row, marked);
                    }
                });
            }
        }

        None
    }
}

pub(crate) fn details_panel_sync_systems() -> ScheduleConfigs<ScheduleSystem> {
    (
        details_panel_visible.pipe(sync_when_shown::<InspectorDetailsBody>),
        store_column_splits,
        (
            tick_details_panel_sync,
            ensure_details_slot,
            (
                prepare_details_sync,
                read_details_items
                    .pipe(run_diff)
                    .pipe(apply_diff_with::<DetailsSlot, _, _>(DetailsCardHandler)),
                sync_details_ticks_text,
            )
                .chain()
                .run_if(details_panel_due),
        )
            .chain()
            .run_if(details_panel_visible),
    )
        .chain()
        .in_set(DetailsPanelSyncSystems)
}

fn tick_details_panel_sync(mut sync: ResMut<DetailsPanelSync>, time: Option<Res<Time<Real>>>) {
    let delta = time.map(|t| t.delta()).unwrap_or_default();
    sync.timer.tick(delta);
}

fn ensure_details_slot(
    bodies: Query<(Entity, Option<&Children>), With<InspectorDetailsBody>>,
    slots: Query<(), With<DetailsSlot>>,
    mut commands: Commands,
) {
    for (body, children) in &bodies {
        let has_slot = children.is_some_and(|c| c.iter().any(|child| slots.contains(*child)));
        if !has_slot {
            commands.spawn((DetailsSlot, ChildOf(body)));
        }
    }
}

fn details_panel_due(
    sync: Res<DetailsPanelSync>,
    selection: Res<InspectorSelection>,
    state: Res<DetailsSyncState>,
    bodies: Query<Entity, With<InspectorDetailsBody>>,
    added_slots: Query<(), Added<DetailsSlot>>,
) -> bool {
    let body = bodies.iter().next();
    sync.timer.just_finished()
        || state.selection != selection.0
        || state.body != body
        || !added_slots.is_empty()
}

fn prepare_details_sync(world: &mut World) {
    let body = find_body(world);
    let selection = world.resource::<InspectorSelection>().0.clone();
    let selection_changed = world.resource::<DetailsSyncState>().selection != selection;
    let registry_changed = world.is_resource_changed::<AppTypeRegistry>();

    let mut focused_reset = None;
    if selection_changed {
        focused_reset = find_focused_group(world);
        if focused_reset.is_some() {
            world.resource_mut::<InputFocus>().clear();
        }
        let mut state = world.resource_mut::<DetailsSyncState>();
        state.selection = selection.clone();
        state.changed.clear();
        state.revert_revisions.clear();
        state.cached_components.clear();
    }
    if registry_changed {
        let mut state = world.resource_mut::<DetailsSyncState>();
        state.cached_components.clear();
        state.cached_keys.clear();
    }

    {
        let mut state = world.resource_mut::<DetailsSyncState>();
        state.body = body;
        state.focused_reset = focused_reset;
    }

    if let Some(selected) = selection
        && selected.source == InspectorSource::Local
    {
        update_written_by_app(world, selected.entity);
        refresh_local_component_cache(world, selected.entity);
    } else {
        let mut state = world.resource_mut::<DetailsSyncState>();
        state.written.clear();
        state.inspector_writes.clear();
        state.cached_components.clear();
    }
}

fn refresh_local_component_cache(world: &mut World, entity: Entity) {
    let is_resource_id = world.component_id::<IsResource>();
    #[cfg(feature = "remote")]
    let remote_components_id = world.component_id::<crate::remote::RemoteComponents>();

    let Ok(entity_ref) = world.get_entity(entity) else {
        world.resource_mut::<DetailsSyncState>().cached_components.clear();
        return;
    };

    let current: Vec<(ComponentId, Option<ComponentTicks>)> = entity_ref
        .archetype()
        .iter_components()
        .filter(|&id| {
            if Some(id) == is_resource_id {
                return false;
            }
            #[cfg(feature = "remote")]
            if Some(id) == remote_components_id {
                return false;
            }
            true
        })
        .map(|id| (id, entity_ref.get_change_ticks_by_id(id)))
        .collect();

    let current_ids: HashSet<ComponentId> = current.iter().map(|&(id, _)| id).collect();

    let stale_or_missing: Vec<(ComponentId, Option<ComponentTicks>)> = {
        let state = world.resource::<DetailsSyncState>();
        current
            .into_iter()
            .filter(|&(id, ticks)| {
                state
                    .cached_components
                    .get(&id)
                    .is_none_or(|(cached_ticks, _)| ticks_pair(*cached_ticks) != ticks_pair(ticks))
            })
            .collect()
    };

    if stale_or_missing.is_empty() {
        world
            .resource_mut::<DetailsSyncState>()
            .cached_components
            .retain(|id, _| current_ids.contains(id));
        return;
    }

    let Some(registry_res) = world.get_resource::<AppTypeRegistry>().cloned() else {
        world.resource_mut::<DetailsSyncState>().cached_components.clear();
        return;
    };
    let registry = registry_res.read();

    let mut refreshed: Vec<(ComponentId, Option<ComponentTicks>, ComponentDetails)> =
        Vec::with_capacity(stale_or_missing.len());
    let mut new_keys: Vec<(ComponentId, ComponentKey)> = Vec::new();

    if let Ok(entity_ref) = world.get_entity(entity) {
        let cached_keys = &world.resource::<DetailsSyncState>().cached_keys;
        for (id, ticks) in stale_or_missing {
            let Some(info) = world.components().get_info(id) else {
                continue;
            };
            let registration = info
                .type_id()
                .and_then(|type_id| registry.get(type_id));
            let reflected = registration
                .and_then(|reg| reg.data::<ReflectComponent>())
                .and_then(|reflect_component| reflect_component.reflect(entity_ref));
            let mut fields = reflected
                .map(|value| field_entries(value, &registry))
                .unwrap_or_default();
            if !info.mutable() {
                fields = fields.into_iter().map(FieldEntry::into_read_only).collect();
            }
            let display_name = FieldAnnotations::of_type(
                reflected.and_then(PartialReflect::get_represented_type_info),
            )
            .display_name;
            let key = if let Some(cached) = cached_keys.get(&id) {
                cached.clone()
            } else {
                let k = ComponentKey::of(world, id);
                new_keys.push((id, k.clone()));
                k
            };
            let name = display_name
                .map(ToString::to_string)
                .unwrap_or_else(|| crate::component_short_name(world, id));
            let memory = MemorySize::new(info.layout().size()).to_string();
            refreshed.push((
                id,
                ticks,
                ComponentDetails {
                    key,
                    name,
                    memory,
                    fields,
                    ticks,
                },
            ));
        }
    }

    let mut state = world.resource_mut::<DetailsSyncState>();
    state
        .cached_components
        .retain(|id, _| current_ids.contains(id));
    for (id, key) in new_keys {
        state.cached_keys.insert(id, key);
    }
    for (id, ticks, details) in refreshed {
        state.cached_components.insert(id, (ticks, details));
    }
}

fn read_details_items(world: &World) -> Vec<DetailsItem> {
    let state = world.resource::<DetailsSyncState>();
    if state.body.is_none() {
        return Vec::new();
    }
    let selection = world.resource::<InspectorSelection>().0.clone();

    let Some(selected) = selection else {
        return alloc::vec![DetailsItem {
            id: DetailsItemId::Empty(EmptyState::NoSelection),
            kind: DetailsItemKind::Empty(EmptyState::NoSelection),
        }];
    };

    let local = selected.source == InspectorSource::Local;
    let inspected = crate::world_to_inspect(world, &selected.source);

    let mut keyed_components: Vec<(Option<ComponentId>, ComponentDetails)> = if local {
        let mut entries: Vec<(Option<ComponentId>, ComponentDetails)> = state
            .cached_components
            .iter()
            .map(|(&id, (_, details))| (Some(id), details.clone()))
            .collect();
        entries.sort_by(|(_, left), (_, right)| {
            (&left.name, &left.key).cmp(&(&right.name, &right.key))
        });
        entries
    } else {
        inspect_components(inspected, Some(selected.clone()), false)
            .into_iter()
            .map(|details| (None, details))
            .collect()
    };

    let empty = match selected.entity {
        entity if inspected.get_entity(entity).is_err() => Some(EmptyState::Despawned),
        _ if keyed_components.is_empty() => Some(EmptyState::NoComponents),
        _ => None,
    };

    if local && matches!(empty, None | Some(EmptyState::NoComponents)) {
        let mut section = Vec::with_capacity(1);
        prepend_entity_section(inspected, selected.entity, &mut section);
        if let Some(section_details) = section.into_iter().next() {
            keyed_components.insert(0, (None, section_details));
        }
    }

    let collapsed = world.resource::<DetailsCollapsed>();

    let mut items = Vec::with_capacity(keyed_components.len() + usize::from(empty.is_some()));
    for (component_id, component) in keyed_components {
        let expanded = !collapsed.is_collapsed(&component.key);
        let is_written = component_id.is_some_and(|id| state.written.contains(&id));
        let force_replace = state.focused_reset.as_ref() == Some(&component.key);
        let revert_revision = component_id
            .and_then(|id| state.revert_revisions.get(&id).copied())
            .unwrap_or(0);
        let key = component.key.clone();
        items.push(DetailsItem {
            id: DetailsItemId::Component(key),
            kind: DetailsItemKind::Component(ComponentCardData {
                target: selected.clone(),
                details: component,
                expanded,
                written: is_written,
                force_replace,
                revert_revision,
            }),
        });
    }

    if let Some(empty_kind) = empty {
        items.push(DetailsItem {
            id: DetailsItemId::Empty(empty_kind),
            kind: DetailsItemKind::Empty(empty_kind),
        });
    }

    items
}

fn details_item_scene(item: &DetailsItem) -> Box<dyn Scene> {
    match &item.kind {
        DetailsItemKind::Empty(empty) => Box::new(empty_message(empty.message())),
        DetailsItemKind::Component(card) => Box::new(component_group(
            card.details.name.clone(),
            card.details.memory.clone(),
        )),
    }
}

fn empty_message(text: &'static str) -> impl Scene {
    bsn! {
        Text(text)
        TextFont {
            font: FontSourceTemplate::Families(fonts::SANS),
            font_size: size::MEDIUM_FONT,
            weight: FontWeight::NORMAL,
            style: FontStyle::Italic,
        }
        PropagateOver<TextFont>
        ThemeTextColor(tokens::TEXT_DIM)
    }
}

/// Forces a details panel synchronization pass on the next tick, if the panel is set up.
pub(super) fn refresh_details_panel(world: &mut World) {
    if let Some(mut sync) = world.get_resource_mut::<DetailsPanelSync>() {
        sync.set_dirty();
    }
}

/// Returns the key of the component group holding the currently focused widget, if any.
fn find_focused_group(world: &World) -> Option<ComponentKey> {
    let mut entity = world.get_resource::<InputFocus>().and_then(InputFocus::get)?;
    loop {
        if let Some(data) = world.get::<DiffData<DetailsItem>>(entity)
            && let DetailsItemKind::Component(card) = &data.kind
        {
            return Some(card.details.key.clone());
        }
        let &ChildOf(parent) = world.get::<ChildOf>(entity)?;
        entity = parent;
    }
}

/// The body of the details panel, found through its [`InspectorDetailsBody`] marker.
pub(super) fn find_body(world: &mut World) -> Option<Entity> {
    world
        .query_filtered::<Entity, With<InspectorDetailsBody>>()
        .iter(world)
        .next()
}

/// The component groups of `selection` in the inspected `world`, sorted in display order.
pub(crate) fn inspect_components(
    world: &World,
    selection: Option<InspectableEntity>,
    local: bool,
) -> Vec<ComponentDetails> {
    let Some(selection) = selection else {
        return Vec::new();
    };

    let settings = EntityInspectionSettings {
        include_components: true,
        component_settings: ComponentInspectionSettings {
            store_reflected_value: true,
            detail_level: ComponentDetailLevel::Names,
            ..Default::default()
        },
    };

    let Ok(inspection) = world.inspect(selection.entity, settings) else {
        return Vec::new();
    };
    let Some(registry) = world.get_resource::<AppTypeRegistry>() else {
        return Vec::new();
    };
    let registry = registry.read();

    let mut components: Vec<ComponentDetails> = inspection
        .components
        .unwrap_or_default()
        .iter()
        .map(|component| {
            let mut fields = component
                .reflected_value
                .as_deref()
                .map(|value| field_entries(value, &registry))
                .unwrap_or_default();
            let mutable = world
                .components()
                .get_info(component.component_id)
                .is_some_and(ComponentInfo::mutable);
            if !(local && mutable) {
                fields = fields.into_iter().map(FieldEntry::into_read_only).collect();
            }
            let ticks = world
                .get_entity(selection.entity)
                .ok()
                .filter(|_| local)
                .and_then(|entity| entity.get_change_ticks_by_id(component.component_id));
            let display_name = FieldAnnotations::of_type(
                component
                    .reflected_value
                    .as_deref()
                    .and_then(PartialReflect::get_represented_type_info),
            )
            .display_name;
            ComponentDetails {
                key: ComponentKey::of(world, component.component_id),
                name: display_name
                    .map(ToString::to_string)
                    .unwrap_or_else(|| crate::component_short_name(world, component.component_id)),
                memory: component.memory_size.to_string(),
                fields,
                ticks,
            }
        })
        .collect();
    #[cfg(feature = "remote")]
    if let Some(record) = world.component_id::<crate::remote::RemoteComponents>() {
        let record = ComponentKey::of(world, record);
        components.retain(|component| component.key != record);
    }
    if let Some(marker) = world.component_id::<IsResource>() {
        let marker = ComponentKey::of(world, marker);
        components.retain(|component| component.key != marker);
    }
    components.sort_by(|left, right| (&left.name, &left.key).cmp(&(&right.name, &right.key)));
    components
}

/// Populates a newly spawned component group card with its toggle state, ticks row, column split,
/// field rows, local [`DetailsCardRefs`], and initial write-bar highlights.
fn populate_group(
    world: &mut World,
    group: Entity,
    card: &ComponentCardData,
    changed_indices: &[usize],
) {
    let component = &card.details;
    let expanded = card.expanded;
    let ticks = expanded
        .then(|| spawn_ticks_row(world, group, component))
        .flatten();

    let header = descendant_with::<InspectorDetailsHeader>(world, group);
    if let Some(header) = header {
        show_bar(world, header, card.written);
    }

    if let Some(toggle) = descendant_with::<FeathersDisclosureToggle>(world, group) {
        let mut toggle = world.entity_mut(toggle);
        toggle.insert(InspectorDetailsComponent(component.key.clone()));
        if expanded {
            toggle.insert(Checked);
        }
    }

    let Some(container) = descendant_with::<InspectorDetailsFields>(world, group) else {
        world.entity_mut(group).insert(DetailsCardRefs {
            header,
            ticks,
            fields: Vec::new(),
        });
        return;
    };
    if !expanded {
        if let Some(mut node) = world.get_mut::<Node>(container) {
            node.display = Display::None;
        }
        world.entity_mut(group).insert(DetailsCardRefs {
            header,
            ticks,
            fields: Vec::new(),
        });
        return;
    }

    if !component.fields.is_empty() {
        let mut split = ColumnSplit::default();
        if let Some(&fraction) = world
            .resource::<DetailsColumnSplits>()
            .0
            .get(&component.key)
        {
            split.fraction = fraction;
        }
        world
            .entity_mut(container)
            .insert((InspectorDetailsComponent(component.key.clone()), split));
    }

    let mut fields = Vec::with_capacity(component.fields.len());
    spawn_fields(world, container, component, &component.fields, 0, 0, &mut fields);

    if card.written && !changed_indices.is_empty() {
        let changed_set: HashSet<usize> = changed_indices.iter().copied().collect();
        for field_ref in &fields {
            if changed_set.contains(&field_ref.field_index)
                && let Some(row) = field_ref.row
            {
                show_bar(world, row, true);
            }
        }
    }

    world.entity_mut(group).insert(DetailsCardRefs {
        header,
        ticks,
        fields,
    });
}

#[derive(Component, Debug, Default, Clone, Copy)]
pub(super) struct InspectorDetailsName;

#[derive(Component, Debug, Default, Clone, Copy)]
pub(super) struct InspectorDetailsHeader;

fn component_group(name: String, memory: String) -> impl Scene {
    bsn! {
        InspectorUi
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Stretch,
            border: px(1),
            border_radius: px(CARD_RADIUS),
            overflow: Overflow::clip(),
        }
        ThemeBackgroundColor(tokens::SUBPANE_BODY_BG)
        ThemeBorderColor(tokens::SUBPANE_BODY_BORDER)
        BoxShadow::new(
            Srgba::BLACK.with_alpha(0.88).into(),
            px(0),
            px(0),
            px(0),
            px(1),
        )
        Children [
            InspectorDetailsHeader
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(6),
                height: px(26),
                padding: UiRect::horizontal(px(8)),
                border: UiRect::right(px(WRITE_BAR_WIDTH)),
            }
            ThemeBackgroundColor(tokens::SUBPANE_HEADER_BG)
            ThemeBorderColor(UNWRITTEN_BAR)
            InheritableThemeTextColor(tokens::LISTROW_TEXT)
            InheritableFont {
                font: FontSourceTemplate::Families(fonts::SANS),
                font_size: size::SMALL_FONT,
                weight: FontWeight::MEDIUM,
            }
            Children [
                ThemedText
                Node {
                    flex_grow: 1.0,
                    flex_basis: px(0),
                    align_items: AlignItems::Center,
                }
                Children [
                    @FeathersDisclosureToggle
                    on(inspector_details_toggled)
                ]
                --
                ThemedText
                Node {
                    min_width: px(0),
                    overflow: Overflow::clip(),
                }
                Children [
                    @caption(name)
                    InspectorDetailsName
                    ThemeTextColor(tokens::LISTROW_TEXT)
                    Node {
                        flex_shrink: 0.0,
                    }
                    TextLayout {
                        linebreak: LineBreak::NoWrap,
                    }
                ]
                --
                ThemedText
                Node {
                    flex_grow: 1.0,
                    flex_basis: px(0),
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::FlexEnd,
                    column_gap: px(6),
                }
                Children [
                    @caption(memory)
                    Node {
                        flex_shrink: 0.0,
                    }
                    TextLayout {
                        linebreak: LineBreak::NoWrap,
                    }
                    ThemeTextColor(tokens::TEXT_DIM)
                    --
                    Node {
                        width: px(15),
                        height: px(15),
                        flex_shrink: 0.0,
                    }
                ]
            ]
            --
            InspectorDetailsFields
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                row_gap: px(6),
                padding: {UiRect::all(px(CARD_PADDING)).with_right(px(0))},
            }
            Propagate::<ThemeContext>(ThemeContext(SurfaceLevel::Base))
            InheritableThemeTextColor(tokens::TEXT_MAIN)
            InheritableFont {
                font: FontSourceTemplate::Families(fonts::SANS),
                font_size: size::SMALL_FONT,
                weight: FontWeight::NORMAL,
            }
        ]
    }
}
