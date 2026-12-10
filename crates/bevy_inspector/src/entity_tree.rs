//! A panel listing the entities of the inspected world, and the systems that keep it in sync.

use alloc::{
    boxed::Box,
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::cmp::Ordering;

use bevy_app::Propagate;
use bevy_camera::visibility::Visibility;
use bevy_dev_tools::inspection::label_resolution::{
    resolve_label, ComponentLabelData, LabelDefinitionPriority, LabelResolutionRegistry,
};
use bevy_ecs::{
    change_detection::{DetectChanges, Ref},
    component::{Component, ComponentId, ComponentInfo},
    entity::Entity,
    event::EntityEvent,
    hierarchy::{ChildOf, Children},
    name::Name,
    observer::{Observer, On},
    query::{Added, Changed, Has, Or, With},
    reflect::{AppTypeRegistry, ReflectComponent, ReflectResource},
    resource::{IsResource, Resource},
    schedule::{IntoScheduleConfigs, ScheduleConfigs, SystemSet},
    system::{Commands, InRef, IntoSystem, Query, Res, ResMut, ScheduleSystem, SystemIdMarker},
    template::template,
    world::World,
};
use bevy_feathers::{
    constants::{fonts, icons, size},
    containers::{subpane, subpane_body, subpane_header},
    controls::{
        FeathersFlatTreeView, FeathersTextInput, FeathersTextInputContainer, FeathersTreeItem,
        FeathersTreeItemChevron, FeathersTreeItemHeader, FeathersTreeItemToggle,
    },
    display::{caption, icon},
    font_styles::InheritableFont,
    theme::{
        InheritableThemeTextColor, SurfaceLevel, ThemeBackgroundColor, ThemeContext,
        ThemeTextColor, ThemeToken, ThemedText,
    },
    tokens,
};
use bevy_fuzzy::{segments, FuzzyPattern};
use bevy_log::warn;
use bevy_picking::{events::PointerClick, hover::Hovered, pointer::PointerButton, Pickable};
use bevy_platform::collections::{HashMap, HashSet};
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use bevy_scene::{bsn, bsn_list, on, CommandsSceneExt, Scene, WorldSceneExt};
use bevy_text::{
    EditableText, FontSource, FontWeight, LineBreak, Placeholder, TextEdit, TextEditChange,
    TextFont, TextLayout, TextSpan,
};
use bevy_time::{Real, Time};
use bevy_ui::{
    diff::{
        apply_diff_with, count_into_component, run_diff, tap, window, DiffHandler, DiffItem,
        DiffRange, DiffSlot, FlatDiffTreeItem,
    },
    percent, px,
    widget::Text,
    AlignItems, BorderRadius, ComputedNode, Display, Expanded, FlexDirection, JustifyContent, Node,
    Overflow, PositionType, ScrollIntoView, ScrollPosition, Selected, UiRect, Val,
};
use bevy_ui_widgets::{
    sync_flat_tree_spacers, sync_flat_tree_viewport, tree_view_self_update, FlatTreeViewport,
    SelectedTreeItem, TreeItem, TreeItemChildren, TreeItemExpandChange, TreeItemToggle,
    ValueChange,
};
use bevy_utils::DebugName;

use crate::{
    entity_tree_visible, sync_when_shown, InspectableEntity, InspectorSelection, InspectorSource,
    InspectorSources, PanelSync,
};

/// The minimum height of a row's header line, in logical pixels.
const ROW_HEIGHT: f32 = 21.0;
/// The width of an [`InspectorTreeGuide`], in logical pixels.
const GUIDE_WIDTH: f32 = 3.0;
/// Horizontal indent per tree depth level in [`FeathersFlatTreeItem`], in logical pixels.
const INDENT_STEP: f32 = 20.0;
/// Left padding of a row's header line, in logical pixels.
const ROW_PADDING: f32 = 4.0;
/// Width of the disclosure toggle inside a row header, in logical pixels.
const TOGGLE_WIDTH: f32 = 12.0;

const EYE: &str = "embedded://bevy_inspector/assets/icons/eye.png";
const EYE_CLOSED: &str = "embedded://bevy_inspector/assets/icons/eye-closed.png";

/// Marker for root entities spawned by the inspector. An `InspectorUi` entity and its descendants
/// are hidden from the entity tree, and clicks on them do not select entities.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
pub struct InspectorUi;

/// Marker for the tree view that holds the entity tree rows.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
pub struct InspectorTreeView;

/// Anchor slot inside [`InspectorTreeView`] where diff-managed tree rows are spliced.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
#[require(DiffSlot)]
pub struct EntityTreeSlot;

/// System set containing the entity tree synchronization pipeline.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityTreeSyncSystems;

/// A header row of the entity tree.
#[derive(Component, Debug, Clone, Reflect)]
#[reflect(Component, Debug, Clone)]
pub struct InspectorHeaderRow {
    /// Whether the inspected entity is from.
    pub source: InspectorSource,
}

/// A row of the entity tree, and the entity it displays.
#[derive(Component, Debug, Clone, Reflect)]
#[reflect(Component, Debug, Clone)]
pub struct InspectorEntityRow {
    /// The inspected entity this row displays.
    pub inspected: Entity,
    /// Whether the inspected entity is from.
    pub source: InspectorSource,
}

/// Marker for the text input holding the entity tree filter query.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
pub struct EntityTreeFilterInput;

/// Marker for the caption shown when more entities match the filter than the tree lists.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
pub struct EntityTreeFilterNote;

/// The maximum number of matching entities the filtered entity tree lists.
pub const MAX_FILTER_RESULTS: usize = 500;

pub(crate) const FILTER_ICON: &str = "embedded://bevy_inspector/assets/icons/filter.png";

/// The query filtering the entity tree.
///
/// While it is blank, the tree shows the entity hierarchy. Otherwise it shows the entities whose
/// label, or the short name of one of whose components, fuzzy matches the query (see
/// [`FuzzyPattern`]), together with their ancestors, which are expanded. The matched characters
/// of a label are highlighted. Clearing the query restores the rows expanded before filtering.
#[derive(Resource, Debug, Default, Clone, PartialEq, Eq, Reflect)]
#[reflect(Resource, Debug, Default, Clone, PartialEq)]
pub struct EntityTreeFilter(pub String);

/// The text entity holding a row's label, and the label it shows.
///
/// A label without highlighted characters is the entity's [`Text`]. Otherwise, the text is split
/// into [`TextSpan`] children, and the highlighted ones use the [`tokens::TEXT_ACCENT`] color.
#[derive(Component, Debug, Default, Clone, PartialEq, Eq, Reflect)]
#[reflect(Component, Debug, Default, Clone, PartialEq)]
pub struct InspectorRowLabel {
    /// The label text.
    pub text: String,
    /// The sorted char indices of `text` highlighted as filter matches.
    pub matched: Vec<usize>,
}

/// A vertical indent-guide segment drawn alongside a row at a given ancestor `level`.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
pub struct InspectorTreeGuide {
    /// Ancestor depth level (`0` = root header's guide, `1` = top-level entity's guide, ...).
    pub level: u32,
}

/// The dot shown in place of the disclosure chevron of a row without children.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
pub struct InspectorLeafDot;

/// The eye at the end of a row whose entity has a [`Visibility`]. Clicking it hides or shows that
/// entity.
#[derive(Component, Debug, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Clone)]
pub struct InspectorVisibilityToggle {
    /// The entity whose visibility the eye toggles.
    pub inspected: Entity,
    /// Whether the entity's own [`Visibility`] is [`Visibility::Hidden`].
    pub hidden: bool,
}

/// Finds the tree row entity displaying `inspected` from `source`, if one is currently spawned.
pub fn find_entity_row(world: &World, inspected: Entity, source: InspectorSource) -> Option<Entity> {
    world.iter_entities().find_map(|entity_ref| {
        let row = entity_ref.get::<InspectorEntityRow>()?;
        (row.inspected == inspected && row.source == source).then_some(entity_ref.id())
    })
}

/// Pacing of the entity tree synchronization pass.
pub type EntityTreeSync = PanelSync<InspectorTreeView>;

#[derive(Resource, Debug, Default)]
pub(crate) struct TreeReveal(pub(crate) Option<Entity>);

/// Tracks which rows in the entity tree are expanded.
#[derive(Resource, Debug, Default)]
pub struct EntityTreeExpanded {
    /// Expanded entity nodes.
    pub expanded: HashSet<InspectableEntity>,
    /// Source header nodes that the user explicitly collapsed (headers default to expanded).
    pub collapsed_headers: HashSet<InspectorSource>,
}

/// The filter the entity tree last applied, and the rows that were expanded before it.
#[derive(Resource, Default)]
pub struct EntityTreeFilterState {
    applied: String,
    expanded_before: Option<HashSet<InspectableEntity>>,
    auto_expanded: HashSet<InspectableEntity>,
    filter_note: Option<String>,
    filtered: Option<FilteredTree>,
}

/// A panel listing the entities of the inspected world as an expandable tree.
pub fn entity_tree_panel() -> impl Scene {
    bsn! {
        InspectorUi
        @subpane()
        Node {
            width: px(280),
            max_height: percent(100),
        }
        Children [
            @subpane_header() Children [
                @caption("Entities")
            ]
            --
            @entity_tree_body()
        ]
    }
}

/// The contents of [`entity_tree_panel`] without its header: the filter box and the scrolling
/// tree.
pub fn entity_tree_body() -> impl Scene {
    bsn! {
        @subpane_body()
        Node {
            min_height: px(0),
        }
        Children [
            @FeathersTextInputContainer
            Node {
                flex_grow: 0.0,
                flex_shrink: 0.0,
                padding: UiRect {
                    left: px(8.0),
                },
            }
            Propagate::<ThemeContext>(ThemeContext(SurfaceLevel::Base))
            Children [
                @icon(FILTER_ICON)
                --
                EntityTreeFilterInput
                @FeathersTextInput
                TextFont {
                    font_size: size::SMALL_FONT,
                }
                template(|_| Ok(Placeholder::new("Filter...")))
                on(inspector_tree_filter_changed)
            ]
            --
            EntityTreeFilterNote
            @caption("")
            Node {
                display: Display::None,
            }
            --
            InspectorTreeView
            template(|_| Ok(FlatTreeViewport::new(ROW_HEIGHT + 2.0)))
            @FeathersFlatTreeView {
                @rows: bsn_list! {
                    EntityTreeSlot
                },
            }
            Node {
                flex_grow: 1.0,
                min_height: px(0),
            }
            on(tree_view_self_update)
            on(inspector_tree_selected)
            on(inspector_tree_expanded)
        ]
    }
}

/// Observer that records the inspected entity of the selected row in [`InspectorSelection`].
pub fn inspector_tree_selected(
    change: On<ValueChange<Option<Entity>>>,
    trees: Query<(), With<InspectorTreeView>>,
    rows: Query<&InspectorEntityRow>,
    headers: Query<(), With<InspectorHeaderRow>>,
    mut selection: ResMut<InspectorSelection>,
) {
    if !trees.contains(change.source) {
        return;
    }
    if change.value.is_some_and(|row| headers.contains(row)) {
        return;
    }

    selection.0 = change
        .value
        .and_then(|row| rows.get(row).ok())
        .map(|row| InspectableEntity::new(row.inspected, row.source));
}

/// Observer that updates [`EntityTreeExpanded`] when the user expands or collapses a row.
///
/// While a filter is active, it also records the user's own expansions and collapses, so that
/// clearing the filter keeps them.
pub fn inspector_tree_expanded(
    change: On<TreeItemExpandChange>,
    rows: Query<(Option<&InspectorHeaderRow>, Option<&InspectorEntityRow>)>,
    filter: Res<EntityTreeFilter>,
    mut expanded: ResMut<EntityTreeExpanded>,
    mut sync: ResMut<EntityTreeSync>,
    mut filter_state: ResMut<EntityTreeFilterState>,
) {
    let Ok((header, row)) = rows.get(change.item) else {
        return;
    };
    if let Some(header) = header {
        if change.expanded {
            expanded.collapsed_headers.remove(&header.source);
        } else {
            expanded.collapsed_headers.insert(header.source);
        }
        sync.set_dirty();
        return;
    }
    let Some(row) = row else {
        return;
    };
    let inspected = InspectableEntity::new(row.inspected, row.source);
    if change.expanded {
        expanded.expanded.insert(inspected.clone());
    } else {
        expanded.expanded.remove(&inspected);
    }
    if !filter.0.trim().is_empty()
        && let Some(expanded_before) = &mut filter_state.expanded_before
    {
        match change.expanded {
            true => expanded_before.insert(inspected),
            false => expanded_before.remove(&inspected),
        };
    }
    sync.set_dirty();
}

/// Observer that copies the filter input's text into [`EntityTreeFilter`].
pub fn inspector_tree_filter_changed(
    change: On<TextEditChange>,
    inputs: Query<&EditableText, With<EntityTreeFilterInput>>,
    mut filter: ResMut<EntityTreeFilter>,
) {
    let Ok(input) = inputs.get(change.event_target()) else {
        return;
    };
    let query = input.value();
    if filter.0 != query {
        filter.0 = query.to_string();
    }
}

/// Shows the [`EntityTreeFilter`] query in the filter inputs when it is set by other means than
/// typing.
pub(crate) fn sync_entity_tree_filter_input(
    filter: Res<EntityTreeFilter>,
    mut inputs: Query<(Ref<EntityTreeFilterInput>, &mut EditableText)>,
) {
    for (marker, mut input) in &mut inputs {
        if !(filter.is_changed() || marker.is_added()) || input.value() == filter.0 {
            continue;
        }
        if filter.0.is_empty() {
            input.clear();
        } else {
            input.queue_edit(TextEdit::SelectAll);
            input.queue_edit(TextEdit::Insert(filter.0.as_str().into()));
        }
    }
}

/// Stable identity of a row in the entity tree (either a world source header or an entity).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EntityTreeNodeId {
    /// A source header row (`Local` or remote).
    Header(InspectorSource),
    /// An inspected entity row.
    Entity(InspectableEntity),
}

