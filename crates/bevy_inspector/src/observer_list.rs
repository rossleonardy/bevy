//! A panel listing the observers of the local world, and the plugin that adds it.
//!
//! [`InspectorObserversPlugin`] registers the panel under [`InspectorPanels::OBSERVERS`]. It is
//! part of `DefaultPlugins` with the `inspector` cargo feature, and its tab follows the entity tree
//! and the resource list.
//!
//! Each row shows an observer's system, then dimmed its events, its component scope and what it
//! watches. Clicking a row selects the observer entity. A filter box narrows the list, and a
//! checkbox hides the engine's observers. Observers on or watching only entities of the
//! inspector's UI, which includes the panels an app registers, are never listed.
//!
//! The list reads the local world only, and is refreshed only while it is shown. System names and
//! hiding the engine's observers need the `debug` cargo feature.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::{cmp::Ordering, ops::Range};

use bevy_app::{App, Plugin, PostUpdate, Propagate, PropagateOver};
use bevy_camera::visibility::VisibilitySystems;
use bevy_ecs::{
    change_detection::DetectChanges,
    component::Component,
    entity::Entity,
    event::EntityEvent,
    hierarchy::{ChildOf, Children},
    observer::On,
    query::{Added, Changed, With},
    reflect::ReflectComponent,
    schedule::{
        common_conditions::{any_component_removed, any_match_filter, resource_changed},
        IntoScheduleConfigs, SystemCondition,
    },
    system::{Commands, In, InRef, IntoSystem, Query, Res, ResMut},
    template::template,
    world::World,
};
use bevy_feathers::{
    constants::{fonts, size},
    containers::subpane_body,
    controls::{
        FeathersCheckbox, FeathersFlatTreeItem, FeathersFlatTreeView, FeathersTextInput,
        FeathersTextInputContainer,
    },
    display::{caption, icon},
    theme::{SurfaceLevel, ThemeContext, ThemeTextColor, ThemedText},
    tokens,
};
use bevy_fuzzy::FuzzyPattern;
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use bevy_scene::{bsn, bsn_list, on, CommandsSceneExt, Scene};
use bevy_text::{
    EditableText, FontSize, FontSourceTemplate, FontWeight, LineBreak, Placeholder, TextEditChange,
    TextFont, TextLayout,
};
use bevy_time::{Real, Time};
use bevy_ui::{
    diff::{
        apply_diff_with, filter_with_component, run_diff, sort, tap, window, DiffData, DiffFilter,
        DiffHandler, DiffItem, DiffRange, DiffSlot,
    },
    percent, px,
    widget::Text,
    AlignItems, Checked, Display, FlexDirection, FlexWrap, Node, UiRect, UiSystems,
};
use bevy_ui_widgets::{
    checkbox_self_update, tree_view_self_update, DockSystems, SelectedTreeItem, ValueChange,
};
use bevy_utils::DebugName;

use crate::{
    entity_tree::{row_label, write_label, InspectorRowLabel, FILTER_ICON},
    observers::{observer_records, ObserverOrigin, ObserverRecord},
    overlay::{InspectorPanel, InspectorPanelAppExt, InspectorPanelPlacement, InspectorPanels},
    panel_visible, sync_when_shown, InspectableEntity, InspectorPlugin, InspectorSelection,
    InspectorSource, InspectorSources, PanelSync,
};

/// The default maximum number of rows an observer list shows. The count line says how many more match.
pub const MAX_OBSERVER_ROWS: usize = 500;

const LOCAL_ONLY_NOTE: &str = "Observers are listed for the local world only";
const NAMES_NOTE: &str =
    "System, event and component names and hiding engine observers need the debug cargo feature";

/// The tree view that holds the observer list rows.
#[derive(Component, Debug, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
#[require(ObserverListFilter)]
pub struct InspectorObserverList {
    /// The number of observer rows shown.
    pub max_rows: usize,
}

