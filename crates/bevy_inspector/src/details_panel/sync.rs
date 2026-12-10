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
    component::{Component, ComponentInfo},
    entity::Entity,
    hierarchy::{ChildOf, Children},
    query::{Added, With},
    reflect::AppTypeRegistry,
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

use super::{
    annotations::FieldAnnotations,
    edit::same_value,
    entity_section::prepend_entity_section,
    inspector_details_toggled,
    rows::{apply_value, descendant_with, set_text, spawn_fields, uses_segments},
    store_column_splits,
    ticks::{
        show_bar, spawn_ticks_row, ticks_text, update_written_by_app, InspectorDetailsTicks,
        UNWRITTEN_BAR, WRITE_BAR_WIDTH,
    },
    walk::field_entries,
    ComponentDetails, ComponentKey, DetailsCollapsed, DetailsColumnSplits, DetailsPanelSync,
    DetailsSlot, DetailsSyncState, EmptyState, FieldEntry, FieldValue, InspectorDetailsBody,
    InspectorDetailsComponent, InspectorDetailsFields, InspectorFieldWidget, RowLayout,
    CARD_PADDING, CARD_RADIUS,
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
    layout: Vec<RowLayout>,
    written: bool,
    ticks_text: Option<String>,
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
                    && old.details.ticks.map(|t| (t.added, t.changed))
                        == new.details.ticks.map(|t| (t.added, t.changed))
                    && old.ticks_text == new.ticks_text
                    && old.details.name == new.details.name
                    && old.details.memory == new.details.memory
                    && (!old.expanded || old.layout == new.layout)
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
        changed_paths: Vec<String>,
        commands: &mut Commands,
    ) -> Entity {
        let group = commands.spawn_scene(details_item_scene(item)).id();
        if let DetailsItemKind::Component(card) = &item.kind {
            let card = card.clone();
            commands.queue(move |world: &mut World| {
                populate_group(world, group, &card, &changed_paths);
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

        let non_segmented_variant_changed = old_card.expanded
            && new_card.expanded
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
            || (old_card.expanded && old_card.layout != new_card.layout)
            || non_segmented_variant_changed;

        let changed_paths: Vec<String> = new_card
            .details
            .fields
            .iter()
            .filter(|new_entry| {
                old_card
                    .details
                    .fields
                    .iter()
                    .find(|old_entry| old_entry.path == new_entry.path)
                    .is_some_and(|old_entry| !same_value(&old_entry.value, &new_entry.value))
            })
            .map(|entry| entry.path.clone())
            .collect();

        if should_respawn {
            self.remove(group, world, commands);
            let marked = if new_card.written {
                changed_paths
            } else {
                Vec::new()
            };
            return Some(self.spawn_item(new, marked, commands));
        }

        if old_card.ticks_text != new_card.ticks_text
            && let Some(ticks_entity) = descendant_with::<InspectorDetailsTicks>(world, group)
            && let Some(text) = new_card.ticks_text.clone()
        {
            commands.queue(move |world: &mut World| {
                set_text(world, ticks_entity, text);
            });
        }

        if old_card.written != new_card.written
            && let Some(header) = descendant_with::<InspectorDetailsHeader>(world, group)
        {
            let written = new_card.written;
            commands.queue(move |world: &mut World| {
                show_bar(world, header, written);
            });
        }

        if new_card.expanded {
            let changed_set: HashSet<&str> = changed_paths.iter().map(String::as_str).collect();
            let revert_all = old_card.revert_revision != new_card.revert_revision;
            let widgets = collect_card_widgets(world, group);
            let mut value_updates: Vec<(Entity, Option<Entity>, FieldValue)> = Vec::new();
            let mut bar_updates: Vec<(Entity, bool)> = Vec::new();
            let mut marked_rows: HashSet<Entity> = HashSet::new();

            for (widget_entity, meta) in &widgets {
                let path = meta.path.as_str();
                let is_changed = changed_set.contains(path);
                if (is_changed || revert_all)
                    && let Some(entry) = new_card.details.fields.iter().find(|f| f.path == path)
                {
                    value_updates.push((*widget_entity, meta.text, entry.value.clone()));
                }
                if new_card.written
                    && is_changed
                    && let Some(row) = meta.row
                {
                    marked_rows.insert(row);
                }
            }

            let mut seen_rows: HashSet<Entity> = HashSet::new();
            for (_, meta) in &widgets {
                if let Some(row) = meta.row
                    && seen_rows.insert(row)
                {
                    bar_updates.push((row, marked_rows.contains(&row)));
                }
            }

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
    } else {
        let mut state = world.resource_mut::<DetailsSyncState>();
        state.written.clear();
        state.inspector_writes.clear();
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
    let mut components = inspect_components(inspected, Some(selected.clone()), local);
    let empty = empty_state(inspected, Some(selected.entity), &components);
    if local && matches!(empty, None | Some(EmptyState::NoComponents)) {
        prepend_entity_section(inspected, selected.entity, &mut components);
    }

    let collapsed = world.resource::<DetailsCollapsed>();

    let mut items = Vec::with_capacity(components.len() + usize::from(empty.is_some()));
    for component in components {
        let expanded = !collapsed.is_collapsed(&component.key);
        let is_written = state.written.contains(&component.key);
        let ticks_display = component.ticks.map(|ticks| ticks_text(world, ticks));
        let layout = component.fields.iter().map(RowLayout::new).collect();
        let force_replace = state.focused_reset.as_ref() == Some(&component.key);
        let revert_revision = state
            .revert_revisions
            .get(&component.key)
            .copied()
            .unwrap_or(0);
        let key = component.key.clone();
        items.push(DetailsItem {
            id: DetailsItemId::Component(key),
            kind: DetailsItemKind::Component(ComponentCardData {
                target: selected.clone(),
                details: component,
                expanded,
                layout,
                written: is_written,
                ticks_text: ticks_display,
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

fn collect_card_widgets(world: &World, root: Entity) -> Vec<(Entity, InspectorFieldWidget)> {
    let mut widgets = Vec::new();
    let mut stack = alloc::vec![root];
    while let Some(entity) = stack.pop() {
        let Ok(entity_ref) = world.get_entity(entity) else {
            continue;
        };
        if entity != root
            && let Some(widget) = entity_ref.get::<InspectorFieldWidget>()
        {
            widgets.push((entity, widget.clone()));
        }
        if let Some(children) = entity_ref.get::<Children>() {
            stack.extend(children.iter().rev().copied());
        }
    }
    widgets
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

/// The message to show instead of component groups, or `None` if there are groups to show.
fn empty_state(
    world: &World,
    selection: Option<Entity>,
    components: &[ComponentDetails],
) -> Option<EmptyState> {
    match selection {
        None => Some(EmptyState::NoSelection),
        Some(entity) if world.get_entity(entity).is_err() => Some(EmptyState::Despawned),
        Some(_) if components.is_empty() => Some(EmptyState::NoComponents),
        Some(_) => None,
    }
}

/// Populates a newly spawned component group card with its toggle state, ticks row, column split,
/// field rows, and initial write-bar highlights.
fn populate_group(
    world: &mut World,
    group: Entity,
    card: &ComponentCardData,
    changed_paths: &[String],
) {
    let component = &card.details;
    let expanded = card.expanded;
    if expanded {
        spawn_ticks_row(world, group, component);
    }

    if let Some(header) = descendant_with::<InspectorDetailsHeader>(world, group) {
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
        return;
    };
    if !expanded {
        if let Some(mut node) = world.get_mut::<Node>(container) {
            node.display = Display::None;
        }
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

    spawn_fields(world, container, component, &component.fields, 0);

    if card.written && !changed_paths.is_empty() {
        let changed_set: HashSet<&str> = changed_paths.iter().map(String::as_str).collect();
        let rows_to_mark: Vec<Entity> = collect_card_widgets(world, group)
            .into_iter()
            .filter_map(|(_, meta)| {
                (changed_set.contains(meta.path.as_str())).then_some(meta.row?)
            })
            .collect();
        for row in rows_to_mark {
            show_bar(world, row, true);
        }
    }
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
