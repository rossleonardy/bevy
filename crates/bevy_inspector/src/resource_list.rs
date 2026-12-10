//! A panel listing the resources of the local world, and the systems that keep it in sync.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::ops::Range;

use bevy_app::{Propagate, PropagateOver};
use bevy_ecs::{
    change_detection::{DetectChanges, Ref},
    component::{Component, ComponentId, ComponentInfo},
    entity::{Entity, EntityHashSet},
    event::EntityEvent,
    hierarchy::Children,
    observer::On,
    query::{Added, Changed, With},
    reflect::{AppTypeRegistry, ReflectComponent, ReflectResource},
    resource::Resource,
    schedule::{IntoScheduleConfigs, ScheduleConfigs},
    system::{Commands, In, IntoSystem, Query, Res, ResMut, ScheduleSystem},
    template::template,
    world::World,
};
use bevy_feathers::{
    constants::{fonts, size},
    containers::subpane_body,
    controls::{
        FeathersFlatTreeItem, FeathersFlatTreeView, FeathersTextInput, FeathersTextInputContainer,
    },
    display::icon,
    theme::{SurfaceLevel, ThemeContext, ThemeTextColor, ThemeToken},
    tokens,
};
use bevy_fuzzy::{FuzzyPattern, RankedMatch};
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use bevy_scene::{bsn, bsn_list, on, CommandsSceneExt, Scene};
use bevy_text::{
    EditableText, FontSize, FontSourceTemplate, FontWeight, LineBreak, Placeholder, TextEdit,
    TextEditChange, TextFont, TextLayout,
};
use bevy_ui::{
    diff::{
        apply_diff_with, count_into_component, run_diff, window, DiffCount, DiffData, DiffHandler,
        DiffItem, DiffRange, DiffSlot,
    },
    px,
    widget::Text,
    AlignItems, Display, Node, UiRect,
};
use bevy_ui_widgets::{tree_view_self_update, ValueChange};

use crate::{
    entity_tree::{row_label, row_label_entity, write_label, InspectorRowLabel, FILTER_ICON},
    resource_list_visible, sync_when_shown, InspectableEntity, InspectorSelection, InspectorSource,
    InspectorSources, PanelSync,
};

/// The default number of rows a resource list shows before summarizing the rest in one row.
pub const MAX_RESOURCE_ROWS: usize = 200;

/// The tree view that holds the resource list rows.
#[derive(Component, Debug, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
pub struct InspectorResourceList {
    /// The number of resource rows shown. Further resources are counted in a final row.
    pub max_rows: usize,
}

impl Default for InspectorResourceList {
    fn default() -> Self {
        Self {
            max_rows: MAX_RESOURCE_ROWS,
        }
    }
}

impl DiffRange for InspectorResourceList {
    fn range(&self, len: usize) -> Range<usize> {
        0..self.max_rows.min(len)
    }
}

/// Data displayed by a row of the resource list.
#[derive(Debug, Clone, PartialEq, Eq, Reflect)]
#[reflect(Debug, Clone, PartialEq)]
pub struct ResourceRowData {
    /// The entity holding the resource in the local world.
    pub inspected: Entity,
    /// The label text and highlighted filter match indices.
    pub label: InspectorRowLabel,
    /// Whether the resource type is registered with [`ReflectComponent`].
    pub reflected: bool,
}

impl DiffItem for ResourceRowData {
    type Id = Entity;

    fn id(&self) -> &Self::Id {
        &self.inspected
    }

    fn content_eq(&self, other: &Self) -> bool {
        self.label == other.label && self.reflected == other.reflected
    }
}

/// A row of the resource list, holding its [`ResourceRowData`].
pub type InspectorResourceRow = DiffData<ResourceRowData>;

/// The final row of a resource list, counting the resources beyond its row limit.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
pub struct InspectorResourceOverflow {
    /// Total matched resources before capping to `max_rows`.
    pub total: usize,
}

impl DiffCount for InspectorResourceOverflow {
    fn count(&self) -> usize {
        self.total
    }

    fn set_count(&mut self, count: usize) {
        self.total = count;
    }
}