impl Default for InspectorObserverList {
    fn default() -> Self {
        Self {
            max_rows: MAX_OBSERVER_ROWS,
        }
    }
}

impl DiffRange for InspectorObserverList {
    fn range(&self, len: usize) -> Range<usize> {
        0..self.max_rows.min(len)
    }
}

/// Data displayed by a row of the observer list.
#[derive(Debug, Clone, PartialEq, Eq, Reflect)]
#[reflect(Debug, Clone, PartialEq)]
pub struct ObserverRowData {
    /// The observer entity in the local world.
    pub observer: Entity,
    /// The system name label and matched filter highlight indices.
    pub system: InspectorRowLabel,
    /// The detail summary label and matched filter highlight indices.
    pub detail: InspectorRowLabel,
}

impl DiffItem for ObserverRowData {
    type Id = Entity;

    fn id(&self) -> &Self::Id {
        &self.observer
    }

    fn content_eq(&self, other: &Self) -> bool {
        self.system == other.system && self.detail == other.detail
    }
}

/// A row of the observer list, holding its [`ObserverRowData`].
pub type InspectorObserverRow = DiffData<ObserverRowData>;

/// The query and engine setting that filter an observer list.
#[derive(Component, Debug, Clone, PartialEq, Eq, Reflect)]
#[reflect(Component, Debug, Default, Clone, PartialEq)]
pub struct ObserverListFilter {
    /// The text the observer names must match. Blank shows every observer.
    pub query: String,
    /// Whether observers registered by the engine are hidden.
    pub hide_engine: bool,
}

impl Default for ObserverListFilter {
    fn default() -> Self {
        Self {
            query: String::new(),
            hide_engine: true,
        }
    }
}

impl DiffFilter<ObserverRecord> for ObserverListFilter {
    fn matches(&self, record: &ObserverRecord) -> bool {
        !(self.hide_engine && record.origin == ObserverOrigin::Engine)
    }
}

/// Anchor slot inside [`InspectorObserverList`] where diff-managed observer rows are spliced.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
#[require(DiffSlot)]
pub struct ObserverListSlot;

#[derive(Component, Default, Clone)]
struct ObserverListFilterInput;

#[derive(Component, Default, Clone)]
struct ObserverListEngineToggle;

#[derive(Component, Default, Clone)]
struct ObserverListCount {
    total: usize,
    after_engine: usize,
    matched: usize,
    listed: usize,
}

#[derive(Component, Default, Clone)]
struct ObserverListNote;

#[derive(Component, Default, Clone)]
struct ObserverRowSystem;

#[derive(Component, Default, Clone)]
struct ObserverRowDetail;

/// Pacing of the observer list synchronization pass.
pub type ObserverListSync = PanelSync<InspectorObserverList>;

/// Registers the observer list panel and its synchronization systems. It adds
/// [`InspectorPlugin`] if needed.
#[derive(Default)]
pub struct InspectorObserversPlugin;

