//! Per-blend-node animation transitions via ECS components and [`EntityEvent`] observers.

use alloc::vec::Vec;
use bevy_curve::{Curve, EaseFunction};
use bevy_ecs::{
    component::Component,
    entity::Entity,
    event::EntityEvent,
    observer::On,
    reflect::ReflectComponent,
    system::{Commands, Query, Res},
};
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use bevy_time::Time;
use core::time::Duration;

use crate::{
    graph::AnimationWeight,
    playback::{AnimationFinished, AnimationPaused, AnimationTime},
};

/// [`EntityEvent`] that cross-fades a [`BlendNode`](crate::graph::BlendNode)
/// to a target child node over `duration` using an optional [`EaseFunction`].
///
/// Because transitions are scoped to individual blend nodes rather than an entire
/// player, multiple independent layers (e.g. upper body vs. lower body) can
/// transition concurrently without interfering with each other.
#[derive(EntityEvent, Clone, Copy, Debug)]
pub struct PlayTransition {
    /// The [`BlendNode`](crate::graph::BlendNode) entity managing the transition.
    #[event_target]
    pub blend_node: Entity,
    /// The child node entity to transition to.
    pub target: Entity,
    /// Cross-fade duration. Pass [`Duration::ZERO`] for an instant cut.
    pub duration: Duration,
    /// Easing curve applied to the fade-out progress (defaults to [`EaseFunction::Linear`]).
    pub curve: EaseFunction,
    /// Whether to restart (`replay`) the target child node from time `0.0`.
    pub replay: bool,
}

impl PlayTransition {
    /// Creates a linear cross-fade transition that replays `target`.
    pub const fn new(blend_node: Entity, target: Entity, duration: Duration) -> Self {
        Self {
            blend_node,
            target,
            duration,
            curve: EaseFunction::Linear,
            replay: true,
        }
    }

    /// Sets a custom [`EaseFunction`] for the fade curve.
    pub const fn with_curve(mut self, curve: EaseFunction) -> Self {
        self.curve = curve;
        self
    }

    /// Controls whether `target` restarts from the beginning on transition.
    pub const fn with_replay(mut self, replay: bool) -> Self {
        self.replay = replay;
        self
    }
}

/// Component placed on any [`BlendNode`](crate::graph::BlendNode) that manages
/// cross-fade transitions among its children.
#[derive(Component, Default, Clone, Debug, Reflect)]
#[reflect(Component, Default, Clone)]
pub struct TransitionState {
    /// The currently active ("main") child node receiving residual weight.
    active_child: Option<Entity>,
    /// Child nodes currently fading out, ordered from oldest to newest.
    fading_children: Vec<Entity>,
}

impl TransitionState {
    /// Creates an empty [`TransitionState`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the currently active main child node entity, if any.
    #[inline]
    pub fn active_child(&self) -> Option<Entity> {
        self.active_child
    }

    /// Returns the slice of child entities currently fading out (oldest to newest).
    #[inline]
    pub fn fading_children(&self) -> &[Entity] {
        &self.fading_children
    }
}

/// Component attached to a child node entity while it is fading out during a transition.
#[derive(Component, Clone, Copy, Debug, Reflect)]
#[reflect(Component, Clone)]
pub struct FadeOut {
    /// Initial weight captured when fade-out began.
    pub start_weight: f32,
    /// Current unnormalized layer weight in `[0.0, start_weight]`.
    pub current_weight: f32,
    /// Elapsed fade time in seconds.
    pub elapsed: f32,
    /// Total fade duration in seconds.
    pub duration: f32,
    /// Easing function governing fade-out decay.
    pub curve: EaseFunction,
}