/// Marker for the text input holding the resource list filter query.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
pub struct ResourceListFilterInput;

/// The query filtering the resource list.
///
/// While it is blank, the list shows every resource. Otherwise it shows the resources whose short
/// type name fuzzy matches the query (see [`FuzzyPattern`]), best match first, with the matched
/// characters highlighted.
#[derive(Resource, Debug, Default, Clone, PartialEq, Eq, Reflect)]
#[reflect(Resource, Debug, Default, Clone, PartialEq)]
pub struct ResourceListFilter(pub String);

/// Anchor slot inside [`InspectorResourceList`] where diff-managed resource rows are spliced.
#[derive(Component, Debug, Default, Clone, Copy, Reflect)]
#[reflect(Component, Debug, Default, Clone)]
#[require(DiffSlot)]
pub struct ResourceListSlot;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ResourceCatalogEntry {
    unreflected: bool,
    name: String,
    entity: Entity,
}

/// Cached sorted snapshot of the local world's resources, refreshed on [`ResourceListSync`].
#[derive(Resource, Default)]
pub(crate) struct ResourceCatalog {
    resources: EntityHashSet,
    entries: Vec<ResourceCatalogEntry>,
    local: bool,
    initialized: bool,
}

/// Pacing of the resource list synchronization pass.
pub type ResourceListSync = PanelSync<InspectorResourceList>;

/// The filter box and the scrolling list of the local world's resources, one row per resource.
///
/// Resources whose type is registered with [`ReflectComponent`] come first. The others follow
/// with dimmed labels, since the details panel cannot show their fields.
pub fn resource_list_body() -> impl Scene {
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
                ResourceListFilterInput
                @FeathersTextInput
                TextFont {
                    font_size: size::SMALL_FONT,
                }
                template(|_| Ok(Placeholder::new("Filter...")))
                on(inspector_resource_filter_changed)
            ]
            --
            InspectorResourceList
            @FeathersFlatTreeView {
                @rows: bsn_list! {
                    ResourceListSlot
                    --
                    @overflow_row()
                },
            }
            Node {
                flex_grow: 1.0,
                min_height: px(0),
            }
            on(tree_view_self_update)
            on(inspector_resource_selected)
        ]
    }
}

/// Observer that records the resource entity of the selected row in [`InspectorSelection`].
pub fn inspector_resource_selected(
    change: On<ValueChange<Option<Entity>>>,
    lists: Query<(), With<InspectorResourceList>>,
    rows: Query<&InspectorResourceRow>,
    mut selection: ResMut<InspectorSelection>,
) {
    if !lists.contains(change.source) {
        return;
    }

    selection.0 = change
        .value
        .and_then(|row| rows.get(row).ok())
        .map(|row| InspectableEntity::new(row.inspected, InspectorSource::Local));
}

/// Observer that copies the filter input's text into [`ResourceListFilter`].
pub fn inspector_resource_filter_changed(
    change: On<TextEditChange>,
    inputs: Query<&EditableText, With<ResourceListFilterInput>>,
    mut filter: ResMut<ResourceListFilter>,
) {
    let Ok(input) = inputs.get(change.event_target()) else {
        return;
    };
    let query = input.value();
    if filter.0 != query {
        filter.0 = query.to_string();
    }
}