impl Plugin for InspectorObserversPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(InspectorPlugin)
            .register_inspector_panel(
                InspectorPanels::OBSERVERS,
                InspectorPanel::new(
                    "Observers",
                    InspectorPanelPlacement::within(InspectorPanels::ENTITIES),
                    observer_list_body,
                ),
            )
            .init_resource::<ObserverListSync>()
            .add_systems(
                PostUpdate,
                (
                    panel_visible::<InspectorObserverList>
                        .pipe(sync_when_shown::<InspectorObserverList>),
                    tick_observer_list_sync.run_if(panel_visible::<InspectorObserverList>),
                    (
                        read_observers
                            .pipe(tap(
                                |InRef(list): InRef<Vec<ObserverRecord>>,
                                 mut counts: Query<&mut ObserverListCount>| {
                                    for mut count in &mut counts {
                                        count.total = list.len();
                                    }
                                },
                            ))
                            .pipe(filter_with_component::<ObserverListFilter, _>())
                            .pipe(tap(
                                |InRef(list): InRef<Vec<ObserverRecord>>,
                                 mut counts: Query<&mut ObserverListCount>| {
                                    for mut count in &mut counts {
                                        count.after_engine = list.len();
                                    }
                                },
                            ))
                            .pipe(sort(compare_observers))
                            .pipe(match_observer_query)
                            .pipe(tap(
                                |InRef(list): InRef<Vec<ObserverRowData>>,
                                 mut counts: Query<&mut ObserverListCount>| {
                                    for mut count in &mut counts {
                                        count.matched = list.len();
                                    }
                                },
                            ))
                            .pipe(window::<InspectorObserverList, _>())
                            .pipe(tap(
                                |InRef(list): InRef<Vec<ObserverRowData>>,
                                 mut counts: Query<&mut ObserverListCount>| {
                                    for mut count in &mut counts {
                                        count.listed = list.len();
                                    }
                                },
                            ))
                            .pipe(run_diff)
                            .pipe(apply_diff_with::<ObserverListSlot, _, _>(ObserverRowHandler)),
                        sync_observer_list_count,
                    )
                        .chain()
                        .run_if(panel_visible::<InspectorObserverList>)
                        .run_if(observer_list_due),
                    sync_observer_list_note.run_if(panel_visible::<InspectorObserverList>),
                    show_selection_in_observer_list.run_if(
                        resource_changed::<InspectorSelection>
                            .or_eager(any_match_filter::<Added<InspectorObserverRow>>)
                            .or_eager(any_component_removed::<InspectorObserverRow>),
                    ),
                )
                    .chain()
                    .ambiguous_with_all()
                    .after(DockSystems::Panels)
                    .before(UiSystems::Prepare)
                    .before(UiSystems::Stack)
                    .before(VisibilitySystems::VisibilityPropagate),
            );
    }
}

/// The filter box, the count line with the engine checkbox, and the scrolling list of the local
/// world's observers, one row per observer.
pub fn observer_list_body() -> impl Scene {
    let engine_toggle = if DebugName::ENABLED {
        Display::Flex
    } else {
        Display::None
    };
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
                ObserverListFilterInput
                @FeathersTextInput
                TextFont {
                    font_size: size::SMALL_FONT,
                }
                template(|_| Ok(Placeholder::new("Filter...")))
                on(inspector_observer_filter_changed)
            ]
            --
            Node {
                flex_grow: 0.0,
                flex_shrink: 0.0,
                align_items: AlignItems::Center,
                flex_wrap: FlexWrap::Wrap,
                column_gap: px(8),
                padding: UiRect::axes(px(8), px(2)),
            }
            Children [
                ObserverListCount
                @status_text()
                Node {
                    flex_grow: 1.0,
                    max_width: percent(100),
                }
                --
                ObserverListEngineToggle
                @FeathersCheckbox {
                    @caption: bsn! { @caption("Hide engine") }
                }
                Checked
                Node {
                    flex_shrink: 0.0,
                    display: {engine_toggle},
                }
                on(checkbox_self_update)
                on(inspector_observer_engine_toggled)
            ]
            --
            ObserverListNote
            @status_text()
            Node {
                display: Display::None,
                padding: UiRect::axes(px(8), px(2)),
            }
            --
            InspectorObserverList
            @FeathersFlatTreeView {
                @rows: bsn_list! {
                    ObserverListSlot
                },
            }
            Node {
                flex_grow: 1.0,
                min_height: px(0),
            }
            on(tree_view_self_update)
            on(inspector_observer_selected)
        ]
    }
}

fn status_text() -> impl Scene {
    bsn! {
        Text(String::new())
        TextFont {
            font: FontSourceTemplate::Families(fonts::SANS),
            font_size: FontSize::Px(13.0),
            weight: FontWeight::NORMAL,
        }
        PropagateOver<TextFont>
        ThemeTextColor(tokens::LISTROW_TEXT_DISABLED)
    }
}