/// Data displayed by an entity row in the entity tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityRowData {
    /// The inspected entity this row displays.
    pub inspected: Entity,
    /// Where the inspected entity comes from.
    pub source: InspectorSource,
    /// The label text and highlighted filter match indices.
    pub label: InspectorRowLabel,
    /// Whether this row has visible children and can be expanded.
    pub expandable: bool,
    /// Whether the entity is hidden (dimmed label).
    pub hidden: bool,
    /// The visibility toggle eye state (`Some(hidden)` when the local entity has [`Visibility`]).
    pub eye: Option<bool>,
}

/// Payload of a row in the entity tree diff pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityTreeRowKind {
    /// A source header row.
    Header {
        /// The world source.
        source: InspectorSource,
        /// The header label.
        label: String,
    },
    /// An entity row.
    Entity(EntityRowData),
}

/// Diffable item representing either a source header or an entity row in the entity tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityTreeRow {
    /// Stable row identity.
    pub id: EntityTreeNodeId,
    /// Row kind and display data.
    pub kind: EntityTreeRowKind,
}

impl DiffItem for EntityTreeRow {
    type Id = EntityTreeNodeId;

    fn id(&self) -> &Self::Id {
        &self.id
    }

    fn content_eq(&self, other: &Self) -> bool {
        self.kind == other.kind
    }
}

pub(crate) fn entity_tree_sync_systems() -> ScheduleConfigs<ScheduleSystem> {
    (
        entity_tree_visible.pipe(sync_when_shown::<InspectorTreeView>),
        tick_entity_tree_sync.run_if(entity_tree_visible),
        sync_flat_tree_viewport.run_if(entity_tree_visible),
        prepare_tree_reveal.run_if(entity_tree_visible),
        (
            prepare_entity_tree_filter,
            read_entity_tree
                .pipe(tap(scroll_viewport_to_reveal))
                .pipe(count_into_component::<FlatTreeViewport, _>())
                .pipe(window::<FlatTreeViewport, _>())
                .pipe(run_diff)
                .pipe(apply_diff_with::<EntityTreeSlot, _, _>(
                    EntityTreeRowHandler,
                )),
            sync_flat_tree_spacers,
            sync_entity_tree_filter_note,
            restore_selection,
        )
            .chain()
            .run_if(entity_tree_visible)
            .run_if(entity_tree_due),
        scroll_revealed_row_into_view.run_if(entity_tree_visible),
    )
        .chain()
        .in_set(EntityTreeSyncSystems)
}

fn tick_entity_tree_sync(mut sync: ResMut<EntityTreeSync>, time: Option<Res<Time<Real>>>) {
    let delta = time.map(|t| t.delta()).unwrap_or_default();
    sync.timer.tick(delta);
}

fn entity_tree_due(
    sync: Res<EntityTreeSync>,
    expanded: Res<EntityTreeExpanded>,
    filter: Option<Res<EntityTreeFilter>>,
    filter_state: Res<EntityTreeFilterState>,
    sources: Res<InspectorSources>,
    reveal: Res<TreeReveal>,
    added_slots: Query<(), Added<EntityTreeSlot>>,
    changed_viewports: Query<(), (With<InspectorTreeView>, Changed<FlatTreeViewport>)>,
) -> bool {
    let query = filter.as_deref().map(|f| f.0.trim()).unwrap_or_default();
    sync.timer.just_finished()
        || expanded.is_changed()
        || filter_state.applied != query
        || sources.is_changed()
        || (reveal.is_changed() && reveal.0.is_some())
        || !added_slots.is_empty()
        || !changed_viewports.is_empty()
}

fn scroll_viewport_to_reveal(
    InRef(items): InRef<Vec<FlatDiffTreeItem<EntityTreeRow>>>,
    reveal: Res<TreeReveal>,
    mut trees: Query<(&mut FlatTreeViewport, Option<&Children>), With<InspectorTreeView>>,
    mut scroll_positions: Query<&mut ScrollPosition, With<TreeItemChildren>>,
) {
    let Some(target) = reveal.0 else {
        return;
    };
    let Some(index) = items.iter().position(|item| {
        matches!(
            &item.data.kind,
            EntityTreeRowKind::Entity(data)
                if data.inspected == target && data.source == InspectorSource::Local
        )
    }) else {
        return;
    };
    for (mut viewport, children) in &mut trees {
        if viewport.row_height <= 0.0 || viewport.viewport_height <= 0.0 {
            continue;
        }
        let range = viewport.range(items.len());
        if range.contains(&index) {
            continue;
        }
        let target_scroll = (viewport.row_offset_y(index) - viewport.viewport_height * 0.5).max(0.0);
        viewport.scroll_y = target_scroll;
        if let Some(children) = children {
            for &child in children.iter() {
                if let Ok(mut scroll) = scroll_positions.get_mut(child) {
                    scroll.0.y = target_scroll;
                }
            }
        }
    }
}

fn prepare_tree_reveal(world: &mut World) {
    let Some(target) = world.resource::<TreeReveal>().0 else {
        return;
    };
    let selected = world.resource::<InspectorSelection>().0
        == Some(InspectableEntity::new(target, InspectorSource::Local));
    // An excluded entity never gets a row, so waiting for one would retry forever.
    if !selected || world.get_entity(target).is_err() || is_excluded(world, target) {
        world.resource_mut::<TreeReveal>().0 = None;
        return;
    }

    let mut ancestors = Vec::new();
    let mut current = target;
    while let Some(child_of) = world.get::<ChildOf>(current) {
        current = child_of.parent();
        ancestors.push(InspectableEntity::new(current, InspectorSource::Local));
    }

    let needs_expand = {
        let expanded = world.resource::<EntityTreeExpanded>();
        expanded.collapsed_headers.contains(&InspectorSource::Local)
            || ancestors
                .iter()
                .any(|ancestor| !expanded.expanded.contains(ancestor))
    };

    if needs_expand {
        let mut expanded = world.resource_mut::<EntityTreeExpanded>();
        expanded.collapsed_headers.remove(&InspectorSource::Local);
        expanded.expanded.extend(ancestors);
    }
}

fn scroll_revealed_row_into_view(world: &mut World) {
    let Some(target) = world.resource::<TreeReveal>().0 else {
        return;
    };
    let Some(row) = find_entity_row(world, target, InspectorSource::Local) else {
        return;
    };
    let header = child_with::<FeathersTreeItemHeader>(world, row).unwrap_or(row);
    if world
        .get::<ComputedNode>(header)
        .is_some_and(ComputedNode::is_empty)
    {
        return;
    }
    world.resource_mut::<TreeReveal>().0 = None;
    world.trigger(ScrollIntoView::new(header));
}

fn prepare_entity_tree_filter(world: &mut World) {
    let query = world
        .get_resource::<EntityTreeFilter>()
        .map(|filter| filter.0.trim().to_string())
        .unwrap_or_default();
    let (query_changed, entering, leaving) = {
        let state = world.resource::<EntityTreeFilterState>();
        let query_changed = state.applied != query;
        let entering = state.applied.is_empty() && !query.is_empty();
        let leaving = !state.applied.is_empty() && query.is_empty();
        (query_changed, entering, leaving)
    };

    if entering {
        let saved = world.resource::<EntityTreeExpanded>().expanded.clone();
        world
            .resource_mut::<EntityTreeFilterState>()
            .expanded_before = Some(saved);
    }

    let mut restore = {
        let mut state = world.resource_mut::<EntityTreeFilterState>();
        state.applied.clone_from(&query);
        if query_changed {
            state.auto_expanded.clear();
        }
        leaving.then(|| state.expanded_before.take().unwrap_or_default())
    };
    if let Some(restore) = &mut restore {
        restore.extend(selection_ancestors(world));
        world.resource_mut::<EntityTreeExpanded>().expanded = restore.clone();
    }

    let pattern = FuzzyPattern::new(&query);
    let filtered = if pattern.is_empty() {
        None
    } else {
        let roots = Sources::new(world).roots();
        Some(FilteredTree::new(world, &roots, &pattern))
    };

    let filter_note = filtered
        .as_ref()
        .filter(|filter| filter.total > MAX_FILTER_RESULTS)
        .map(|filter| format!("Showing {MAX_FILTER_RESULTS} of {} matches", filter.total));

    if let Some(filter) = &filtered {
        let mut newly_expanded = Vec::new();
        {
            let mut state = world.resource_mut::<EntityTreeFilterState>();
            for parent in &filter.parents {
                if state.auto_expanded.insert(parent.clone()) {
                    newly_expanded.push(parent.clone());
                }
            }
        }
        if !newly_expanded.is_empty() {
            world
                .resource_mut::<EntityTreeExpanded>()
                .expanded
                .extend(newly_expanded);
        }
    }

    let mut state = world.resource_mut::<EntityTreeFilterState>();
    state.filter_note = filter_note;
    state.filtered = filtered;
}

fn read_entity_tree(world: &World) -> Vec<FlatDiffTreeItem<EntityTreeRow>> {
    let sources = Sources::new(world);
    let roots = sources.roots();
    let expanded = world.resource::<EntityTreeExpanded>();
    let filtered = world.resource::<EntityTreeFilterState>().filtered.as_ref();

    let shown = ShownTree {
        sources: &sources,
        filter: filtered,
    };

    let estimated = roots.iter().map(|(_, r)| r.len() + 1).sum();
    let mut flat = Vec::with_capacity(estimated);
    for (source, root_entities) in &roots {
        let header_expanded = !expanded.collapsed_headers.contains(source);
        let has_children = root_entities.iter().any(|root| shown.keeps(root));
        flat.push(FlatDiffTreeItem {
            data: EntityTreeRow {
                id: EntityTreeNodeId::Header(*source),
                kind: EntityTreeRowKind::Header {
                    source: *source,
                    label: header_label(*source),
                },
            },
            depth: 0,
            has_children,
            expanded: header_expanded,
        });
        if header_expanded {
            for root in root_entities {
                if shown.keeps(root) {
                    push_entity_flat(&shown, &expanded.expanded, root, 1, &mut flat);
                }
            }
        }
    }
    flat
}

fn push_entity_flat(
    shown: &ShownTree,
    expanded_set: &HashSet<InspectableEntity>,
    entity: &InspectableEntity,
    depth: usize,
    out: &mut Vec<FlatDiffTreeItem<EntityTreeRow>>,
) {
    let Some(inspected_world) = shown.sources.get_world(entity.source) else {
        return;
    };
    let visible_kids = shown.children(entity);
    let expandable = !visible_kids.is_empty();
    let is_expanded = expanded_set.contains(entity);

    let label = shown.label(inspected_world, entity);
    let hidden = is_hidden(inspected_world, entity.entity);
    let eye = (entity.source == InspectorSource::Local)
        .then(|| inspected_world.get::<Visibility>(entity.entity))
        .flatten()
        .map(|visibility| *visibility == Visibility::Hidden);

    out.push(FlatDiffTreeItem {
        data: EntityTreeRow {
            id: EntityTreeNodeId::Entity(entity.clone()),
            kind: EntityTreeRowKind::Entity(EntityRowData {
                inspected: entity.entity,
                source: entity.source,
                label,
                expandable,
                hidden,
                eye,
            }),
        },
        depth,
        has_children: expandable,
        expanded: is_expanded,
    });

    if is_expanded && expandable {
        for child in &visible_kids {
            push_entity_flat(shown, expanded_set, child, depth + 1, out);
        }
    }
}

