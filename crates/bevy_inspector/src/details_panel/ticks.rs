//! The change ticks of the components shown in the details panel, and the marks on the
//! components and fields the app writes between refreshes.
//!
//! An expanded card shows how long ago its component was added and changed, as in "added 2m 14s
//! ago, changed this frame", with the two ticks on a second line. The ages are estimated from the
//! [`TickLog`](super::TickLog) and follow real time on every refresh.
//!
//! A component the app wrote since the previous refresh shows an accent bar on the right edge of
//! its card header, whether the card is expanded or collapsed. Change ticks are kept per
//! component, not per field, so within an expanded card the same bar marks each row whose shown
//! value differs from the one shown before the refresh. A write that leaves every value as it was
//! marks only the header. Edits made through the panel mark nothing, and every mark clears on the
//! next refresh without a write.

use alloc::{format, string::String, vec::Vec};
use core::time::Duration;

use bevy_ecs::{
    change_detection::{ComponentTicks, Tick},
    component::{Component, ComponentId},
    entity::Entity,
    hierarchy::Children,
    system::{Query, Res, SystemChangeTick},
    world::World,
};
use bevy_feathers::{
    constants::{fonts, size},
    display::caption,
    font_styles::InheritableFont,
    theme::{ThemeBorderColor, ThemeTextColor, ThemeToken},
    tokens,
};
use bevy_platform::collections::{HashMap, HashSet};
use bevy_scene::{bsn, Scene};
use bevy_text::{FontSourceTemplate, FontWeight, LineBreak, TextLayout};
use bevy_time::{Real, Time};
use bevy_ui::{px, widget::Text, Node, UiRect};

use super::{
    rows::{descendant_with, spawn_child_scene},
    tick_log::{tick_age, TickLog},
    ComponentDetails, DetailsSyncState,
};

#[derive(Component, Debug, Clone, Copy)]
pub(super) struct InspectorDetailsTicks(pub(super) ComponentTicks);

pub(super) const WRITE_BAR_WIDTH: f32 = 2.0;
pub(super) const UNWRITTEN_BAR: ThemeToken = tokens::TAB_STRIPE;
const WRITTEN_BAR: ThemeToken = tokens::TAB_STRIPE_SELECTED;

/// The text of the ticks row, with the ages of `ticks` in `world` on one line and the ticks on
/// the next.
pub(super) fn ticks_text(world: &World, ticks: ComponentTicks) -> String {
    let line = format!(
        "added tick {}, changed tick {}",
        ticks.added.get(),
        ticks.changed.get()
    );
    match (tick_age(world, ticks.added), tick_age(world, ticks.changed)) {
        (Some(added), Some(changed)) => format!("added {added}, changed {changed}\n{line}"),
        _ => line,
    }
}

/// Formats the ticks row text from `ticks`, `now`, `elapsed`, and `log`.
fn format_ticks_text(
    ticks: ComponentTicks,
    now: Tick,
    elapsed: Option<Duration>,
    log: Option<&TickLog>,
) -> String {
    let line = format!(
        "added tick {}, changed tick {}",
        ticks.added.get(),
        ticks.changed.get()
    );
    let ages = elapsed
        .zip(log)
        .and_then(|(elapsed, log)| {
            Some((
                log.age(ticks.added, now, elapsed)?,
                log.age(ticks.changed, now, elapsed)?,
            ))
        });
    match ages {
        Some((added, changed)) => format!("added {added}, changed {changed}\n{line}"),
        None => line,
    }
}

/// Refreshes the displayed tick-age text on all expanded [`InspectorDetailsTicks`] rows without
/// triggering full component card diffs.
pub(super) fn sync_details_ticks_text(
    time: Option<Res<Time<Real>>>,
    log: Option<Res<TickLog>>,
    change_tick: SystemChangeTick,
    mut ticks_rows: Query<(&InspectorDetailsTicks, &mut Text)>,
) {
    let now = change_tick.this_run();
    let elapsed = time.map(|t| t.elapsed());
    let log = log.as_deref();
    for (ticks, mut text) in &mut ticks_rows {
        let next = format_ticks_text(ticks.0, now, elapsed, log);
        if text.0 != next {
            text.0 = next;
        }
    }
}

/// Remembers the changed tick of a component the panel just wrote, so the write is not marked.
pub(super) fn record_inspector_write(world: &mut World, entity: Entity, id: ComponentId) {
    let Some(ticks) = world
        .get_entity(entity)
        .ok()
        .and_then(|entity| entity.get_change_ticks_by_id(id))
    else {
        return;
    };
    if let Some(mut state) = world.get_resource_mut::<DetailsSyncState>() {
        state.inspector_writes.insert((entity, id), ticks.changed);
    }
}