/// Observer that selects the observer entity of the clicked row.
pub fn inspector_observer_selected(
    change: On<ValueChange<Option<Entity>>>,
    lists: Query<(), With<InspectorObserverList>>,
    rows: Query<&InspectorObserverRow>,
    mut selection: ResMut<InspectorSelection>,
) {
    if !lists.contains(change.source) {
        return;
    }
    selection.0 = change
        .value
        .and_then(|row| rows.get(row).ok())
        .map(|row| InspectableEntity::new(row.observer, InspectorSource::Local));
}

fn inspector_observer_filter_changed(
    change: On<TextEditChange>,
    inputs: Query<&EditableText, With<ObserverListFilterInput>>,
    mut filters: Query<&mut ObserverListFilter>,
) {
    let Ok(input) = inputs.get(change.event_target()) else {
        return;
    };
    for mut filter in &mut filters {
        if filter.query != input.value() {
            filter.query = input.value().to_string();
        }
    }
}

fn inspector_observer_engine_toggled(
    change: On<ValueChange<bool>>,
    toggles: Query<(), With<ObserverListEngineToggle>>,
    mut filters: Query<&mut ObserverListFilter>,
) {
    if toggles.contains(change.source) {
        for mut filter in &mut filters {
            filter.hide_engine = change.value;
        }
    }
}

fn show_selection_in_observer_list(
    selection: Res<InspectorSelection>,
    mut lists: Query<(Entity, &mut SelectedTreeItem), With<InspectorObserverList>>,
    rows: Query<(Entity, &InspectorObserverRow)>,
    parents: Query<&ChildOf>,
) {
    let selected = selection
        .0
        .as_ref()
        .filter(|selection| selection.source == InspectorSource::Local);
    for (list, mut item) in &mut lists {
        let row = selected.and_then(|selection| {
            rows.iter()
                .find(|(row, shown)| {
                    shown.observer == selection.entity
                        && parents.iter_ancestors(*row).any(|parent| parent == list)
                })
                .map(|(row, _)| row)
        });
        if item.0 != row {
            item.0 = row;
        }
    }
}

fn tick_observer_list_sync(mut sync: ResMut<ObserverListSync>, time: Option<Res<Time<Real>>>) {
    let delta = time.map(|t| t.delta()).unwrap_or_default();
    sync.timer.tick(delta);
}

fn observer_list_due(
    sync: Res<ObserverListSync>,
    sources: Res<InspectorSources>,
    changed_filters: Query<(), Changed<ObserverListFilter>>,
    changed_lists: Query<(), Changed<InspectorObserverList>>,
    added_slots: Query<(), Added<ObserverListSlot>>,
) -> bool {
    sync.timer.just_finished()
        || sources.is_changed()
        || !changed_filters.is_empty()
        || !changed_lists.is_empty()
        || !added_slots.is_empty()
}

fn read_observers(world: &World) -> Vec<ObserverRecord> {
    let local = world
        .resource::<InspectorSources>()
        .sources
        .contains(&InspectorSource::Local);
    if !local {
        return Vec::new();
    }
    observer_records(world, |origin| origin != ObserverOrigin::Inspector)
}

fn compare_observers(a: &ObserverRecord, b: &ObserverRecord) -> Ordering {
    sort_key(a).cmp(&sort_key(b))
}

fn match_observer_query(
    In(records): In<Vec<ObserverRecord>>,
    filters: Query<&ObserverListFilter>,
) -> Vec<ObserverRowData> {
    let query = filters
        .iter()
        .next()
        .map(|filter| filter.query.as_str())
        .unwrap_or_default();
    let pattern = FuzzyPattern::new(query);
    records
        .iter()
        .filter_map(|record| row_content(record, &pattern))
        .collect()
}

fn sync_observer_list_count(mut counts: Query<(&ObserverListCount, &mut Text, Option<&mut Node>)>) {
    for (counts, mut shown, node) in &mut counts {
        let engine = counts.total.saturating_sub(counts.after_engine);
        let filtered = counts.after_engine.saturating_sub(counts.matched);
        let more = counts.matched.saturating_sub(counts.listed);
        let next = count_line(counts.listed, more, filtered, engine);
        if let Some(mut node) = node
            && node.display != Display::Flex
        {
            node.display = Display::Flex;
        }
        if shown.0 != next {
            shown.0 = next;
        }
    }
}