fn sync_entity_tree_filter_note(
    filter_state: Res<EntityTreeFilterState>,
    mut notes: Query<(&mut Text, &mut Node), With<EntityTreeFilterNote>>,
) {
    let display = match filter_state.filter_note {
        Some(_) => Display::Flex,
        None => Display::None,
    };
    for (mut label, mut node) in &mut notes {
        if node.display != display {
            node.display = display;
        }
        if let Some(text) = &filter_state.filter_note
            && label.0 != *text
        {
            label.0.clone_from(text);
        }
    }
}

struct EntityTreeRowHandler;

impl DiffHandler<FlatDiffTreeItem<EntityTreeRow>> for EntityTreeRowHandler {
    fn insert(
        &mut self,
        flat: &FlatDiffTreeItem<EntityTreeRow>,
        _world: &World,
        commands: &mut Commands,
    ) -> Entity {
        let row = commands.spawn_scene(entity_tree_row(flat)).id();
        if flat.expanded {
            commands.entity(row).insert(Expanded);
        }
        match &flat.data.kind {
            EntityTreeRowKind::Header { .. } => {
                commands.queue(move |world: &mut World| {
                    if let Some(parent) = world.get::<ChildOf>(row).map(ChildOf::parent)
                        && let Some(mut node) = world.get_mut::<Node>(parent)
                    {
                        node.row_gap = px(2);
                    }
                });
            }
            EntityTreeRowKind::Entity(data) => {
                if !data.label.matched.is_empty() {
                    let label = data.label.clone();
                    commands.queue(move |world: &mut World| {
                        if let Some(label_entity) = row_label_entity(world, row) {
                            write_label(world, label_entity, label);
                        }
                    });
                }
            }
        }
        row
    }

    fn update(
        &mut self,
        row: Entity,
        old: &FlatDiffTreeItem<EntityTreeRow>,
        new: &FlatDiffTreeItem<EntityTreeRow>,
        world: &World,
        commands: &mut Commands,
    ) -> Option<Entity> {
        let has_expanded = world.entity(row).contains::<Expanded>();
        if new.expanded != has_expanded {
            if new.expanded {
                commands.entity(row).insert(Expanded);
            } else {
                commands.entity(row).remove::<Expanded>();
            }
        }

        let EntityTreeRowKind::Entity(data) = &new.data.kind else {
            return None;
        };
        let old_data = match &old.data.kind {
            EntityTreeRowKind::Entity(old_data) => Some(old_data),
            _ => None,
        };

        if old_data.is_none_or(|o| o.eye != data.eye) || eye_state(world, row) != data.eye {
            if let Some(eye) = row_eye(world, row) {
                commands.entity(eye).try_despawn();
            }
            if let Some(hidden) = data.eye {
                let inspected = data.inspected;
                commands.queue(move |world: &mut World| {
                    spawn_eye(world, row, inspected, hidden);
                });
            }
        }

        if let Some(label_entity) = row_label_entity(world, row) {
            let color = row_label_color(data.hidden);
            let color_changed = world
                .get::<ThemeTextColor>(label_entity)
                .is_some_and(|current| current.0 != color);
            if color_changed {
                commands.entity(label_entity).insert(ThemeTextColor(color));
            }
            let label_changed = world.get::<InspectorRowLabel>(label_entity) != Some(&data.label);
            if label_changed || (color_changed && !data.label.matched.is_empty()) {
                let label = data.label.clone();
                commands.queue(move |world: &mut World| {
                    write_label(world, label_entity, label);
                });
            }
        }

        let level = new.depth as u32;
        let level_changed = world
            .get::<TreeItem>(row)
            .is_some_and(|item| item.level != level);
        let expandable_changed = world
            .get::<TreeItem>(row)
            .is_some_and(|item| item.expandable != data.expandable);
        if level_changed || expandable_changed {
            let expandable = data.expandable;
            commands.queue(move |world: &mut World| {
                if let Some(mut item) = world.get_mut::<TreeItem>(row) {
                    item.level = level;
                    item.expandable = expandable;
                }
                if expandable_changed {
                    show_leaf_dot(world, row, !expandable);
                }
            });
        }

        None
    }
}

fn entity_tree_row(flat: &FlatDiffTreeItem<EntityTreeRow>) -> Box<dyn Scene> {
    let level = flat.depth as u32;
    match &flat.data.kind {
        EntityTreeRowKind::Header { source, label } => {
            Box::new(header_row(*source, label.clone(), level))
        }
        EntityTreeRowKind::Entity(data) => entity_row(data, level),
    }
}

fn rank(item: &InspectorSource) -> i32 {
    match item {
        InspectorSource::Local => 1,
        #[cfg(feature = "remote")]
        InspectorSource::Remote(_) => 2,
    }
}

fn determine_sources_order(sources: &HashSet<InspectorSource>) -> Vec<InspectorSource> {
    let mut sources: Vec<InspectorSource> = sources.into_iter().copied().collect();

    sources.sort_by(|a, b| {
        rank(a).cmp(&rank(b)).then_with(|| match (a, b) {
            #[cfg(feature = "remote")]
            (InspectorSource::Remote(val_a), InspectorSource::Remote(val_b)) => val_a.cmp(val_b),
            _ => Ordering::Equal,
        })
    });

    sources
}

/// The inspected worlds in tree order, and the label priorities of the world the inspector runs
/// in.
struct Sources<'w> {
    inspectable_worlds: Vec<(InspectorSource, &'w World)>,
    priorities: Option<&'w LabelResolutionRegistry>,
}

impl<'w> Sources<'w> {
    fn new(world: &'w World) -> Self {
        let ordered = determine_sources_order(&world.resource::<InspectorSources>().sources);
        Self {
            inspectable_worlds: ordered
                .into_iter()
                .map(|source| (source, crate::world_to_inspect(world, &source)))
                .collect(),
            priorities: world.get_resource::<LabelResolutionRegistry>(),
        }
    }

    fn get_world(&self, want_kind: InspectorSource) -> Option<&'w World> {
        self.inspectable_worlds
            .iter()
            .find(|(kind, _)| *kind == want_kind)
            .map(|(_, world)| *world)
    }

    /// The shown root entities of each source, sorted by index.
    fn roots(&self) -> Vec<(InspectorSource, Vec<InspectableEntity>)> {
        self.inspectable_worlds
            .iter()
            .map(|(source, inspected)| {
                let mut roots: Vec<Entity> = inspected
                    .iter_entities()
                    .filter(|entity_ref| !entity_ref.contains::<ChildOf>())
                    .map(|entity_ref| entity_ref.id())
                    .filter(|entity| !is_excluded(inspected, *entity))
                    .collect();
                roots.sort_unstable_by_key(|root| root.index());
                let roots = roots
                    .into_iter()
                    .map(|root| InspectableEntity::new(root, *source))
                    .collect();
                (*source, roots)
            })
            .collect()
    }
}

/// The entities a filtered entity tree shows.
struct FilteredTree {
    /// The matches, up to [`MAX_FILTER_RESULTS`] in tree order, and all their ancestors.
    kept: HashSet<InspectableEntity>,
    /// The kept entities with a kept child.
    parents: HashSet<InspectableEntity>,
    /// The matched label chars of the kept matches whose label matched.
    highlights: HashMap<InspectableEntity, Vec<usize>>,
    /// The number of matches before the cap.
    total: usize,
}

impl FilteredTree {
    /// Matches every shown entity of the inspected worlds against `pattern`, walking the tree
    /// depth first.
    fn new(
        world: &World,
        roots: &[(InspectorSource, Vec<InspectableEntity>)],
        pattern: &FuzzyPattern,
    ) -> Self {
        let sources = Sources::new(world);
        let mut filter = Self {
            kept: HashSet::new(),
            parents: HashSet::new(),
            highlights: HashMap::new(),
            total: 0,
        };
        let mut matches = Vec::new();
        let mut component_matches = HashMap::new();
        let mut stack: Vec<InspectableEntity> = roots
            .iter()
            .flat_map(|(_, roots)| roots.iter().cloned())
            .rev()
            .collect();
        while let Some(entity) = stack.pop() {
            let Some(world) = sources.get_world(entity.source) else {
                continue;
            };
            if let Some(highlight) = entity_match(
                world,
                sources.priorities,
                pattern,
                &entity,
                &mut component_matches,
            ) {
                filter.total += 1;
                if matches.len() < MAX_FILTER_RESULTS {
                    if !highlight.is_empty() {
                        filter.highlights.insert(entity.clone(), highlight);
                    }
                    matches.push(entity.clone());
                }
            }
            stack.extend(
                visible_children(world, entity.entity)
                    .into_iter()
                    .rev()
                    .map(|child| InspectableEntity::new(child, entity.source)),
            );
        }

        for entity in matches {
            let Some(world) = sources.get_world(entity.source) else {
                continue;
            };
            let mut current = entity.entity;
            filter.kept.insert(entity.clone());
            while let Some(child_of) = world.get::<ChildOf>(current) {
                current = child_of.parent();
                let parent = InspectableEntity::new(current, entity.source);
                filter.parents.insert(parent.clone());
                if !filter.kept.insert(parent) {
                    break;
                }
            }
        }
        filter
    }
}

/// The entity tree to show: the whole hierarchy, or the entities a filter keeps.
struct ShownTree<'a> {
    sources: &'a Sources<'a>,
    filter: Option<&'a FilteredTree>,
}

impl ShownTree<'_> {
    fn keeps(&self, entity: &InspectableEntity) -> bool {
        self.filter
            .is_none_or(|filter| filter.kept.contains(entity))
    }

    fn children(&self, entity: &InspectableEntity) -> Vec<InspectableEntity> {
        let Some(world) = self.sources.get_world(entity.source) else {
            return Vec::new();
        };
        visible_children(world, entity.entity)
            .into_iter()
            .map(|child| InspectableEntity::new(child, entity.source))
            .filter(|child| self.keeps(child))
            .collect()
    }

    fn label(&self, world: &World, entity: &InspectableEntity) -> InspectorRowLabel {
        InspectorRowLabel {
            text: entity_label(world, self.sources.priorities, entity.entity),
            matched: self
                .filter
                .and_then(|filter| filter.highlights.get(entity))
                .cloned()
                .unwrap_or_default(),
        }
    }
}

/// The [`TreeItemChildren`] container inside `tree_view` that holds its root rows, or `tree_view`
/// itself when it has none.
#[cfg(test)]
pub(crate) fn rows_container(world: &World, tree_view: Entity) -> Entity {
    child_with::<TreeItemChildren>(world, tree_view).unwrap_or(tree_view)
}

/// Shows `label` on the `label_entity` of a row, rebuilding its highlighted spans.
///
/// The spans that are not highlighted take the label entity's [`ThemeTextColor`].
pub(crate) fn write_label(world: &mut World, label_entity: Entity, label: InspectorRowLabel) {
    let Ok(mut entity) = world.get_entity_mut(label_entity) else {
        return;
    };
    let color = entity.get::<ThemeTextColor>().map(|color| color.0.clone());
    entity.despawn_children();
    let text = match label.matched.is_empty() {
        true => label.text.clone(),
        false => {
            entity.with_children(|spans| {
                for (segment, matched) in segments(&label.text, &label.matched) {
                    match matched {
                        true => spans
                            .spawn((TextSpan::new(segment), ThemeTextColor(tokens::TEXT_ACCENT))),
                        false => match &color {
                            Some(color) => {
                                spans.spawn((TextSpan::new(segment), ThemeTextColor(color.clone())))
                            }
                            None => spans.spawn((TextSpan::new(segment), ThemedText)),
                        },
                    };
                }
            });
            String::new()
        }
    };
    entity.insert((Text(text), label));
}

/// The ancestors of the selected entity in its inspected world, if it still exists and is shown.
fn selection_ancestors(world: &World) -> Vec<InspectableEntity> {
    let Some(selected) = world
        .get_resource::<InspectorSelection>()
        .and_then(|selection| selection.0.clone())
    else {
        return Vec::new();
    };
    let inspected = crate::world_to_inspect(world, &selected.source);
    if is_excluded(inspected, selected.entity) {
        return Vec::new();
    }
    let mut ancestors = Vec::new();
    let mut current = selected.entity;
    while let Some(child_of) = inspected.get::<ChildOf>(current) {
        current = child_of.parent();
        ancestors.push(InspectableEntity::new(current, selected.source));
    }
    ancestors
}

/// Despawns every tree row, for when the inspected world is replaced and its entity ids no longer
/// mean the same entities.
#[cfg(feature = "remote")]
pub(crate) fn clear_rows(world: &mut World) {
    let rows: Vec<Entity> = world
        .query_filtered::<Entity, Or<(With<InspectorHeaderRow>, With<InspectorEntityRow>)>>()
        .iter(world)
        .collect();
    for row in rows {
        if let Ok(row) = world.get_entity_mut(row) {
            row.despawn();
        }
    }
    for mut slot in world
        .query_filtered::<&mut DiffSlot, With<EntityTreeSlot>>()
        .iter_mut(world)
    {
        slot.clear();
    }
    if let Some(mut expanded) = world.get_resource_mut::<EntityTreeExpanded>() {
        *expanded = EntityTreeExpanded::default();
    }
    if let Some(mut state) = world.get_resource_mut::<EntityTreeFilterState>() {
        state.expanded_before = None;
        state.auto_expanded.clear();
        state.filtered = None;
    }
}