/// Computes which components on `entity` the app wrote since the last refresh, leaving out writes
/// made through the panel, and updates [`DetailsSyncState`].
pub(super) fn update_written_by_app(world: &mut World, entity: Entity) {
    let mut ticks_snapshot = Vec::new();
    if let Ok(entity_ref) = world.get_entity(entity) {
        for id in entity_ref.archetype().iter_components() {
            if let Some(ticks) = entity_ref.get_change_ticks_by_id(id) {
                ticks_snapshot.push((id, ticks));
            }
        }
    }

    let mut state = world.resource_mut::<DetailsSyncState>();
    let mut changed = HashMap::with_capacity(ticks_snapshot.len());
    let mut written = HashSet::default();
    for (id, ticks) in ticks_snapshot {
        let moved = state
            .changed
            .get(&id)
            .is_some_and(|last| *last != ticks.changed);
        let by_inspector = state.inspector_writes.get(&(entity, id)) == Some(&ticks.changed);
        if moved && !by_inspector {
            written.insert(id);
        }
        changed.insert(id, ticks.changed);
    }
    state.changed = changed;
    state.inspector_writes.clear();
    state.written = written;
}

/// Spawns the ticks row below the header of `group`, returning its text entity.
pub(super) fn spawn_ticks_row(
    world: &mut World,
    group: Entity,
    component: &ComponentDetails,
) -> Option<Entity> {
    let ticks = component.ticks?;
    let row = spawn_child_scene(world, group, ticks_row(ticks_text(world, ticks)))?;
    world.entity_mut(group).insert_child(1, row);
    let text = descendant_with::<Text>(world, row)?;
    world
        .entity_mut(text)
        .insert(InspectorDetailsTicks(ticks));
    Some(text)
}

/// Colors the write bar of `entity` as written or not.
pub(super) fn show_bar(world: &mut World, entity: Entity, written: bool) {
    let token = match written {
        true => WRITTEN_BAR,
        false => UNWRITTEN_BAR,
    };
    if let Ok(mut entity) = world.get_entity_mut(entity)
        && entity
            .get::<ThemeBorderColor>()
            .is_none_or(|color| color.0 != token)
    {
        entity.insert(ThemeBorderColor(token));
    }
}

/// Whether the write bar of `entity` is colored as written.
#[cfg(test)]
fn bar_shown(world: &World, entity: Option<Entity>) -> bool {
    entity
        .and_then(|entity| world.get::<ThemeBorderColor>(entity))
        .is_some_and(|color| color.0 == WRITTEN_BAR)
}

/// Whether the header of `component` is marked as written.
#[cfg(test)]
pub(super) fn header_marked(world: &World, component: &str) -> bool {
    let group = super::find_details_group(world, component);
    let header = group.and_then(|g| descendant_with::<super::sync::InspectorDetailsHeader>(world, g));
    bar_shown(world, header)
}

/// The sorted paths of the rows of `component` marked as written.
#[cfg(test)]
pub(super) fn marked_paths(world: &World, component: &str) -> Vec<String> {
    let mut paths: Vec<String> = world
        .iter_entities()
        .filter_map(|entity_ref| {
            let widget = entity_ref.get::<super::InspectorFieldWidget>()?;
            (&*widget.component.0 == component && bar_shown(world, widget.row))
                .then(|| widget.path.clone())
        })
        .collect();
    paths.sort();
    paths
}

/// The text color of the name in the header of `component`.
#[cfg(test)]
pub(super) fn name_color(world: &World, component: &str) -> Option<ThemeToken> {
    let group = super::find_details_group(world, component)?;
    let name = descendant_with::<super::sync::InspectorDetailsName>(world, group)?;
    Some(world.get::<ThemeTextColor>(name)?.0.clone())
}

/// The scene of the ticks row, a single line of dim small text.
fn ticks_row(text: String) -> impl Scene {
    bsn! {
        Node {
            padding: UiRect::axes(px(8), px(3)),
        }
        InheritableFont {
            font: FontSourceTemplate::Families(fonts::SANS),
            font_size: size::SMALL_FONT,
            weight: FontWeight::NORMAL,
        }
        Children [
            @caption(text)
            TextLayout {
                linebreak: LineBreak::NoWrap,
            }
            ThemeTextColor(tokens::TEXT_DIM)
        ]
    }
}