/// Shows the [`ResourceListFilter`] query in the filter inputs when it is set by other means than
/// typing.
pub(crate) fn sync_resource_filter_input(
    filter: Res<ResourceListFilter>,
    mut inputs: Query<(Ref<ResourceListFilterInput>, &mut EditableText)>,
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

pub(crate) fn resource_list_sync_systems() -> ScheduleConfigs<ScheduleSystem> {
    (
        resource_list_visible.pipe(sync_when_shown::<InspectorResourceList>),
        refresh_resource_catalog.run_if(resource_list_visible),
        (
            rank_resources
                .pipe(count_into_component::<InspectorResourceOverflow, _>())
                .pipe(window::<InspectorResourceList, _>())
                .pipe(build_resource_rows)
                .pipe(run_diff)
                .pipe(apply_diff_with::<ResourceListSlot, _, _>(ResourceRowHandler)),
            sync_overflow_footer,
        )
            .chain()
            .run_if(resource_list_visible)
            .run_if(resource_list_dirty),
    )
        .chain()
}

fn resource_list_dirty(
    catalog: Res<ResourceCatalog>,
    filter: Res<ResourceListFilter>,
    changed_lists: Query<(), Changed<InspectorResourceList>>,
    added_slots: Query<(), Added<ResourceListSlot>>,
) -> bool {
    catalog.is_changed()
        || filter.is_changed()
        || !changed_lists.is_empty()
        || !added_slots.is_empty()
}

fn live_resources(world: &World) -> impl Iterator<Item = (ComponentId, Entity)> + '_ {
    world
        .resource_entities()
        .iter()
        .filter(|(id, entity)| {
            world
                .get_entity(*entity)
                .is_ok_and(|entity_ref| entity_ref.contains_id(*id))
        })
}

fn refresh_resource_catalog(world: &mut World) {
    let due = ResourceListSync::tick(world);
    let sources_changed = world.is_resource_changed::<InspectorSources>();
    if !due && !sources_changed && world.resource::<ResourceCatalog>().initialized {
        return;
    }

    let local = world
        .resource::<InspectorSources>()
        .sources
        .contains(&InspectorSource::Local);

    let (changed, live_count) = {
        let catalog = world.resource::<ResourceCatalog>();
        let mut live_count = 0usize;
        let mut all_present = catalog.initialized && catalog.local == local;
        if local {
            for (_, entity) in live_resources(world) {
                live_count += 1;
                if all_present && !catalog.resources.contains(&entity) {
                    all_present = false;
                }
            }
        }
        (!all_present || live_count != catalog.resources.len(), live_count)
    };

    if !changed {
        return;
    }

    let mut resources = EntityHashSet::with_capacity(live_count);
    let mut entries = Vec::with_capacity(live_count);
    if local {
        let registry = world.get_resource::<AppTypeRegistry>().map(|r| r.read());
        for (id, entity) in live_resources(world) {
            resources.insert(entity);
            let info = world.components().get_info(id);
            let registration = info
                .and_then(ComponentInfo::type_id)
                .and_then(|type_id| registry.as_ref()?.get(type_id));
            let reflected = registration
                .is_some_and(|reg| reg.data::<ReflectComponent>().is_some());
            let name = registration
                .map(|reg| reg.type_info().type_path_table().short_path().to_string())
                .unwrap_or_else(|| {
                    info.map(|info| ComponentInfo::name(info).shortname().to_string())
                        .unwrap_or_else(|| id.index().to_string())
                });
            entries.push(ResourceCatalogEntry {
                unreflected: !reflected,
                name,
                entity,
            });
        }
        entries.sort();
    }

    let mut catalog = world.resource_mut::<ResourceCatalog>();
    catalog.resources = resources;
    catalog.entries = entries;
    catalog.local = local;
    catalog.initialized = true;
}

fn rank_resources(
    catalog: Res<ResourceCatalog>,
    filter: Option<Res<ResourceListFilter>>,
) -> Vec<RankedMatch> {
    let query = filter
        .as_deref()
        .map(|filter| filter.0.trim())
        .unwrap_or_default();
    FuzzyPattern::new(query).rank(&catalog.entries, |entry| entry.name.as_str())
}

fn build_resource_rows(
    In(ranked): In<Vec<RankedMatch>>,
    catalog: Res<ResourceCatalog>,
) -> Vec<ResourceRowData> {
    ranked
        .into_iter()
        .map(|ranked| {
            let entry = &catalog.entries[ranked.index];
            ResourceRowData {
                inspected: entry.entity,
                label: InspectorRowLabel {
                    text: entry.name.clone(),
                    matched: ranked.matched.indices,
                },
                reflected: !entry.unreflected,
            }
        })
        .collect()
}