/// Points the tree views' [`SelectedTreeItem`] at the row of the [`InspectorSelection`].
///
/// Rows are despawned whenever their entity is filtered out or misses the filter, so the tree's
/// [`SelectedTreeItem`] is cleared then and set again once the row is back.
/// [`InspectorSelection`] itself is left alone, and a selected header row stays selected while
/// nothing is inspected.
fn restore_selection(
    selection: Res<InspectorSelection>,
    rows: Query<(Entity, &InspectorEntityRow)>,
    headers: Query<(), With<InspectorHeaderRow>>,
    mut trees: Query<&mut SelectedTreeItem, With<InspectorTreeView>>,
) {
    let selection = selection.0.as_ref();
    let row = selection.and_then(|selected| {
        rows.iter()
            .find(|(_, row)| row.inspected == selected.entity && row.source == selected.source)
            .map(|(entity, _)| entity)
    });
    for mut selected in &mut trees {
        let header_selected = selected.0.is_some_and(|row| headers.contains(row));
        if selection.is_none() && header_selected {
            continue;
        }
        if selected.0 != row {
            selected.0 = row;
        }
    }
}

fn header_row(source: InspectorSource, label: String, level: u32) -> impl Scene + use<> {
    let indent = px(INDENT_STEP * level as f32);
    bsn! {
        template(move |_| Ok(InspectorHeaderRow { source }))
        FeathersTreeItem
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Stretch,
        }
        TreeItem {
            expandable: true,
            level: {level},
        }
        Children [
            FeathersTreeItemHeader
            Node {
                min_height: px(ROW_HEIGHT),
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(4),
                padding: UiRect {
                    left: px(ROW_PADDING),
                    right: px(3),
                    top: px(3),
                    bottom: px(3),
                },
                border_radius: BorderRadius::all(px(4)),
                margin: {UiRect::left(indent)},
            }
            Hovered
            ThemeBackgroundColor(tokens::LISTROW_BG)
            InheritableThemeTextColor(tokens::LISTROW_TEXT)
            template(|_| Ok(InheritableFont {
                font: FontSource::Families(fonts::SANS.into()),
                font_size: size::SMALL_FONT,
                weight: FontWeight::NORMAL,
            }))
            Children [
                FeathersTreeItemToggle
                TreeItemToggle
                Node {
                    width: px(12),
                    height: px(12),
                    display: Display::Flex,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                }
                InheritableThemeTextColor(tokens::BUTTON_TEXT)
                Children [
                    @icon(icons::CHEVRON_RIGHT)
                    FeathersTreeItemChevron
                    --
                    InspectorLeafDot
                    Node {
                        display: Display::None,
                        width: px(4),
                        height: px(4),
                        border_radius: BorderRadius::all(px(2)),
                    }
                    ThemeBackgroundColor(tokens::TEXT_DIM)
                    Pickable::IGNORE
                ]
                --
                @row_label(label)
            ]
        ]
    }
}

fn entity_row(data: &EntityRowData, level: u32) -> Box<dyn Scene> {
    let inspected = data.inspected;
    let source = data.source;
    let expandable = data.expandable;
    let hidden = data.hidden;
    let text = data.label.text.clone();
    let indent = px(INDENT_STEP * level as f32);
    let dot_display = if expandable {
        Display::None
    } else {
        Display::Flex
    };
    let label_color = row_label_color(hidden);
    if let Some(eye_hidden) = data.eye {
        let eye_image = if eye_hidden { EYE_CLOSED } else { EYE };
        Box::new(bsn! {
            template(move |_| Ok(InspectorEntityRow { inspected, source }))
            FeathersTreeItem
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Stretch,
            }
            TreeItem {
                expandable: {expandable},
                level: {level},
            }
            Children [
                FeathersTreeItemHeader
                Node {
                    min_height: px(ROW_HEIGHT),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(4),
                    padding: UiRect {
                        left: px(ROW_PADDING),
                        right: px(3),
                        top: px(3),
                        bottom: px(3),
                    },
                    border_radius: BorderRadius::all(px(4)),
                    margin: {UiRect::left(indent)},
                }
                Hovered
                ThemeBackgroundColor(tokens::LISTROW_BG)
                InheritableThemeTextColor(tokens::LISTROW_TEXT)
                template(|_| Ok(InheritableFont {
                    font: FontSource::Families(fonts::SANS.into()),
                    font_size: size::SMALL_FONT,
                    weight: FontWeight::NORMAL,
                }))
                Children [
                    FeathersTreeItemToggle
                    TreeItemToggle
                    Node {
                        width: px(12),
                        height: px(12),
                        display: Display::Flex,
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::Center,
                    }
                    InheritableThemeTextColor(tokens::BUTTON_TEXT)
                    Children [
                        @icon(icons::CHEVRON_RIGHT)
                        FeathersTreeItemChevron
                        --
                        InspectorLeafDot
                        Node {
                            display: {dot_display},
                            width: px(4),
                            height: px(4),
                            border_radius: BorderRadius::all(px(2)),
                        }
                        ThemeBackgroundColor(tokens::TEXT_DIM)
                        Pickable::IGNORE
                    ]
                    --
                    @row_label(text)
                    ThemeTextColor({label_color})
                    --
                    @icon(eye_image)
                    template(move |_| Ok(InspectorVisibilityToggle {
                        inspected,
                        hidden: eye_hidden,
                    }))
                    Node {
                        margin: UiRect::left(Val::Auto),
                        flex_shrink: 0.0,
                    }
                    on(toggle_visibility)
                ]
            ]
        })
    } else {
        Box::new(bsn! {
            template(move |_| Ok(InspectorEntityRow { inspected, source }))
            FeathersTreeItem
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Stretch,
            }
            TreeItem {
                expandable: {expandable},
                level: {level},
            }
            Children [
                FeathersTreeItemHeader
                Node {
                    min_height: px(ROW_HEIGHT),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(4),
                    padding: UiRect {
                        left: px(ROW_PADDING),
                        right: px(3),
                        top: px(3),
                        bottom: px(3),
                    },
                    border_radius: BorderRadius::all(px(4)),
                    margin: {UiRect::left(indent)},
                }
                Hovered
                ThemeBackgroundColor(tokens::LISTROW_BG)
                InheritableThemeTextColor(tokens::LISTROW_TEXT)
                template(|_| Ok(InheritableFont {
                    font: FontSource::Families(fonts::SANS.into()),
                    font_size: size::SMALL_FONT,
                    weight: FontWeight::NORMAL,
                }))
                Children [
                    FeathersTreeItemToggle
                    TreeItemToggle
                    Node {
                        width: px(12),
                        height: px(12),
                        display: Display::Flex,
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::Center,
                    }
                    InheritableThemeTextColor(tokens::BUTTON_TEXT)
                    Children [
                        @icon(icons::CHEVRON_RIGHT)
                        FeathersTreeItemChevron
                        --
                        InspectorLeafDot
                        Node {
                            display: {dot_display},
                            width: px(4),
                            height: px(4),
                            border_radius: BorderRadius::all(px(2)),
                        }
                        ThemeBackgroundColor(tokens::TEXT_DIM)
                        Pickable::IGNORE
                    ]
                    --
                    @row_label(text)
                    ThemeTextColor({label_color})
                ]
            ]
        })
    }
}

pub(crate) fn row_label(text: String) -> impl Scene {
    bsn! {
        InspectorRowLabel { text: {text.clone()} }
        @caption(text)
        Node {
            min_width: px(0),
            overflow: Overflow::clip(),
        }
        TextLayout {
            linebreak: LineBreak::NoWrap,
        }
    }
}

/// The text color of the label of a row, dimmed for an entity that is hidden.
fn row_label_color(hidden: bool) -> ThemeToken {
    if hidden {
        tokens::LISTROW_TEXT_DISABLED
    } else {
        tokens::LISTROW_TEXT
    }
}

/// Shows or hides the [`InspectorLeafDot`] of `row`.
fn show_leaf_dot(world: &mut World, row: Entity, show: bool) {
    let Some(dot) = child_with::<FeathersTreeItemHeader>(world, row)
        .and_then(|header| child_with::<FeathersTreeItemToggle>(world, header))
        .and_then(|toggle| child_with::<InspectorLeafDot>(world, toggle))
    else {
        return;
    };
    let display = if show { Display::Flex } else { Display::None };
    if let Some(mut node) = world.get_mut::<Node>(dot)
        && node.display != display
    {
        node.display = display;
    }
}

/// Reconciles container-level [`InspectorTreeGuide`] vertical run overlays and highlights the
/// guide sharing the selected row's parent scope.
pub fn update_tree_guides(
    changed: Query<
        (),
        Or<(
            Added<Selected>,
            Changed<SelectedTreeItem>,
            Changed<TreeItem>,
            Changed<FlatTreeViewport>,
            (With<TreeItemChildren>, Changed<Children>),
        )>,
    >,
    trees: Query<(Entity, Option<&FlatTreeViewport>), With<InspectorTreeView>>,
    children: Query<&Children>,
    containers: Query<(), With<TreeItemChildren>>,
    rows: Query<(&TreeItem, Has<Selected>)>,
    mut guides: Query<(&mut InspectorTreeGuide, &mut Node, &ThemeBackgroundColor)>,
    mut commands: Commands,
) {
    if changed.is_empty() {
        return;
    }

    let row_stride = ROW_HEIGHT + 2.0;

    for (tree, viewport) in &trees {
        let container = children
            .get(tree)
            .ok()
            .and_then(|c| c.iter().copied().find(|child| containers.contains(*child)))
            .unwrap_or(tree);
        let Ok(container_children) = children.get(container) else {
            continue;
        };

        let mut flat_rows: Vec<(u32, bool)> = Vec::new();
        let mut existing_guides: Vec<Entity> = Vec::new();
        for child in container_children.iter().copied() {
            if let Ok((item, selected)) = rows.get(child) {
                flat_rows.push((item.level, selected));
            } else if guides.contains(child) {
                existing_guides.push(child);
            }
        }

        let mut active_guide_level: Option<(usize, usize, u32)> = None;
        if let Some((sel_idx, &(sel_level, _))) =
            flat_rows.iter().enumerate().find(|(_, (_, sel))| *sel)
            && sel_level > 0
        {
            let parent_level = sel_level - 1;
            let mut start = sel_idx;
            while start > 0 && flat_rows[start - 1].0 > parent_level {
                start -= 1;
            }
            let mut end = sel_idx;
            while end + 1 < flat_rows.len() && flat_rows[end + 1].0 > parent_level {
                end += 1;
            }
            active_guide_level = Some((start, end, parent_level));
        }

        // Build contiguous vertical guide runs in a single O(R) pass.
        let mut runs: Vec<(u32, usize, usize, bool)> = Vec::new();
        let mut open: Vec<(u32, usize)> = Vec::new();
        for (idx, &(row_level, _)) in flat_rows.iter().enumerate() {
            while let Some(&(lvl, start)) = open.last() {
                if lvl >= row_level {
                    open.pop();
                    let end = idx - 1;
                    let active = active_guide_level.is_some_and(|(a_start, a_end, a_lvl)| {
                        a_lvl == lvl && start <= a_end && end >= a_start
                    });
                    runs.push((lvl, start, end, active));
                } else {
                    break;
                }
            }
            let next_lvl = open.last().map_or(0, |&(lvl, _)| lvl + 1);
            for lvl in next_lvl..row_level {
                open.push((lvl, idx));
            }
        }
        let last_idx = flat_rows.len().saturating_sub(1);
        while let Some((lvl, start)) = open.pop() {
            let active = active_guide_level.is_some_and(|(a_start, a_end, a_lvl)| {
                a_lvl == lvl && start <= a_end && last_idx >= a_start
            });
            runs.push((lvl, start, last_idx, active));
        }

        let top_offset = viewport
            .map(|v| v.spacer_heights(v.total_rows).0)
            .unwrap_or(0.0);

        for (i, &(level, start, end, active)) in runs.iter().enumerate() {
            let left = px(INDENT_STEP * level as f32 + ROW_PADDING + 0.5 * (TOGGLE_WIDTH - GUIDE_WIDTH));
            let top = px(top_offset + start as f32 * row_stride);
            let height = px((end - start + 1) as f32 * row_stride);
            let token = if active {
                tokens::TREE_GUIDE_SELECTED
            } else {
                tokens::TREE_GUIDE
            };

            if let Some(&guide_entity) = existing_guides.get(i) {
                if let Ok((mut guide, mut node, color)) = guides.get_mut(guide_entity) {
                    if guide.level != level {
                        guide.level = level;
                    }
                    if node.left != left {
                        node.left = left;
                    }
                    if node.top != top {
                        node.top = top;
                    }
                    if node.height != height {
                        node.height = height;
                    }
                    if color.0 != token {
                        commands
                            .entity(guide_entity)
                            .insert(ThemeBackgroundColor(token));
                    }
                }
            } else {
                commands.spawn((
                    InspectorTreeGuide { level },
                    Node {
                        position_type: PositionType::Absolute,
                        top,
                        left,
                        width: px(GUIDE_WIDTH),
                        height,
                        ..Default::default()
                    },
                    ThemeBackgroundColor(token),
                    Pickable::IGNORE,
                    ChildOf(container),
                ));
            }
        }

        for &extra in existing_guides.iter().skip(runs.len()) {
            commands.entity(extra).try_despawn();
        }
    }
}