fn sync_observer_list_note(
    sources: Res<InspectorSources>,
    selection: Res<InspectorSelection>,
    mut notes: Query<(&mut Text, Option<&mut Node>), With<ObserverListNote>>,
) {
    let local = sources.sources.contains(&InspectorSource::Local);
    let remote = !local
        || selection
            .0
            .as_ref()
            .is_some_and(|selection| selection.source != InspectorSource::Local);
    let text = note(remote, DebugName::ENABLED);
    let display = if text.is_some() {
        Display::Flex
    } else {
        Display::None
    };
    for (mut shown, node) in &mut notes {
        if let Some(mut node) = node
            && node.display != display
        {
            node.display = display;
        }
        if let Some(text) = text
            && shown.0 != text
        {
            shown.0 = text.to_string();
        }
    }
}

fn sort_key(record: &ObserverRecord) -> (Option<&str>, bool, u32) {
    let unnamed_global = record.live_targets.is_none() && record.events.contains(&None);
    let index = record.entity.index().index();
    (record.system.as_deref(), unnamed_global, index)
}

fn count_line(listed: usize, more: usize, filtered: usize, engine: usize) -> String {
    let mut line = format!("{listed} observer{}", if listed == 1 { "" } else { "s" });
    for (count, what) in [
        (more, "more"),
        (filtered, "filtered"),
        (engine, "engine hidden"),
    ] {
        if count > 0 {
            line.push_str(&format!(", {count} {what}"));
        }
    }
    line
}

fn note(remote: bool, names: bool) -> Option<&'static str> {
    match (remote, names) {
        (true, _) => Some(LOCAL_ONLY_NOTE),
        (false, false) => Some(NAMES_NOTE),
        (false, true) => None,
    }
}

fn summary(record: &ObserverRecord) -> String {
    let names = |names: &[Option<String>], unnamed: &str| {
        let names: Vec<&str> = names
            .iter()
            .map(|n| n.as_deref().unwrap_or(unnamed))
            .collect();
        names.join(", ")
    };
    let mut summary = names(&record.events, "Event");
    if !record.components.is_empty() {
        summary = format!("{summary} ({})", names(&record.components, "Component"));
    }
    format!("{summary} -> {}", targets_text(record))
}

fn targets_text(record: &ObserverRecord) -> String {
    let Some(live) = record.live_targets else {
        return "global".to_string();
    };
    match record.listed_targets.as_slice() {
        _ if live == 0 => "no live entity".to_string(),
        [(_, only)] if live == 1 => only.clone(),
        _ => format!("{live} entities"),
    }
}

fn row_content(record: &ObserverRecord, pattern: &FuzzyPattern) -> Option<ObserverRowData> {
    let system = record
        .system
        .clone()
        .unwrap_or_else(|| format!("Observer {}", record.entity));
    let summary = summary(record);
    let mut haystack = format!("{system} {summary}");
    for (_, label) in &record.listed_targets {
        haystack.push(' ');
        haystack.push_str(label);
    }
    let matched = pattern.match_str(&haystack)?.indices;
    let system_len = system.chars().count();
    let summary_range = system_len + 1..system_len + 1 + summary.chars().count();
    let detail_matched = matched
        .iter()
        .filter(|i| summary_range.contains(*i))
        .map(|i| i - summary_range.start)
        .collect();
    Some(ObserverRowData {
        observer: record.entity,
        system: InspectorRowLabel {
            text: system,
            matched: matched.into_iter().filter(|i| *i < system_len).collect(),
        },
        detail: InspectorRowLabel {
            text: summary,
            matched: detail_matched,
        },
    })
}

struct ObserverRowHandler;