fn sync_overflow_footer(
    lists: Query<&InspectorResourceList>,
    mut overflow: Query<(&InspectorResourceOverflow, &mut Text, &mut Node)>,
) {
    let max_rows = lists
        .iter()
        .next()
        .map(|list| list.max_rows)
        .unwrap_or(MAX_RESOURCE_ROWS);
    for (overflow, mut text, mut node) in &mut overflow {
        let hidden = overflow.total.saturating_sub(max_rows);
        if hidden == 0 {
            if node.display != Display::None {
                node.display = Display::None;
            }
        } else {
            let next = format!("{hidden} more");
            if text.0 != next {
                text.0 = next;
            }
            if node.display != Display::Flex {
                node.display = Display::Flex;
            }
        }
    }
}

struct ResourceRowHandler;

impl DiffHandler<ResourceRowData> for ResourceRowHandler {
    fn insert(&mut self, item: &ResourceRowData, _world: &World, commands: &mut Commands) -> Entity {
        let row = commands.spawn_scene(resource_row(item)).id();
        if !item.label.matched.is_empty() {
            let label = item.label.clone();
            commands.queue(move |world: &mut World| {
                if let Some(label_entity) = row_label_entity(world, row) {
                    write_label(world, label_entity, label);
                }
            });
        }
        row
    }

    fn update(
        &mut self,
        row: Entity,
        old: &ResourceRowData,
        new: &ResourceRowData,
        world: &World,
        commands: &mut Commands,
    ) -> Option<Entity> {
        let Some(label_entity) = row_label_entity(world, row) else {
            return None;
        };
        if old.reflected != new.reflected {
            commands
                .entity(label_entity)
                .insert(ThemeTextColor(row_text_color(new.reflected)));
        }
        if old.label != new.label
            || (old.reflected != new.reflected && !new.label.matched.is_empty())
        {
            let label = new.label.clone();
            commands.queue(move |world: &mut World| {
                write_label(world, label_entity, label);
            });
        }
        None
    }
}

fn row_text_color(reflected: bool) -> ThemeToken {
    if reflected {
        tokens::LISTROW_TEXT
    } else {
        tokens::LISTROW_TEXT_DISABLED
    }
}

fn resource_row(item: &ResourceRowData) -> impl Scene + use<> {
    let color = row_text_color(item.reflected);
    let text = item.label.text.clone();
    bsn! {
        @FeathersFlatTreeItem {
            @label: bsn_list! {
                @row_label(text)
                ThemeTextColor({color.clone()})
                Node {
                    min_width: px(0),
                    flex_basis: px(0),
                    flex_grow: 1.0,
                }
                TextLayout {
                    linebreak: LineBreak::NoWrap,
                }
            },
        }
    }
}