/// Whether `entity` is hidden, by its own [`Visibility`] or by that of an ancestor.
fn is_hidden(world: &World, entity: Entity) -> bool {
    let mut current = entity;
    loop {
        match world.get::<Visibility>(current) {
            Some(Visibility::Hidden) => return true,
            Some(Visibility::Visible) => return false,
            _ => {}
        }
        match world.get::<ChildOf>(current) {
            Some(child_of) => current = child_of.parent(),
            None => return false,
        }
    }
}

fn is_excluded(world: &World, entity: Entity) -> bool {
    let Ok(entity_ref) = world.get_entity(entity) else {
        return true;
    };
    if entity_ref.contains::<IsResource>()
        || entity_ref.contains::<SystemIdMarker>()
        || entity_ref.contains::<Observer>()
    {
        return true;
    }
    inspector_ui_root(world, entity).is_none_or(|root| world.get::<InspectorUi>(root).is_some())
}

/// Whether `entity` is part of the inspector's own UI: it or an ancestor has [`InspectorUi`].
pub(crate) fn is_inspector_ui(world: &World, entity: Entity) -> bool {
    inspector_ui_root(world, entity).is_some_and(|root| world.get::<InspectorUi>(root).is_some())
}

/// The nearest of `entity` and its ancestors with [`InspectorUi`], or else its root. `None` when
/// one of them is missing.
fn inspector_ui_root(world: &World, entity: Entity) -> Option<Entity> {
    let mut current = entity;
    loop {
        let entity_ref = world.get_entity(current).ok()?;
        if entity_ref.contains::<InspectorUi>() {
            return Some(current);
        }
        match entity_ref.get::<ChildOf>() {
            Some(child_of) => current = child_of.parent(),
            None => return Some(current),
        }
    }
}