/// Observer handling [`PlayTransition`] events on [`BlendNode`](crate::graph::BlendNode) entities.
pub(crate) fn on_play_transition(
    event: On<PlayTransition>,
    mut commands: Commands,
    mut blend_nodes: Query<Option<&mut TransitionState>>,
    mut child_nodes: Query<(
        Option<&mut AnimationTime>,
        &mut AnimationWeight,
        Option<&AnimationPaused>,
    )>,
) {
    let ev = *event;
    let Ok(maybe_state) = blend_nodes.get_mut(ev.blend_node) else {
        return;
    };

    let mut new_state = None;
    let state: &mut TransitionState = match maybe_state {
        Some(existing) => existing.into_inner(),
        None => new_state.insert(TransitionState::default()),
    };

    if let Some(old_child) = state.active_child.replace(ev.target)
        && old_child != ev.target
        && let Ok((_, old_weight, paused)) = child_nodes.get(old_child)
        && paused.is_none()
    {
        let duration = ev.duration.as_secs_f32();
        let start_weight = old_weight.0;
        commands.entity(old_child).insert(FadeOut {
            start_weight,
            current_weight: if duration <= 0.0 { 0.0 } else { start_weight },
            elapsed: 0.0,
            duration,
            curve: ev.curve,
        });
        state.fading_children.retain(|&c| c != old_child);
        state.fading_children.push(old_child);
    }

    // Cancel any active fade-out on the newly targeted child so it won't be stopped.
    state.fading_children.retain(|&c| c != ev.target);
    commands
        .entity(ev.target)
        .remove::<(FadeOut, AnimationPaused, AnimationFinished)>();

    if let Ok((maybe_time, mut weight, _)) = child_nodes.get_mut(ev.target) {
        if ev.replay
            && let Some(mut time) = maybe_time
        {
            time.replay();
        }
        // If there are no fading children, give the target full weight immediately.
        if state.fading_children.is_empty() {
            weight.0 = 1.0;
        }
    }

    if let Some(state_to_insert) = new_state {
        commands.entity(ev.blend_node).insert(state_to_insert);
    }
}

/// Stage 1 system that updates [`FadeOut`] weights and applies greedy-layer
/// weight normalization across fading children and the active child.
pub(crate) fn advance_transitions(
    time: Res<Time>,
    transitions: Query<&TransitionState>,
    mut fades: Query<&mut FadeOut>,
    mut weights: Query<&mut AnimationWeight>,
) {
    let dt = time.delta_secs();
    for state in &transitions {
        let mut remaining_weight = 1.0_f32;

        // Greedy layer: newest transition gets priority, active child gets residual.
        for &child in state.fading_children.iter().rev() {
            let Ok(mut fade) = fades.get_mut(child) else {
                continue;
            };
            if fade.duration <= 0.0 {
                fade.current_weight = 0.0;
            } else {
                fade.elapsed = (fade.elapsed + dt).min(fade.duration);
                let progress = (fade.elapsed / fade.duration).clamp(0.0, 1.0);
                let eased = fade.curve.sample_clamped(progress);
                fade.current_weight = (fade.start_weight * (1.0 - eased)).max(0.0);
            }

            if let Ok(mut w) = weights.get_mut(child) {
                w.0 = fade.current_weight * remaining_weight;
                remaining_weight = (remaining_weight - w.0).max(0.0);
            }
        }

        if let Some(active) = state.active_child
            && let Ok(mut w) = weights.get_mut(active)
        {
            w.0 = remaining_weight;
        }
    }
}

/// Stage 5 system that cleans up completed [`FadeOut`] transitions, pausing
/// and zeroing the expired child nodes.
pub(crate) fn expire_completed_transitions(
    mut commands: Commands,
    mut transitions: Query<&mut TransitionState>,
    fades: Query<&FadeOut>,
    mut weights: Query<&mut AnimationWeight>,
) {
    for mut state in &mut transitions {
        state.fading_children.retain(|&child| {
            let expire = fades.get(child).map_or(true, |f| f.current_weight <= 0.0);
            if expire {
                if let Ok(mut w) = weights.get_mut(child) {
                    w.0 = 0.0;
                }
                commands
                    .entity(child)
                    .remove::<FadeOut>()
                    .insert(AnimationPaused);
            }
            !expire
        });
    }
}