fn overflow_row() -> impl Scene {
    bsn! {
        InspectorResourceOverflow
        Text(String::new())
        TextFont {
            font: FontSourceTemplate::Families(fonts::SANS),
            font_size: FontSize::Px(14.0),
            weight: FontWeight::NORMAL,
        }
        PropagateOver<TextFont>
        ThemeTextColor(tokens::LISTROW_TEXT_DISABLED)
        Node {
            display: Display::None,
            min_height: size::ROW_HEIGHT,
            align_items: AlignItems::Center,
            padding: UiRect::left(px(24)),
        }
        TextLayout {
            linebreak: LineBreak::NoWrap,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        details_panel::{find_details_group, InspectorDetailsBody, InspectorField},
        entity_tree::InspectorUi,
        InspectorPlugin,
    };
    use bevy_app::{App, TaskPoolPlugin};
    use bevy_asset::{AssetApp, AssetPlugin};
    use bevy_ecs::{
        hierarchy::ChildOf,
        reflect::ReflectResource,
        resource::{IsResource, Resource},
    };
    use bevy_feathers::theme::ThemeToken;
    use bevy_reflect::TypePath;

    #[derive(Resource, Reflect, Default)]
    #[reflect(Resource, Default)]
    struct Alpha {
        value: f32,
    }

    #[derive(Resource, Reflect, Default)]
    #[reflect(Resource, Default)]
    struct Zeta;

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
        app.register_type::<Alpha>().register_type::<Zeta>();
        app
    }

    #[derive(Resource)]
    struct AaaUnreflected;

    #[derive(Resource, Reflect, Default)]
    #[reflect(Resource, Default)]
    struct AzetaX;

    #[derive(Resource, Reflect)]
    struct Unregistered;

    fn spawn_list(app: &mut App) -> Entity {
        spawn_capped_list(app, MAX_RESOURCE_ROWS)
    }

    fn spawn_capped_list(app: &mut App, max_rows: usize) -> Entity {
        use bevy_scene::WorldSceneExt;
        let panel = app.world_mut().spawn(InspectorUi).id();
        let list = app
            .world_mut()
            .spawn((InspectorResourceList { max_rows }, ChildOf(panel)))
            .observe(inspector_resource_selected)
            .id();
        app.world_mut().spawn((ResourceListSlot, ChildOf(list)));
        let overflow = app.world_mut().spawn_scene(overflow_row()).unwrap().id();
        app.world_mut().entity_mut(overflow).insert(ChildOf(list));
        list
    }

    fn overflow_text(app: &App, list: Entity) -> Option<String> {
        let children = app.world().get::<Children>(list)?;
        let last = *children.last()?;
        app.world().get::<InspectorResourceOverflow>(last)?;
        if app.world().get::<Node>(last)?.display == Display::None {
            return None;
        }
        Some(app.world().get::<Text>(last)?.0.clone())
    }

    fn sync(app: &mut App) {
        app.world_mut()
            .resource_mut::<ResourceListSync>()
            .set_dirty();
        app.update();
    }

    fn resource_entity<R: Resource>(app: &App) -> Entity {
        let id = app.world().component_id::<R>().unwrap();
        app.world().resource_entities().get(id).unwrap()
    }

    fn rows(app: &App, list: Entity) -> Vec<(Entity, Entity)> {
        app.world()
            .get::<Children>(list)
            .map(|children| {
                children
                    .iter()
                    .copied()
                    .filter_map(|row| {
                        Some((row, app.world().get::<InspectorResourceRow>(row)?.inspected))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn row_of(app: &App, list: Entity, inspected: Entity) -> Option<Entity> {
        rows(app, list)
            .into_iter()
            .find_map(|(row, shown)| (shown == inspected).then_some(row))
    }

    #[test]
    fn rows_follow_inserted_and_removed_resources_in_name_order() {
        let mut app = test_app();
        let list = spawn_list(&mut app);
        app.insert_resource(Zeta).insert_resource(Alpha::default());
        app.update();
        sync(&mut app);

        let alpha = resource_entity::<Alpha>(&app);
        let zeta = resource_entity::<Zeta>(&app);
        let shown: Vec<Entity> = rows(&app, list).into_iter().map(|(_, e)| e).collect();
        let alpha_at = shown.iter().position(|e| *e == alpha).unwrap();
        let zeta_at = shown.iter().position(|e| *e == zeta).unwrap();
        assert!(alpha_at < zeta_at);

        let before = rows(&app, list);
        sync(&mut app);
        assert_eq!(rows(&app, list), before);

        app.world_mut().remove_resource::<Zeta>();
        sync(&mut app);
        assert!(row_of(&app, list, zeta).is_none());
        assert!(row_of(&app, list, alpha).is_some());
    }

    #[test]
    fn resources_without_reflection_sort_after_reflected_ones() {
        let mut app = test_app();
        let list = spawn_list(&mut app);
        app.insert_resource(AaaUnreflected).insert_resource(Zeta);
        app.update();
        sync(&mut app);

        let shown: Vec<Entity> = rows(&app, list).into_iter().map(|(_, e)| e).collect();
        let zeta_at = shown
            .iter()
            .position(|e| *e == resource_entity::<Zeta>(&app))
            .unwrap();
        let unreflected_at = shown
            .iter()
            .position(|e| *e == resource_entity::<AaaUnreflected>(&app))
            .unwrap();
        assert!(zeta_at < unreflected_at);
    }

    #[test]
    fn rows_beyond_the_limit_are_counted_in_a_final_row() {
        let mut app = test_app();
        let list = spawn_capped_list(&mut app, 3);
        app.update();
        sync(&mut app);

        assert_eq!(rows(&app, list).len(), 3);
        let hidden: usize = overflow_text(&app, list)
            .unwrap()
            .strip_suffix(" more")
            .unwrap()
            .parse()
            .unwrap();
        assert!(hidden > 0);

        app.insert_resource(Zeta);
        sync(&mut app);
        assert_eq!(rows(&app, list).len(), 3);
        assert_eq!(
            overflow_text(&app, list),
            Some(alloc::format!("{} more", hidden + 1))
        );

        app.world_mut()
            .get_mut::<InspectorResourceList>(list)
            .unwrap()
            .max_rows = usize::MAX;
        sync(&mut app);
        assert_eq!(overflow_text(&app, list), None);
        assert_eq!(rows(&app, list).len(), hidden + 4);
    }

    #[test]
    fn clicking_a_row_selects_the_resource_entity() {
        let mut app = test_app();
        let list = spawn_list(&mut app);
        app.insert_resource(Alpha::default());
        app.update();
        sync(&mut app);

        let alpha = resource_entity::<Alpha>(&app);
        let row = row_of(&app, list, alpha).unwrap();
        app.world_mut().trigger(ValueChange {
            source: list,
            value: Some(row),
            is_final: true,
        });
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<InspectorSelection>().0,
            Some(InspectableEntity::new(alpha, InspectorSource::Local))
        );
    }

    #[test]
    fn editing_a_selected_resource_in_the_details_panel_changes_it() {
        let mut app = test_app();
        app.add_plugins(bevy_text::TextPlugin);
        let mut units = bevy_feathers::controls::UnitsRegistry::default();
        units.insert(&bevy_feathers::controls::Dimensionless);
        app.insert_resource(units);
        app.insert_resource(bevy_feathers::theme::UiTheme(
            bevy_feathers::dark_theme::create_dark_theme(),
        ));
        app.init_resource::<bevy_input_focus::InputFocus>();
        app.world_mut().spawn((InspectorUi, InspectorDetailsBody));
        let list = spawn_list(&mut app);
        app.insert_resource(Alpha { value: 1.0 });
        app.update();
        sync(&mut app);

        let alpha = resource_entity::<Alpha>(&app);
        let row = row_of(&app, list, alpha).unwrap();
        app.world_mut().trigger(ValueChange {
            source: list,
            value: Some(row),
            is_final: true,
        });
        app.update();

        assert!(find_details_group(app.world(), Alpha::type_path()).is_some());
        assert!(find_details_group(app.world(), IsResource::type_path()).is_none());
        let input = app
            .world_mut()
            .query::<(Entity, &InspectorField)>()
            .iter(app.world())
            .find(|(_, field)| field.path == "value")
            .map(|(entity, _)| entity)
            .unwrap();
        app.world_mut().trigger(ValueChange {
            source: input,
            value: 2.5_f32,
            is_final: true,
        });
        app.update();
        assert_eq!(app.world().resource::<Alpha>().value, 2.5);
    }

    fn set_filter(app: &mut App, query: &str) {
        app.world_mut().resource_mut::<ResourceListFilter>().0 = query.into();
        app.update();
    }

    fn label_of(app: &App, list: Entity, inspected: Entity) -> InspectorRowLabel {
        let row = row_of(app, list, inspected).unwrap();
        let label = row_label_entity(app.world(), row).unwrap();
        app.world().get::<InspectorRowLabel>(label).unwrap().clone()
    }

    #[test]
    fn filter_shows_matching_resources_with_highlighted_labels() {
        let mut app = test_app();
        let list = spawn_list(&mut app);
        app.insert_resource(Alpha::default()).insert_resource(Zeta);
        app.update();
        sync(&mut app);
        let alpha = resource_entity::<Alpha>(&app);
        let zeta = resource_entity::<Zeta>(&app);

        set_filter(&mut app, "zeta");
        assert!(row_of(&app, list, alpha).is_none());
        assert_eq!(label_of(&app, list, zeta).matched, [0, 1, 2, 3]);

        set_filter(&mut app, " ");
        assert!(row_of(&app, list, alpha).is_some());
        assert!(label_of(&app, list, zeta).matched.is_empty());
    }

    #[test]
    fn filtered_rows_are_ranked_and_capped() {
        let mut app = test_app();
        app.register_type::<AzetaX>();
        let list = spawn_capped_list(&mut app, 1);
        app.insert_resource(AzetaX).insert_resource(Zeta);
        app.update();
        sync(&mut app);

        set_filter(&mut app, "zeta");
        let shown: Vec<Entity> = rows(&app, list).into_iter().map(|(_, e)| e).collect();
        assert_eq!(shown, [resource_entity::<Zeta>(&app)]);
        assert_eq!(overflow_text(&app, list), Some("1 more".into()));
    }

    #[test]
    fn a_selected_resource_is_highlighted_again_when_it_matches() {
        let mut app = test_app();
        let list = spawn_list(&mut app);
        app.world_mut()
            .entity_mut(list)
            .insert(bevy_ui_widgets::SelectedTreeItem::default());
        app.insert_resource(Alpha::default()).insert_resource(Zeta);
        app.update();
        sync(&mut app);
        let alpha = resource_entity::<Alpha>(&app);
        let selected = |app: &App| {
            app.world()
                .get::<bevy_ui_widgets::SelectedTreeItem>(list)
                .unwrap()
                .0
        };

        app.world_mut().resource_mut::<InspectorSelection>().0 =
            Some(InspectableEntity::new(alpha, InspectorSource::Local));
        app.update();
        assert_eq!(selected(&app), row_of(&app, list, alpha));

        set_filter(&mut app, "zeta");
        assert!(row_of(&app, list, alpha).is_none());
        set_filter(&mut app, "");
        let row = row_of(&app, list, alpha);
        assert!(row.is_some());
        assert_eq!(selected(&app), row);
        assert_eq!(
            app.world().resource::<InspectorSelection>().0,
            Some(InspectableEntity::new(alpha, InspectorSource::Local))
        );
    }

    #[test]
    fn highlighted_labels_of_dimmed_rows_stay_dimmed() {
        let mut app = test_app();
        let list = spawn_list(&mut app);
        app.register_type::<Unregistered>();
        app.insert_resource(Unregistered);
        app.update();
        set_filter(&mut app, "unreg");

        let row = rows(&app, list)[0].0;
        let label = row_label_entity(app.world(), row).unwrap();
        let colors: Vec<ThemeToken> = app
            .world()
            .get::<Children>(label)
            .unwrap()
            .iter()
            .filter_map(|span| app.world().get::<ThemeTextColor>(*span))
            .map(|color| color.0.clone())
            .collect();
        assert!(colors.contains(&tokens::TEXT_ACCENT));
        assert!(colors.contains(&tokens::LISTROW_TEXT_DISABLED));
    }

    #[test]
    fn filter_input_and_resource_stay_in_step() {
        let mut app = test_app();
        app.add_plugins(bevy_text::TextPlugin);
        let input = app
            .world_mut()
            .spawn((ResourceListFilterInput, EditableText::default()))
            .observe(inspector_resource_filter_changed)
            .id();
        app.update();

        set_filter(&mut app, "time");
        assert_eq!(
            app.world().get::<EditableText>(input).unwrap().value(),
            "time"
        );

        app.world_mut()
            .get_mut::<EditableText>(input)
            .unwrap()
            .queue_edit(TextEdit::Insert("r".into()));
        app.update();
        assert_eq!(app.world().resource::<ResourceListFilter>().0, "timer");
    }

    #[cfg(feature = "remote")]
    #[test]
    fn shows_no_rows_without_the_local_source() {
        let mut app = test_app();
        app.insert_resource(InspectorSources::remote_main("localhost", 1));
        let list = spawn_list(&mut app);
        app.insert_resource(Alpha::default());
        app.update();
        sync(&mut app);
        assert!(rows(&app, list).is_empty());
    }
}