fn visible_children(world: &World, entity: Entity) -> Vec<Entity> {
    world
        .get::<Children>(entity)
        .map(|children| {
            children
                .iter()
                .copied()
                .filter(|child| !is_excluded(world, *child))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn header_label(source: InspectorSource) -> String {
    match source {
        InspectorSource::Local => "Local".to_string(),
        #[cfg(feature = "remote")]
        InspectorSource::Remote(rem) => format!("{}:{} ({})", rem.host.0, rem.port, rem.subapp),
    }
}

/// The label of `entity` in the inspected `world`, resolved with the label `priorities` of the
/// world the inspector runs in.
///
/// For a remote entity, only the components the remote app reported count, see
/// [`crate::remote::RemoteComponents`].
pub(crate) fn entity_label(
    world: &World,
    priorities: Option<&LabelResolutionRegistry>,
    entity: Entity,
) -> String {
    resolved_entity_label(world, priorities, entity).unwrap_or_else(|| entity.to_string())
}

pub(crate) fn resolved_entity_label(
    world: &World,
    priorities: Option<&LabelResolutionRegistry>,
    entity: Entity,
) -> Option<String> {
    let ids = shown_components(world, entity)?;

    let component_data: Vec<(ComponentId, String, Option<LabelDefinitionPriority>)> = ids
        .into_iter()
        .map(|component_id| {
            let priority = world
                .components()
                .get_info(component_id)
                .and_then(ComponentInfo::type_id)
                .and_then(|type_id| priorities?.get_priority_by_type_id(type_id));
            (
                component_id,
                crate::component_short_name(world, component_id),
                priority,
            )
        })
        .collect();

    let label_data: Vec<ComponentLabelData> = component_data
        .iter()
        .map(|(component_id, short_name, priority)| ComponentLabelData {
            component_id: *component_id,
            short_name: short_name.as_str(),
            label_definition_priority: *priority,
        })
        .collect();

    resolve_label(world, entity, &label_data).map(|label| label.label.as_str().to_string())
}

fn row_eye(world: &World, row: Entity) -> Option<Entity> {
    let header = child_with::<FeathersTreeItemHeader>(world, row)?;
    child_with::<InspectorVisibilityToggle>(world, header)
}

fn eye_state(world: &World, row: Entity) -> Option<bool> {
    row_eye(world, row)
        .and_then(|eye| world.get::<InspectorVisibilityToggle>(eye))
        .map(|toggle| toggle.hidden)
}

fn eye(hidden: bool) -> impl Scene {
    let image = if hidden { EYE_CLOSED } else { EYE };
    bsn! {
        @icon(image)
        Node {
            margin: UiRect::left(Val::Auto),
            flex_shrink: 0.0,
        }
    }
}

fn spawn_eye(world: &mut World, row: Entity, inspected: Entity, hidden: bool) {
    let Some(header) = child_with::<FeathersTreeItemHeader>(world, row) else {
        return;
    };
    match world.spawn_scene(eye(hidden)) {
        Ok(mut eye) => {
            eye.insert((
                InspectorVisibilityToggle { inspected, hidden },
                ChildOf(header),
            ))
            .observe(toggle_visibility);
        }
        Err(error) => warn!("failed to spawn an inspector visibility toggle: {error}"),
    }
}

fn toggle_visibility(
    mut click: On<PointerClick>,
    toggles: Query<&InspectorVisibilityToggle>,
    mut visibilities: Query<&mut Visibility>,
    mut sync: ResMut<EntityTreeSync>,
) {
    if click.button != PointerButton::Primary {
        return;
    }
    click.propagate(false);
    let Ok(toggle) = toggles.get(click.entity) else {
        return;
    };
    let Ok(mut visibility) = visibilities.get_mut(toggle.inspected) else {
        return;
    };
    *visibility = if *visibility == Visibility::Hidden {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    sync.set_dirty();
}

/// The components of `entity` the inspector shows, see [`entity_label`].
fn shown_components(world: &World, entity: Entity) -> Option<Vec<ComponentId>> {
    let entity_ref = world.get_entity(entity).ok()?;
    #[cfg(feature = "remote")]
    if let Some(record) = entity_ref.get::<crate::remote::RemoteComponents>() {
        return Some(record.reported().collect());
    }
    Some(entity_ref.archetype().components().to_vec())
}

/// Matches the label of `entity`, then the short names of its shown components, against
/// `pattern`, returning the matched label chars, which are empty for a component match.
///
/// `component_matches` caches whether each component name matched.
///
/// [`Name`] and the hierarchy components are not matched by name, since nearly every entity has
/// one, and neither are components whose type name is unknown.
fn entity_match(
    world: &World,
    priorities: Option<&LabelResolutionRegistry>,
    pattern: &FuzzyPattern,
    entity: &InspectableEntity,
    component_matches: &mut HashMap<(InspectorSource, ComponentId), bool>,
) -> Option<Vec<usize>> {
    let label = entity_label(world, priorities, entity.entity);
    if let Some(matched) = pattern.match_str(&label) {
        return Some(matched.indices);
    }
    let skipped = [
        world.component_id::<Name>(),
        world.component_id::<ChildOf>(),
        world.component_id::<Children>(),
    ];
    shown_components(world, entity.entity)
        .unwrap_or_default()
        .into_iter()
        .any(|component_id| {
            *component_matches
                .entry((entity.source, component_id))
                .or_insert_with(|| {
                    !skipped.contains(&Some(component_id))
                        && has_known_name(world, component_id)
                        && pattern
                            .score(&crate::component_short_name(world, component_id))
                            .is_some()
                })
        })
        .then(Vec::new)
}

/// Returns true if the component's name is its real type name. Unregistered types have no real
/// name unless the `debug` feature is on.
fn has_known_name(world: &World, component_id: ComponentId) -> bool {
    DebugName::ENABLED
        || world
            .components()
            .get_info(component_id)
            .and_then(ComponentInfo::type_id)
            .zip(world.get_resource::<AppTypeRegistry>())
            .is_some_and(|(type_id, registry)| registry.read().contains(type_id))
}

pub(crate) fn row_label_entity(world: &World, row: Entity) -> Option<Entity> {
    let header = child_with::<FeathersTreeItemHeader>(world, row)?;
    child_with::<InspectorRowLabel>(world, header)
}

fn child_with<C: Component>(world: &World, entity: Entity) -> Option<Entity> {
    world
        .get::<Children>(entity)?
        .iter()
        .copied()
        .find(|child| {
            world
                .get_entity(*child)
                .is_ok_and(|child| child.contains::<C>())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InspectorPlugin;
    use bevy_app::{App, TaskPoolPlugin};
    use bevy_asset::{AssetApp, AssetPlugin};

    fn test_app() -> App {
        let mut app = App::new();
        app.add_plugins((
            TaskPoolPlugin::default(),
            bevy_time::TimePlugin,
            AssetPlugin::default(),
            bevy_scene::ScenePlugin,
            InspectorPlugin,
        ));
        app.init_asset::<bevy_image::Image>();
        app.init_asset::<bevy_text::Font>();
        app
    }

    fn header_rows(world: &World, tree: Entity) -> Vec<(Entity, InspectorSource)> {
        world
            .get::<Children>(rows_container(world, tree))
            .map(|children| {
                children
                    .iter()
                    .copied()
                    .filter_map(|child| {
                        world
                            .get::<InspectorHeaderRow>(child)
                            .map(|f| (child, f.source))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn local_header(headers: &Vec<(Entity, InspectorSource)>) -> Option<Entity> {
        for (e, is) in headers {
            if *is == InspectorSource::Local {
                return Some(*e);
            }
        }
        None
    }

    fn row_sources(world: &World, row: Entity) -> Vec<Entity> {
        let Some(parent_level) = world.get::<TreeItem>(row).map(|item| item.level) else {
            return Vec::new();
        };
        let Some(container) = world.get::<ChildOf>(row).map(ChildOf::parent) else {
            return Vec::new();
        };
        let Some(children) = world.get::<Children>(container) else {
            return Vec::new();
        };
        let Some(pos) = children.iter().position(|&child| child == row) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &child in children.iter().skip(pos + 1) {
            let Some(item) = world.get::<TreeItem>(child) else {
                continue;
            };
            if item.level <= parent_level {
                break;
            }
            if item.level == parent_level + 1
                && let Some(entity_row) = world.get::<InspectorEntityRow>(child)
            {
                out.push(entity_row.inspected);
            }
        }
        out
    }

    #[test]
    fn excludes_inspector_ui_and_its_descendants() {
        let mut world = World::new();
        let panel = world.spawn(InspectorUi).id();
        let inner = world.spawn(ChildOf(panel)).id();
        let subject = world.spawn_empty().id();

        let nested_panel = world.spawn((InspectorUi, ChildOf(subject))).id();

        assert!(is_excluded(&world, panel));
        assert!(is_excluded(&world, inner));
        assert!(!is_excluded(&world, subject));
        assert!(is_excluded(&world, nested_panel));
    }

    #[test]
    fn nested_inspector_ui_entities_stay_hidden() {
        let mut world = World::new();
        let panel = world.spawn(InspectorUi).id();
        let nested = world.spawn((InspectorUi, ChildOf(panel))).id();
        let nested_inner = world.spawn(ChildOf(nested)).id();

        assert!(is_excluded(&world, panel));
        assert!(is_excluded(&world, nested));
        assert!(is_excluded(&world, nested_inner));
    }

    #[cfg(feature = "remote")]
    #[test]
    fn shows_the_inspected_world_only() {
        use crate::{
            remote::{
                tests::{apply, row},
                RemoteSource,
            },
            WorldKind,
        };
        use serde_json::json;

        let mut app = test_app();
        app.register_type::<ChildOf>().register_type::<Name>();
        app.insert_resource(InspectorSources::remote_main("localhost", 1));
        app.update();

        let panel = app.world_mut().spawn(InspectorUi).id();
        let tree = app
            .world_mut()
            .spawn((InspectorTreeView, ChildOf(panel)))
            .id();
        app.world_mut().spawn((EntityTreeSlot, ChildOf(tree)));
        let local = app.world_mut().spawn(Name::new("Local")).id();
        let parent = Entity::from_raw_u32(40).unwrap();
        let child = Entity::from_raw_u32(41).unwrap();
        apply(
            app.world_mut(),
            alloc::vec![
                row(parent, json!({ "bevy_ecs::name::Name": "Remote" })),
                row(child, json!({ "bevy_ecs::hierarchy::ChildOf": parent })),
            ],
        );
        app.update();

        let remote = InspectorSource::Remote(RemoteSource::new("localhost", 1, WorldKind::Main));
        let remote_header = header_rows(app.world(), tree)
            .into_iter()
            .find_map(|(header, source)| (source == remote).then_some(header))
            .unwrap();
        assert_eq!(row_sources(app.world(), remote_header), [parent]);
        let row = find_entity_row(app.world(), parent, remote).unwrap();
        let label = row_label_entity(app.world(), row).unwrap();
        assert_eq!(app.world().get::<Text>(label).unwrap().0, "Remote");
        assert!(app.world().get::<TreeItem>(row).unwrap().expandable);

        app.insert_resource(InspectorSources::local());
        app.update();
        app.world_mut().resource_mut::<EntityTreeSync>().set_dirty();
        app.update();
        let headers = header_rows(app.world(), tree);
        let local_header = local_header(&headers);
        let sources = row_sources(app.world(), local_header.unwrap());
        assert!(sources.contains(&local));
        assert!(!sources.contains(&parent));
    }

    #[test]
    fn revealing_a_row_scrolls_it_into_view() {
        #[derive(Resource, Default)]
        struct Scrolled(usize);

        let mut app = test_app();
        let panel = app.world_mut().spawn(InspectorUi).id();
        let tree = app
            .world_mut()
            .spawn((InspectorTreeView, ChildOf(panel)))
            .id();
        app.world_mut().spawn((EntityTreeSlot, ChildOf(tree)));
        let target = app.world_mut().spawn(Name::new("Target")).id();
        app.init_resource::<Scrolled>();
        app.world_mut()
            .add_observer(|_: On<ScrollIntoView>, mut scrolled: ResMut<Scrolled>| scrolled.0 += 1);
        app.update();
        app.world_mut().resource_mut::<EntityTreeSync>().set_dirty();
        app.update();

        let row = find_entity_row(app.world(), target, InspectorSource::Local).unwrap();
        let header = child_with::<FeathersTreeItemHeader>(app.world(), row).unwrap_or(row);
        app.world_mut().entity_mut(header).insert(ComputedNode {
            size: bevy_math::Vec2::splat(10.0),
            ..ComputedNode::default()
        });
        app.world_mut().resource_mut::<InspectorSelection>().0 =
            Some(InspectableEntity::new(target, InspectorSource::Local));
        app.world_mut().resource_mut::<TreeReveal>().0 = Some(target);
        app.update();

        assert_eq!(app.world().resource::<Scrolled>().0, 1);
        assert!(app.world().resource::<TreeReveal>().0.is_none());
    }

    #[test]
    fn revealing_an_entity_without_a_row_stops_asking() {
        let mut app = test_app();
        let panel = app.world_mut().spawn(InspectorUi).id();
        app.world_mut().spawn((InspectorTreeView, ChildOf(panel)));
        let hidden_ui = app.world_mut().spawn(InspectorUi).id();
        let excluded = app
            .world_mut()
            .spawn((Name::new("Excluded"), ChildOf(hidden_ui)))
            .id();
        app.update();

        app.world_mut().resource_mut::<InspectorSelection>().0 =
            Some(InspectableEntity::new(excluded, InspectorSource::Local));
        app.world_mut().resource_mut::<TreeReveal>().0 = Some(excluded);
        app.update();

        assert!(app.world().resource::<TreeReveal>().0.is_none());
    }

    #[test]
    fn diffs_many_rows_against_the_expected_set() {
        let mut app = test_app();
        let panel = app.world_mut().spawn(InspectorUi).id();
        let tree = app
            .world_mut()
            .spawn((InspectorTreeView, ChildOf(panel)))
            .id();
        app.world_mut().spawn((EntityTreeSlot, ChildOf(tree)));
        let roots: Vec<Entity> = (0..500)
            .map(|index| app.world_mut().spawn(Name::new(format!("{index}"))).id())
            .collect();
        app.update();
        app.world_mut().resource_mut::<EntityTreeSync>().set_dirty();
        app.update();
        let headers = header_rows(app.world(), tree);
        let local_header = local_header(&headers).unwrap();
        assert_eq!(row_sources(app.world(), local_header).len(), 500);

        for root in roots.iter().step_by(2) {
            app.world_mut().entity_mut(*root).despawn();
        }
        app.world_mut().resource_mut::<EntityTreeSync>().set_dirty();
        app.update();

        let sources = row_sources(app.world(), local_header);
        assert_eq!(sources.len(), 250);
        assert!(roots
            .iter()
            .skip(1)
            .step_by(2)
            .all(|root| sources.contains(root)));
    }

    #[test]
    fn syncs_root_rows_with_the_world() {
        let mut app = test_app();
        let panel = app.world_mut().spawn(InspectorUi).id();
        let tree = app
            .world_mut()
            .spawn((InspectorTreeView, ChildOf(panel)))
            .id();
        app.world_mut().spawn((EntityTreeSlot, ChildOf(tree)));
        let parent = app.world_mut().spawn(Name::new("Parent")).id();
        app.world_mut().spawn((Name::new("Child"), ChildOf(parent)));
        let sibling = app.world_mut().spawn(Name::new("Sibling")).id();

        app.update();
        app.world_mut().resource_mut::<EntityTreeSync>().set_dirty();
        app.update();

        let headers = header_rows(app.world(), tree);
        let local_header = local_header(&headers).unwrap();
        let sources = row_sources(app.world(), local_header);
        assert_eq!(sources.len(), 2);
        assert!(!sources.contains(&panel));
        assert!(sources.contains(&parent));
        assert!(sources.contains(&sibling));
        let parent_row = find_entity_row(app.world(), parent, InspectorSource::Local).unwrap();
        assert!(app.world().get::<TreeItem>(parent_row).unwrap().expandable);
        let sibling_row = find_entity_row(app.world(), sibling, InspectorSource::Local).unwrap();
        assert!(!app.world().get::<TreeItem>(sibling_row).unwrap().expandable);

        app.world_mut().entity_mut(sibling).despawn();
        app.world_mut().resource_mut::<EntityTreeSync>().set_dirty();
        app.update();

        let sources = row_sources(app.world(), local_header);
        assert_eq!(sources.len(), 1);
        assert!(sources.contains(&parent));
        assert!(find_entity_row(app.world(), sibling, InspectorSource::Local).is_none());
    }

    fn spawn_tree(app: &mut App) -> (Entity, Entity) {
        let panel = app.world_mut().spawn(InspectorUi).id();
        let tree = app
            .world_mut()
            .spawn((
                InspectorTreeView,
                bevy_ui_widgets::FlatTreeView::default(),
                ChildOf(panel),
            ))
            .id();
        let container = app.world_mut().spawn((TreeItemChildren, ChildOf(tree))).id();
        app.world_mut().spawn((EntityTreeSlot, ChildOf(container)));
        app.world_mut()
            .entity_mut(tree)
            .observe(inspector_tree_selected)
            .observe(inspector_tree_expanded);
        (panel, tree)
    }

    fn sync(app: &mut App) {
        app.world_mut().resource_mut::<EntityTreeSync>().set_dirty();
        app.update();
    }

    fn set_filter(app: &mut App, query: &str) {
        app.world_mut().resource_mut::<EntityTreeFilter>().0 = query.to_string();
        app.update();
    }

    fn local_rows(app: &App, tree: Entity) -> Vec<Entity> {
        let headers = header_rows(app.world(), tree);
        row_sources(app.world(), local_header(&headers).unwrap())
    }

    fn row_of(app: &App, inspected: Entity) -> Entity {
        find_entity_row(app.world(), inspected, InspectorSource::Local).unwrap()
    }

    fn has_row(app: &App, inspected: Entity) -> bool {
        find_entity_row(app.world(), inspected, InspectorSource::Local).is_some()
    }

    fn child_rows(app: &App, inspected: Entity) -> Vec<Entity> {
        row_sources(app.world(), row_of(app, inspected))
    }

    fn is_expanded(app: &App, inspected: Entity) -> bool {
        app.world().entity(row_of(app, inspected)).contains::<Expanded>()
    }

    fn label_of(app: &App, inspected: Entity) -> InspectorRowLabel {
        let label = row_label_entity(app.world(), row_of(app, inspected)).unwrap();
        app.world().get::<InspectorRowLabel>(label).unwrap().clone()
    }

    fn label_text(app: &App, inspected: Entity) -> String {
        let label = row_label_entity(app.world(), row_of(app, inspected)).unwrap();
        app.world().get::<Text>(label).unwrap().0.clone()
    }

    fn label_spans(app: &App, inspected: Entity) -> Vec<(String, bool)> {
        let label = row_label_entity(app.world(), row_of(app, inspected)).unwrap();
        app.world()
            .get::<Children>(label)
            .map(|spans| {
                spans
                    .iter()
                    .map(|span| {
                        let span = app.world().entity(*span);
                        (
                            span.get::<TextSpan>().unwrap().0.clone(),
                            span.get::<ThemeTextColor>()
                                .is_some_and(|color| color.0 == tokens::TEXT_ACCENT),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn expand(app: &mut App, inspected: Entity) {
        app.world_mut()
            .resource_mut::<EntityTreeExpanded>()
            .expanded
            .insert(InspectableEntity::new(inspected, InspectorSource::Local));
        sync(app);
    }

    fn select(app: &mut App, tree: Entity, inspected: Entity) {
        let row = row_of(app, inspected);
        app.world_mut().trigger(ValueChange {
            source: tree,
            value: Some(row),
            is_final: true,
        });
    }

    fn selected_row(app: &App, tree: Entity) -> Option<Entity> {
        app.world().get::<SelectedTreeItem>(tree).unwrap().0
    }

    #[derive(Component, Reflect)]
    #[reflect(Component)]
    struct Health;

    #[test]
    fn filter_shows_matches_with_their_ancestors_expanded() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let player = app.world_mut().spawn(Name::new("Player")).id();
        app.world_mut().spawn((Name::new("Sword"), ChildOf(player)));
        let level = app.world_mut().spawn(Name::new("Level")).id();
        let room = app
            .world_mut()
            .spawn((Name::new("Room"), ChildOf(level)))
            .id();
        let enemy = app
            .world_mut()
            .spawn((Name::new("Enemy Player"), ChildOf(room)))
            .id();
        app.world_mut().spawn((Name::new("Wall"), ChildOf(room)));
        app.world_mut().spawn((Name::new("Door"), ChildOf(level)));
        sync(&mut app);
        assert_eq!(local_rows(&app, tree), [player, level]);

        set_filter(&mut app, "  pLaYeR ");
        assert_eq!(local_rows(&app, tree), [player, level]);
        assert!(is_expanded(&app, level));
        assert!(is_expanded(&app, room));
        assert_eq!(child_rows(&app, level), [room]);
        assert_eq!(child_rows(&app, room), [enemy]);
        assert!(label_of(&app, room).matched.is_empty());

        let player_row = row_of(&app, player);
        assert!(!app.world().get::<TreeItem>(player_row).unwrap().expandable);
        assert!(!app.world().entity(player_row).contains::<Expanded>());
        let enemy_row = row_of(&app, enemy);
        assert!(!app.world().get::<TreeItem>(enemy_row).unwrap().expandable);

        set_filter(&mut app, "enemy");
        assert_eq!(local_rows(&app, tree), [level]);
        assert_eq!(child_rows(&app, room), [enemy]);
        assert!(!has_row(&app, player));
    }

    #[test]
    fn filter_re_expands_ancestors_collapsed_by_the_user() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let level = app.world_mut().spawn(Name::new("Level")).id();
        let target = app
            .world_mut()
            .spawn((Name::new("Target"), ChildOf(level)))
            .id();
        sync(&mut app);

        set_filter(&mut app, "targ");
        assert_eq!(local_rows(&app, tree), [level]);
        assert!(is_expanded(&app, level));
        let level_row = row_of(&app, level);
        app.world_mut().trigger(TreeItemExpandChange {
            tree,
            item: level_row,
            expanded: false,
        });
        app.update();
        assert!(!is_expanded(&app, level));

        set_filter(&mut app, "target");
        assert!(is_expanded(&app, level));
        assert_eq!(child_rows(&app, level), [target]);
    }

    #[test]
    fn filter_matches_fuzzily_and_highlights_the_label() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let light = app.world_mut().spawn(Name::new("SpotLight")).id();
        app.world_mut().spawn(Name::new("Camera"));

        set_filter(&mut app, "slt");
        assert_eq!(local_rows(&app, tree), [light]);
        assert_eq!(label_of(&app, light).matched, [0, 4, 8]);
        assert_eq!(
            label_spans(&app, light),
            [
                ("S".to_string(), true),
                ("pot".to_string(), false),
                ("L".to_string(), true),
                ("igh".to_string(), false),
                ("t".to_string(), true),
            ]
        );
        assert_eq!(label_text(&app, light), "");

        set_filter(&mut app, "");
        assert_eq!(label_of(&app, light).matched, Vec::<usize>::new());
        assert!(label_spans(&app, light).is_empty());
        assert_eq!(label_text(&app, light), "SpotLight");
    }

    #[test]
    fn filter_matches_component_names_without_highlight() {
        let mut app = test_app();
        app.register_type::<Health>();
        let (_, tree) = spawn_tree(&mut app);
        let alpha = app.world_mut().spawn((Name::new("Alpha"), Health)).id();
        app.world_mut().spawn(Name::new("Beta"));

        set_filter(&mut app, "hlth");
        assert_eq!(local_rows(&app, tree), [alpha]);
        assert!(label_of(&app, alpha).matched.is_empty());
        assert!(label_spans(&app, alpha).is_empty());
        assert_eq!(label_text(&app, alpha), "Alpha");
    }

    #[test]
    fn filter_ignores_name_and_hierarchy_component_names() {
        let mut app = test_app();
        app.register_type::<Name>()
            .register_type::<ChildOf>()
            .register_type::<Children>();
        let (_, tree) = spawn_tree(&mut app);
        let parent = app.world_mut().spawn(Name::new("Alpha")).id();
        app.world_mut().spawn((Name::new("Beta"), ChildOf(parent)));

        for query in ["name", "childof", "children"] {
            set_filter(&mut app, query);
            assert!(local_rows(&app, tree).is_empty(), "{query}");
        }
    }

    #[test]
    fn filter_skips_excluded_entities() {
        let mut app = test_app();
        let (panel, tree) = spawn_tree(&mut app);
        app.world_mut().spawn((Name::new("Hidden"), ChildOf(panel)));
        let shown = app.world_mut().spawn(Name::new("Hidden too")).id();

        set_filter(&mut app, "hidden");
        assert_eq!(local_rows(&app, tree), [shown]);
    }

    #[test]
    fn clearing_the_filter_restores_the_expanded_rows() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let parent = app.world_mut().spawn(Name::new("Parent")).id();
        let child = app
            .world_mut()
            .spawn((Name::new("Child"), ChildOf(parent)))
            .id();
        let grandchild = app
            .world_mut()
            .spawn((Name::new("Grandchild"), ChildOf(child)))
            .id();
        let other = app.world_mut().spawn(Name::new("Other")).id();
        let leaf = app
            .world_mut()
            .spawn((Name::new("Leafy"), ChildOf(other)))
            .id();
        sync(&mut app);
        expand(&mut app, parent);
        expand(&mut app, child);
        assert_eq!(child_rows(&app, child), [grandchild]);

        set_filter(&mut app, "leafy");
        assert_eq!(local_rows(&app, tree), [other]);
        assert_eq!(child_rows(&app, other), [leaf]);

        set_filter(&mut app, "");
        assert_eq!(local_rows(&app, tree), [parent, other]);
        assert!(is_expanded(&app, parent));
        assert!(is_expanded(&app, child));
        assert_eq!(child_rows(&app, parent), [child]);
        assert_eq!(child_rows(&app, child), [grandchild]);
        assert!(!app
            .world()
            .entity(row_of(&app, other))
            .contains::<Expanded>());
    }

    #[test]
    fn restores_only_rows_whose_entities_still_exist() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let parent = app.world_mut().spawn(Name::new("Parent")).id();
        app.world_mut().spawn((Name::new("Child"), ChildOf(parent)));
        sync(&mut app);
        expand(&mut app, parent);

        set_filter(&mut app, "child");
        app.world_mut().entity_mut(parent).despawn();
        set_filter(&mut app, "");
        assert!(local_rows(&app, tree).is_empty());
    }

    #[test]
    fn rows_the_user_expands_while_filtering_are_kept() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let level = app.world_mut().spawn(Name::new("Level")).id();
        let room = app
            .world_mut()
            .spawn((Name::new("Room"), ChildOf(level)))
            .id();
        app.world_mut().spawn((Name::new("Target"), ChildOf(room)));
        sync(&mut app);
        expand(&mut app, level);
        assert!(has_row(&app, room));
        assert!(!is_expanded(&app, room));

        set_filter(&mut app, "target");
        let room_row = row_of(&app, room);
        app.world_mut().trigger(TreeItemExpandChange {
            tree,
            item: room_row,
            expanded: true,
        });
        app.update();

        set_filter(&mut app, "");
        assert!(is_expanded(&app, level));
        assert!(is_expanded(&app, room));
    }

    #[test]
    fn clearing_the_filter_follows_entities_that_changed_parents() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let first = app.world_mut().spawn(Name::new("First")).id();
        let second = app.world_mut().spawn(Name::new("Second")).id();
        let moved = app
            .world_mut()
            .spawn((Name::new("Moved"), ChildOf(first)))
            .id();
        let stay = app
            .world_mut()
            .spawn((Name::new("Stay"), ChildOf(second)))
            .id();
        sync(&mut app);
        expand(&mut app, first);

        set_filter(&mut app, "moved");
        assert_eq!(child_rows(&app, first), [moved]);
        app.world_mut().entity_mut(moved).insert(ChildOf(second));
        sync(&mut app);
        assert_eq!(local_rows(&app, tree), [second]);
        assert_eq!(child_rows(&app, second), [moved]);

        set_filter(&mut app, "");
        assert_eq!(local_rows(&app, tree), [first, second]);
        assert!(child_rows(&app, first).is_empty());
        assert!(!app
            .world()
            .entity(row_of(&app, second))
            .contains::<Expanded>());
        expand(&mut app, second);
        assert_eq!(child_rows(&app, second), [stay, moved]);
    }

    #[test]
    fn selection_survives_filtering() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let parent = app.world_mut().spawn(Name::new("Parent")).id();
        let target = app
            .world_mut()
            .spawn((Name::new("Target"), ChildOf(parent)))
            .id();
        app.world_mut().spawn(Name::new("Other"));
        sync(&mut app);
        let selected = Some(InspectableEntity::new(target, InspectorSource::Local));

        set_filter(&mut app, "target");
        select(&mut app, tree, target);
        assert_eq!(app.world().resource::<InspectorSelection>().0, selected);

        set_filter(&mut app, "");
        assert_eq!(selected_row(&app, tree), Some(row_of(&app, target)));
        assert_eq!(app.world().resource::<InspectorSelection>().0, selected);

        set_filter(&mut app, "other");
        assert_eq!(selected_row(&app, tree), None);
        assert_eq!(app.world().resource::<InspectorSelection>().0, selected);
    }

    #[test]
    fn clearing_the_filter_reveals_the_selection() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let level = app.world_mut().spawn(Name::new("Level")).id();
        let room = app
            .world_mut()
            .spawn((Name::new("Room"), ChildOf(level)))
            .id();
        let target = app
            .world_mut()
            .spawn((Name::new("Target"), ChildOf(room)))
            .id();
        let other = app.world_mut().spawn(Name::new("Other")).id();
        app.world_mut().spawn((Name::new("Item"), ChildOf(other)));
        sync(&mut app);

        set_filter(&mut app, "target");
        select(&mut app, tree, target);
        set_filter(&mut app, "item");
        assert!(!has_row(&app, target));

        set_filter(&mut app, "");
        assert!(is_expanded(&app, level));
        assert!(is_expanded(&app, room));
        assert_eq!(child_rows(&app, room), [target]);
        assert!(!app
            .world()
            .entity(row_of(&app, other))
            .contains::<Expanded>());
        assert_eq!(selected_row(&app, tree), Some(row_of(&app, target)));

        sync(&mut app);
        assert!(is_expanded(&app, room));

        app.world_mut().entity_mut(target).despawn();
        set_filter(&mut app, "room");
        set_filter(&mut app, "");
        assert!(is_expanded(&app, room));
    }

    #[test]
    fn caps_the_filtered_matches_in_tree_order() {
        let mut app = test_app();
        let (panel, tree) = spawn_tree(&mut app);
        let note = app
            .world_mut()
            .spawn((
                EntityTreeFilterNote,
                Text::default(),
                Node::default(),
                ChildOf(panel),
            ))
            .id();
        let group = app.world_mut().spawn(Name::new("Group")).id();
        let items: Vec<Entity> = (0..MAX_FILTER_RESULTS + 20)
            .map(|index| {
                app.world_mut()
                    .spawn((Name::new(format!("Item {index}")), ChildOf(group)))
                    .id()
            })
            .collect();

        set_filter(&mut app, "item");
        assert_eq!(local_rows(&app, tree), [group]);
        assert_eq!(child_rows(&app, group), items[..MAX_FILTER_RESULTS]);
        assert_eq!(
            app.world().get::<Node>(note).unwrap().display,
            Display::Flex
        );
        assert_eq!(
            app.world().get::<Text>(note).unwrap().0,
            format!("Showing {MAX_FILTER_RESULTS} of {} matches", items.len())
        );

        set_filter(&mut app, "item 7");
        assert!(child_rows(&app, group).len() < MAX_FILTER_RESULTS);
        assert_eq!(
            app.world().get::<Node>(note).unwrap().display,
            Display::None
        );
    }

    #[test]
    fn the_selection_is_found_when_it_starts_matching() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let entity = app.world_mut().spawn(Name::new("Alpha")).id();
        sync(&mut app);
        select(&mut app, tree, entity);

        set_filter(&mut app, "bravo");
        assert_eq!(selected_row(&app, tree), None);

        app.world_mut()
            .entity_mut(entity)
            .insert(Name::new("Bravo"));
        sync(&mut app);
        assert_eq!(selected_row(&app, tree), Some(row_of(&app, entity)));
    }

    #[test]
    fn clearing_the_filter_restores_the_row_order() {
        let mut app = test_app();
        let (_, tree) = spawn_tree(&mut app);
        let first = app.world_mut().spawn(Name::new("First")).id();
        let second = app.world_mut().spawn(Name::new("Second")).id();
        sync(&mut app);

        set_filter(&mut app, "second");
        assert_eq!(local_rows(&app, tree), [second]);
        set_filter(&mut app, "");
        assert_eq!(local_rows(&app, tree), [first, second]);
        let headers = header_rows(app.world(), tree);
        let header = local_header(&headers).unwrap();
        let children = app.world().get::<Children>(header).unwrap();
        assert!(app
            .world()
            .entity(children[0])
            .contains::<FeathersTreeItemHeader>());
    }

    #[test]
    fn filter_input_shows_a_query_set_by_the_app() {
        let mut app = test_app();
        app.add_plugins(bevy_text::TextPlugin);
        let input = app
            .world_mut()
            .spawn((EntityTreeFilterInput, EditableText::default()))
            .observe(inspector_tree_filter_changed)
            .id();
        app.update();

        set_filter(&mut app, "player");
        assert_eq!(
            app.world().get::<EditableText>(input).unwrap().value(),
            "player"
        );
        set_filter(&mut app, "");
        assert_eq!(app.world().get::<EditableText>(input).unwrap().value(), "");

        app.world_mut()
            .get_mut::<EditableText>(input)
            .unwrap()
            .queue_edit(TextEdit::Insert("leaf".into()));
        app.update();
        assert_eq!(app.world().resource::<EntityTreeFilter>().0, "leaf");
    }

    #[cfg(feature = "remote")]
    #[test]
    fn filters_the_remote_tree() {
        use crate::{
            remote::{
                tests::{apply, row},
                RemoteSource,
            },
            WorldKind,
        };
        use serde_json::json;

        let mut app = test_app();
        app.register_type::<ChildOf>().register_type::<Name>();
        app.insert_resource(InspectorSources::remote_main("localhost", 1));
        app.update();

        let (_, tree) = spawn_tree(&mut app);
        app.world_mut().spawn(Name::new("Local leaf"));
        let parent = Entity::from_raw_u32(40).unwrap();
        let child = Entity::from_raw_u32(41).unwrap();
        let sibling = Entity::from_raw_u32(42).unwrap();
        apply(
            app.world_mut(),
            alloc::vec![
                row(parent, json!({ "bevy_ecs::name::Name": "Remote" })),
                row(
                    child,
                    json!({ "bevy_ecs::name::Name": "Remote leaf", "bevy_ecs::hierarchy::ChildOf": parent })
                ),
                row(
                    sibling,
                    json!({ "bevy_ecs::name::Name": "Rock", "bevy_ecs::hierarchy::ChildOf": parent })
                ),
            ],
        );
        sync(&mut app);

        let remote = InspectorSource::Remote(RemoteSource::new("localhost", 1, WorldKind::Main));
        let remote_header = header_rows(app.world(), tree)
            .into_iter()
            .find_map(|(header, source)| (source == remote).then_some(header))
            .unwrap();
        let remote_row = |app: &App, inspected: Entity| {
            find_entity_row(app.world(), inspected, remote).unwrap()
        };
        let remote_label = |app: &App, inspected: Entity| {
            let label = row_label_entity(app.world(), remote_row(app, inspected)).unwrap();
            app.world().get::<InspectorRowLabel>(label).unwrap().clone()
        };
        let remote_children =
            |app: &App, inspected: Entity| row_sources(app.world(), remote_row(app, inspected));

        set_filter(&mut app, "leaf");
        assert_eq!(row_sources(app.world(), remote_header), [parent]);
        assert!(app
            .world()
            .entity(remote_row(&app, parent))
            .contains::<Expanded>());
        assert_eq!(remote_children(&app, parent), [child]);
        assert!(remote_label(&app, parent).matched.is_empty());
        assert!(!remote_label(&app, child).matched.is_empty());

        set_filter(&mut app, "REMOTE");
        assert_eq!(row_sources(app.world(), remote_header), [parent]);
        assert_eq!(remote_children(&app, parent), [child]);
        assert!(!remote_label(&app, parent).matched.is_empty());
    }

    fn tree_app() -> (App, Entity) {
        let mut app = test_app();
        app.add_plugins(bevy_ui_widgets::TreePlugin);
        let panel = app.world_mut().spawn(InspectorUi).id();
        let tree = app
            .world_mut()
            .spawn((
                InspectorTreeView,
                bevy_ui_widgets::FlatTreeView::default(),
                ChildOf(panel),
            ))
            .id();
        let container = app.world_mut().spawn((TreeItemChildren, ChildOf(tree))).id();
        app.world_mut().spawn((EntityTreeSlot, ChildOf(container)));
        (app, tree)
    }

    #[test]
    fn child_rows_are_nested_one_level_deeper() {
        let (mut app, tree) = tree_app();
        let parent = app.world_mut().spawn(Name::new("Parent")).id();
        let child = app
            .world_mut()
            .spawn((Name::new("Child"), ChildOf(parent)))
            .id();
        app.update();
        sync(&mut app);
        expand(&mut app, parent);
        app.update();

        let header = local_header(&header_rows(app.world(), tree)).unwrap();
        assert!(app.world().entity(header).contains::<Expanded>());
        assert!(row_sources(app.world(), header).contains(&parent));
        let level = |app: &App, entity| {
            app.world()
                .get::<TreeItem>(row_of(app, entity))
                .unwrap()
                .level
        };
        assert_eq!(level(&app, parent), 1);
        assert_eq!(level(&app, child), 2);
        assert_eq!(row_sources(app.world(), row_of(&app, parent)), [child]);
    }

    fn label_color(app: &App, entity: Entity) -> ThemeToken {
        let label = row_label_entity(app.world(), row_of(app, entity)).unwrap();
        app.world().get::<ThemeTextColor>(label).unwrap().0.clone()
    }

    fn eye_of(app: &App, entity: Entity) -> Option<InspectorVisibilityToggle> {
        row_eye(app.world(), row_of(app, entity))
            .and_then(|eye| app.world().get::<InspectorVisibilityToggle>(eye))
            .copied()
    }

    fn click_eye(app: &mut App, entity: Entity) {
        click_eye_with(app, entity, PointerButton::Primary);
    }

    fn click_eye_with(app: &mut App, entity: Entity, button: PointerButton) {
        use bevy_camera::NormalizedRenderTarget;
        use bevy_picking::{
            backend::HitData,
            events::Pointer,
            pointer::{Location, PointerId},
        };

        app.world_mut().register_component::<bevy_window::Window>();
        let eye = row_eye(app.world(), row_of(app, entity)).unwrap();
        let location = Location {
            target: NormalizedRenderTarget::None {
                width: 1,
                height: 1,
            },
            position: bevy_math::Vec2::ZERO,
        };
        app.world_mut().trigger(PointerClick {
            entity: eye,
            pointer: Pointer::new(PointerId::Mouse, location),
            button,
            hit: HitData::new(eye, 0.0, None, None),
            duration: core::time::Duration::from_millis(10),
            count: 1,
        });
        app.update();
    }

    #[test]
    fn rows_with_visibility_show_an_eye() {
        let (mut app, _) = tree_app();
        let shown = app.world_mut().spawn(Visibility::Inherited).id();
        let hidden = app.world_mut().spawn(Visibility::Hidden).id();
        let plain = app.world_mut().spawn(Name::new("Plain")).id();
        sync(&mut app);

        assert!(eye_of(&app, shown).is_some_and(|eye| !eye.hidden && eye.inspected == shown));
        assert!(eye_of(&app, hidden).is_some_and(|eye| eye.hidden));
        assert!(eye_of(&app, plain).is_none());
    }

    #[test]
    fn clicking_the_eye_toggles_visibility_without_selecting_the_row() {
        let (mut app, tree) = tree_app();
        app.world_mut()
            .entity_mut(tree)
            .observe(tree_view_self_update)
            .observe(inspector_tree_selected);
        let entity = app.world_mut().spawn(Visibility::Visible).id();
        sync(&mut app);

        click_eye_with(&mut app, entity, PointerButton::Secondary);
        assert_eq!(
            app.world().get::<Visibility>(entity),
            Some(&Visibility::Visible)
        );

        click_eye(&mut app, entity);
        assert_eq!(
            app.world().get::<Visibility>(entity),
            Some(&Visibility::Hidden)
        );
        assert_eq!(app.world().resource::<InspectorSelection>().0, None);
        sync(&mut app);
        assert!(eye_of(&app, entity).is_some_and(|eye| eye.hidden));
        assert_eq!(label_color(&app, entity), tokens::LISTROW_TEXT_DISABLED);

        click_eye(&mut app, entity);
        assert_eq!(
            app.world().get::<Visibility>(entity),
            Some(&Visibility::Inherited)
        );
        sync(&mut app);
        assert!(eye_of(&app, entity).is_some_and(|eye| !eye.hidden));
    }

    #[test]
    fn the_eye_follows_visibility_added_or_changed_elsewhere() {
        let (mut app, _) = tree_app();
        let entity = app.world_mut().spawn(Name::new("Later")).id();
        sync(&mut app);
        assert!(eye_of(&app, entity).is_none());

        app.world_mut()
            .entity_mut(entity)
            .insert(Visibility::Hidden);
        sync(&mut app);
        assert!(eye_of(&app, entity).is_some_and(|eye| eye.hidden));

        app.world_mut().entity_mut(entity).remove::<Visibility>();
        sync(&mut app);
        assert!(eye_of(&app, entity).is_none());
    }

    #[test]
    fn hidden_entities_are_dimmed() {
        let (mut app, _) = tree_app();
        let hidden = app.world_mut().spawn(Visibility::Hidden).id();
        let under_hidden = app.world_mut().spawn(ChildOf(hidden)).id();
        let visible_under_hidden = app
            .world_mut()
            .spawn((Visibility::Visible, ChildOf(hidden)))
            .id();
        let inherited = app.world_mut().spawn(Visibility::Inherited).id();
        let shown = app.world_mut().spawn(Name::new("Shown")).id();
        app.update();
        sync(&mut app);
        expand(&mut app, hidden);
        sync(&mut app);

        assert_eq!(label_color(&app, hidden), tokens::LISTROW_TEXT_DISABLED);
        assert_eq!(
            label_color(&app, under_hidden),
            tokens::LISTROW_TEXT_DISABLED
        );
        assert_eq!(
            label_color(&app, visible_under_hidden),
            tokens::LISTROW_TEXT
        );
        assert_eq!(label_color(&app, inherited), tokens::LISTROW_TEXT);
        assert_eq!(label_color(&app, shown), tokens::LISTROW_TEXT);

        app.world_mut().entity_mut(shown).insert(Visibility::Hidden);
        sync(&mut app);
        assert_eq!(label_color(&app, shown), tokens::LISTROW_TEXT_DISABLED);
    }

    fn leaf_dot_shown(app: &App, entity: Entity) -> bool {
        let world = app.world();
        let header = child_with::<FeathersTreeItemHeader>(world, row_of(app, entity)).unwrap();
        let toggle = child_with::<FeathersTreeItemToggle>(world, header).unwrap();
        let dot = child_with::<InspectorLeafDot>(world, toggle).unwrap();
        world.get::<Node>(dot).unwrap().display != Display::None
    }

    #[test]
    fn rows_without_children_show_a_dot() {
        let (mut app, _) = tree_app();
        let parent = app.world_mut().spawn(Name::new("Parent")).id();
        let leaf = app.world_mut().spawn(Name::new("Leaf")).id();
        app.world_mut().spawn(ChildOf(parent));
        app.update();
        sync(&mut app);

        assert!(!leaf_dot_shown(&app, parent));
        assert!(leaf_dot_shown(&app, leaf));

        app.world_mut().spawn(ChildOf(leaf));
        sync(&mut app);
        assert!(!leaf_dot_shown(&app, leaf));
    }

    #[test]
    fn the_guide_beside_the_selected_row_uses_the_accent_color() {
        let (mut app, tree) = tree_app();
        let parent = app.world_mut().spawn(Name::new("Parent")).id();
        let child = app.world_mut().spawn(ChildOf(parent)).id();
        app.update();
        sync(&mut app);
        expand(&mut app, parent);

        let container = rows_container(app.world(), tree);
        let guide = |app: &App| {
            let guide = app
                .world()
                .get::<Children>(container)
                .unwrap()
                .iter()
                .copied()
                .find(|e| {
                    app.world()
                        .get::<InspectorTreeGuide>(*e)
                        .is_some_and(|g| g.level == 1)
                })
                .unwrap();
            app.world()
                .get::<ThemeBackgroundColor>(guide)
                .unwrap()
                .0
                .clone()
        };
        assert_eq!(guide(&app), tokens::TREE_GUIDE);

        let select = |app: &mut App, entity| {
            app.world_mut().resource_mut::<InspectorSelection>().0 =
                Some(InspectableEntity::new(entity, InspectorSource::Local));
            app.update();
            app.update();
        };
        select(&mut app, child);
        assert_eq!(guide(&app), tokens::TREE_GUIDE_SELECTED);

        select(&mut app, parent);
        assert_eq!(guide(&app), tokens::TREE_GUIDE);
    }

    #[test]
    fn viewport_windows_large_tree_and_reveals_offscreen_entity() {
        let mut app = test_app();
        let body = app.world_mut().spawn_scene(entity_tree_body()).unwrap().id();
        app.world_mut().entity_mut(body).insert(InspectorUi);
        let entities: Vec<Entity> = (0..200)
            .map(|i| app.world_mut().spawn(Name::new(format!("Item_{i:03}"))).id())
            .collect();

        let tree = app
            .world_mut()
            .query_filtered::<Entity, With<InspectorTreeView>>()
            .single(app.world())
            .unwrap();
        let scroll = child_with::<TreeItemChildren>(app.world(), tree).unwrap();
        // 230px tall viewport at 23px/row = ~10 visible rows + 8 overscan -> ~19 mounted rows
        app.world_mut().entity_mut(scroll).insert(ComputedNode {
            size: bevy_math::Vec2::new(280.0, 230.0),
            ..Default::default()
        });
        app.update();

        let mounted_count = app
            .world_mut()
            .query_filtered::<Entity, With<InspectorEntityRow>>()
            .iter(app.world())
            .count();
        assert!(
            mounted_count < 30,
            "expected windowed row count < 30, got {mounted_count}"
        );
        assert!(find_entity_row(app.world(), entities[0], InspectorSource::Local).is_some());
        assert!(find_entity_row(app.world(), entities[190], InspectorSource::Local).is_none());

        let top = child_with::<bevy_ui_widgets::FlatTreeSpacerTop>(app.world(), scroll).unwrap();
        let bottom =
            child_with::<bevy_ui_widgets::FlatTreeSpacerBottom>(app.world(), scroll).unwrap();
        assert_eq!(app.world().get::<Node>(top).unwrap().display, Display::None);
        assert_eq!(
            app.world().get::<Node>(bottom).unwrap().display,
            Display::Flex
        );

        // Scroll down to row ~100
        app.world_mut().get_mut::<ScrollPosition>(scroll).unwrap().0.y = 100.0 * (ROW_HEIGHT + 2.0);
        app.update();
        assert!(find_entity_row(app.world(), entities[100], InspectorSource::Local).is_some());
        assert!(find_entity_row(app.world(), entities[0], InspectorSource::Local).is_none());
        assert_eq!(app.world().get::<Node>(top).unwrap().display, Display::Flex);

        // Reveal off-screen entity #190 -> viewport jumps and mounts its row
        app.world_mut().resource_mut::<InspectorSelection>().0 =
            Some(InspectableEntity::new(entities[190], InspectorSource::Local));
        app.world_mut().resource_mut::<TreeReveal>().0 = Some(entities[190]);
        app.update();
        assert!(find_entity_row(app.world(), entities[190], InspectorSource::Local).is_some());
    }
}