impl DiffHandler<ObserverRowData> for ObserverRowHandler {
    fn insert(&mut self, item: &ObserverRowData, _world: &World, commands: &mut Commands) -> Entity {
        let row = commands.spawn_scene(observer_row(item)).id();
        if !item.system.matched.is_empty() || !item.detail.matched.is_empty() {
            let system = item.system.clone();
            let detail = item.detail.clone();
            commands.queue(move |world: &mut World| {
                if !system.matched.is_empty()
                    && let Some(label) = find_with::<ObserverRowSystem>(world, row, None)
                {
                    write_label(world, label, system);
                }
                if !detail.matched.is_empty()
                    && let Some(label) = find_with::<ObserverRowDetail>(world, row, None)
                {
                    write_label(world, label, detail);
                }
            });
        }
        row
    }

    fn update(
        &mut self,
        row: Entity,
        old: &ObserverRowData,
        new: &ObserverRowData,
        world: &World,
        commands: &mut Commands,
    ) -> Option<Entity> {
        if old.system != new.system
            && let Some(label) = find_with::<ObserverRowSystem>(world, row, None)
        {
            let system = new.system.clone();
            commands.queue(move |world: &mut World| {
                write_label(world, label, system);
            });
        }
        if old.detail != new.detail
            && let Some(label) = find_with::<ObserverRowDetail>(world, row, None)
        {
            let detail = new.detail.clone();
            commands.queue(move |world: &mut World| {
                write_label(world, label, detail);
            });
        }
        None
    }
}

fn find_with<C: Component>(world: &World, root: Entity, skip: Option<Entity>) -> Option<Entity> {
    let mut stack = alloc::vec![root];
    while let Some(entity) = stack.pop() {
        if Some(entity) == skip {
            continue;
        }
        if world.get::<C>(entity).is_some() {
            return Some(entity);
        }
        stack.extend(world.get::<Children>(entity).into_iter().flatten());
    }
    None
}

fn observer_row(item: &ObserverRowData) -> impl Scene + use<> {
    let system = item.system.text.clone();
    let detail = item.detail.text.clone();
    bsn! {
        @FeathersFlatTreeItem {
            @label: bsn_list! {
                Node {
                    flex_direction: FlexDirection::Column,
                    flex_basis: px(0),
                    flex_grow: 1.0,
                    min_width: px(0),
                }
                ThemedText
                Children [
                    ObserverRowSystem
                    @row_label(system)
                    ThemeTextColor(tokens::LISTROW_TEXT)
                    Node {
                        width: percent(100),
                    }
                    TextLayout {
                        linebreak: LineBreak::WordOrCharacter,
                    }
                    --
                    ObserverRowDetail
                    @row_label(detail)
                    ThemeTextColor(tokens::LISTROW_TEXT_DISABLED)
                    Node {
                        width: percent(100),
                    }
                    TextLayout {
                        linebreak: LineBreak::WordOrCharacter,
                    }
                ]
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        entity_tree::InspectorUi,
        observers::tests::{all_records, on_explode, spawn_observed},
    };
    use bevy_app::TaskPoolPlugin;
    use bevy_asset::{AssetApp, AssetPlugin};
    use bevy_camera::visibility::Visibility;
    use bevy_ecs::{observer::Observer, world::Mut};

    fn test_app() -> (App, Entity, Entity) {
        let mut app = App::new();
        app.add_plugins((
            TaskPoolPlugin::default(),
            bevy_time::TimePlugin,
            AssetPlugin::default(),
            bevy_scene::ScenePlugin,
            InspectorObserversPlugin,
        ));
        app.init_asset::<bevy_image::Image>();
        app.init_asset::<bevy_text::Font>();
        let body = app.world_mut().spawn(InspectorUi).id();
        let count = (ObserverListCount::default(), Text::default(), ChildOf(body));
        let count = app.world_mut().spawn(count).id();
        let filter = ObserverListFilter {
            query: String::new(),
            hide_engine: false,
        };
        let list = (InspectorObserverList::default(), filter, ChildOf(body));
        let mut list = app.world_mut().spawn((list, SelectedTreeItem::default()));
        let list = list.observe(inspector_observer_selected).id();
        app.world_mut().spawn((ObserverListSlot, ChildOf(list)));
        (app, list, count)
    }

    fn sync(app: &mut App) {
        app.world_mut()
            .resource_mut::<ObserverListSync>()
            .set_dirty();
        app.update();
    }

    fn filter(app: &mut App, list: Entity) -> Mut<'_, ObserverListFilter> {
        app.world_mut().get_mut::<ObserverListFilter>(list).unwrap()
    }

    fn set_query(app: &mut App, list: Entity, query: &str) {
        filter(app, list).query = query.into();
        app.update();
    }

    fn rows(app: &App, list: Entity) -> Vec<(Entity, Entity)> {
        let world = app.world();
        let rows = world.get::<Children>(crate::entity_tree::rows_container(world, list));
        rows.into_iter()
            .flatten()
            .filter_map(|row| Some((*row, world.get::<InspectorObserverRow>(*row)?.observer)))
            .collect()
    }

    fn listed_of(app: &App, list: Entity, ours: &[Entity]) -> Vec<Entity> {
        let shown = rows(app, list).into_iter().map(|(_, observer)| observer);
        shown.filter(|observer| ours.contains(observer)).collect()
    }

    fn row_of(app: &App, list: Entity, observer: Entity) -> Entity {
        let mut rows = rows(app, list).into_iter();
        rows.find_map(|(row, shown)| (shown == observer).then_some(row))
            .unwrap()
    }

    fn label<C: Component>(app: &App, row: Entity) -> InspectorRowLabel {
        let label = find_with::<C>(app.world(), row, None).unwrap();
        app.world().get::<InspectorRowLabel>(label).unwrap().clone()
    }

    #[test]
    fn rows_are_sorted_by_system_name_and_follow_spawned_and_despawned_observers() {
        let (mut app, list, _) = test_app();
        let ours @ [explode, health, pings] = spawn_observed(app.world_mut());
        sync(&mut app);

        assert_eq!(listed_of(&app, list, &ours), ours);
        let health_row = row_of(&app, list, health);
        let system = label::<ObserverRowSystem>(&app, health_row).text;
        assert_eq!(system, "on_health_added");
        let detail = label::<ObserverRowDetail>(&app, health_row).text;
        assert_eq!(detail, "Add (Health) -> Player");
        let detail = label::<ObserverRowDetail>(&app, row_of(&app, list, pings)).text;
        assert_eq!(detail, "Ping -> 3 entities");

        let late = app.world_mut().add_observer(on_explode).id();
        app.world_mut().despawn(pings);
        sync(&mut app);
        let ours = [explode, late, health, pings];
        assert_eq!(listed_of(&app, list, &ours), [explode, late, health]);
        assert_eq!(row_of(&app, list, health), health_row);
    }

    #[test]
    fn the_filter_narrows_by_system_event_component_and_target() {
        let (mut app, list, _) = test_app();
        let ours @ [explode, health, pings] = spawn_observed(app.world_mut());
        sync(&mut app);

        set_query(&mut app, list, "on_explode");
        assert_eq!(listed_of(&app, list, &ours), [explode]);
        let matched = label::<ObserverRowSystem>(&app, row_of(&app, list, explode)).matched;
        assert_eq!(matched, (0..10).collect::<Vec<_>>());
        for (query, observer) in [("Ping", pings), ("(Health)", health), ("Bell 2", pings)] {
            set_query(&mut app, list, query);
            assert_eq!(listed_of(&app, list, &ours), [observer], "{query}");
        }
        set_query(&mut app, list, "");
        assert_eq!(listed_of(&app, list, &ours), ours);
    }

    #[test]
    fn the_count_line_counts_listed_filtered_capped_and_hidden_engine_observers() {
        let (mut app, list, count) = test_app();
        spawn_observed(app.world_mut());
        sync(&mut app);
        let text = |app: &App| app.world().get::<Text>(count).unwrap().0.clone();
        let all = rows(&app, list).len();
        assert_eq!(text(&app), format!("{all} observers"));

        set_query(&mut app, list, "on_health_added");
        assert_eq!(text(&app), format!("1 observer, {} filtered", all - 1));

        let mut settings = app.world_mut().get_mut::<InspectorObserverList>(list);
        settings.as_mut().unwrap().max_rows = 1;
        set_query(&mut app, list, "");
        assert_eq!(text(&app), format!("1 observer, {} more", all - 1));

        filter(&mut app, list).hide_engine = true;
        app.update();
        assert!(rows(&app, list).is_empty());
        assert_eq!(text(&app), format!("0 observers, {all} engine hidden"));
    }

    #[test]
    fn a_hidden_list_is_refreshed_only_once_it_is_shown_again() {
        let (mut app, list, _) = test_app();
        sync(&mut app);
        let body = app.world().get::<ChildOf>(list).unwrap().parent();
        app.world_mut().entity_mut(body).insert(Visibility::Hidden);
        let late = app.world_mut().add_observer(on_explode).id();
        sync(&mut app);
        assert!(listed_of(&app, list, &[late]).is_empty());

        let mut body = app.world_mut().entity_mut(body);
        body.insert(Visibility::Inherited);
        app.update();
        assert_eq!(listed_of(&app, list, &[late]), [late]);
    }

    #[test]
    fn clicking_a_row_selects_the_observer_and_its_despawn_clears_the_highlight() {
        let (mut app, list, _) = test_app();
        let [_, _, pings] = spawn_observed(app.world_mut());
        sync(&mut app);

        let row = row_of(&app, list, pings);
        let value = Some(row);
        let is_final = true;
        app.world_mut().trigger(ValueChange {
            source: list,
            value,
            is_final,
        });
        app.update();
        let selected = InspectableEntity::new(pings, InspectorSource::Local);
        assert_eq!(
            app.world().resource::<InspectorSelection>().0,
            Some(selected)
        );
        let highlighted = app.world().get::<SelectedTreeItem>(list).unwrap().0;
        assert_eq!(highlighted, Some(row));

        app.world_mut().despawn(pings);
        sync(&mut app);
        assert_eq!(app.world().get::<SelectedTreeItem>(list).unwrap().0, None);
    }

    #[test]
    fn without_names_rows_are_named_after_their_entity_and_unnamed_global_ones_sort_last() {
        let mut world = World::new();
        let ours @ [explode, health, pings] = spawn_observed(&mut world);
        let mut records = all_records(&world, false);
        records.retain(|record| ours.contains(&record.entity));
        records.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
        let order: Vec<Entity> = records.iter().map(|record| record.entity).collect();
        assert_eq!(order, [health, pings, explode]);

        let row = row_content(&records[0], &FuzzyPattern::new("")).unwrap();
        assert_eq!(row.system.text, format!("Observer {health}"));
        assert_eq!(row.detail.text, "Add (Component) -> Player");
        let row = row_content(&records[2], &FuzzyPattern::new("")).unwrap();
        assert_eq!(row.detail.text, "Event -> global");
        assert_eq!(note(false, false), Some(NAMES_NOTE));
        assert_eq!(note(true, false), Some(LOCAL_ONLY_NOTE));
        assert_eq!(note(false, true), None);
    }

    #[test]
    fn a_single_unnamed_target_reads_as_an_entity_with_its_id() {
        let mut world = World::new();
        let target = world.spawn_empty().id();
        let observer = Observer::new(on_explode).with_entity(target);
        let observer = world.spawn(observer).id();
        world.flush();
        let record = all_records(&world, true)
            .into_iter()
            .find(|record| record.entity == observer)
            .unwrap();

        let row = row_content(&record, &FuzzyPattern::new("")).unwrap();
        assert_eq!(row.detail.text, format!("Explode -> Entity {target}"));
    }
}
