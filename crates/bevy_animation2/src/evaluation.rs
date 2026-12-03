//! Two-pass animation evaluation (top-down time advancement + bottom-up typed component mixing)
//! and unified event dispatch.

use alloc::{boxed::Box, vec::Vec};
use bevy_asset::Assets;
use bevy_ecs::{
    component::{Component, Mutable},
    entity::Entity,
    query::{Or, With},
    system::{Commands, Local, Query, Res},
};
use bevy_platform::collections::{HashMap, HashSet};
use bevy_time::{Fixed, Time};
use core::cell::RefCell;
use thread_local::ThreadLocal;
use tracing::warn;

use crate::{
    clip::AnimationClip,
    curve::{ComponentCurveEvaluator, PropertyId},
    event::{
        AnimationEventTarget, AnimationFinishedEvent, AnimationLooped, AnimationStarted,
        TriggeredEvents,
    },
    graph::{
        AnimationAdvance, AnimationRoot, AnimationSchedule, AnimationWeight, CompiledBlendGraph,
        CompiledNodeKind,
    },
    mask::{AnimationMaskGroups, ComputedAnimationMask, ComputedPropertyFilter},
    playback::{AnimationFinished, AnimationPaused, AnimationTime, PlaybackSpeed, RepeatAnimation},
    target::{AnimatedBy, AnimationPose, AnimationTargetId, RestPose, TargetBindingIndex},
};

/// Per-thread cached curve evaluators for component `C`.
pub(crate) struct ComponentEvalScratch<C: Component<Mutability = Mutable>> {
    evaluators: HashMap<PropertyId, Box<dyn ComponentCurveEvaluator<C>>>,
    current_evaluators: Vec<PropertyId>,
    current_set: HashSet<PropertyId>,
}

impl<C: Component<Mutability = Mutable>> Default for ComponentEvalScratch<C> {
    fn default() -> Self {
        Self {
            evaluators: HashMap::default(),
            current_evaluators: Vec::new(),
            current_set: HashSet::default(),
        }
    }
}

impl<C: Component<Mutability = Mutable>> ComponentEvalScratch<C> {
    fn mark_active(&mut self, prop_id: PropertyId) {
        if self.current_set.insert(prop_id) {
            self.current_evaluators.push(prop_id);
        }
    }

    fn clear_active(&mut self) {
        for prop_id in self.current_evaluators.drain(..) {
            if let Some(eval) = self.evaluators.get_mut(&prop_id) {
                eval.reset();
            }
        }
        self.current_set.clear();
    }
}

/// Stage 2 system advancing playback in `PostUpdate` (handles both
/// [`AnimationSchedule::PostUpdate`] and [`AnimationSchedule::Manual`]).
pub(crate) fn advance_time_post_update(
    time: Res<Time>,
    mut commands: Commands,
    clips: Res<Assets<AnimationClip>>,
    mut roots: Query<(
        &AnimationRoot,
        &CompiledBlendGraph,
        Option<&mut AnimationAdvance>,
    )>,
    mut clip_nodes: Query<(
        &mut AnimationTime,
        &PlaybackSpeed,
        &RepeatAnimation,
        Option<&AnimationPaused>,
        Option<&AnimationFinished>,
    )>,
) {
    let frame_dt = time.delta_secs();
    for (root, compiled, mut manual_advance) in &mut roots {
        let dt = match root.schedule {
            AnimationSchedule::PostUpdate => frame_dt,
            AnimationSchedule::Manual => {
                if let Some(ref mut adv) = manual_advance {
                    let step = adv.0;
                    adv.0 = 0.0;
                    if step == 0.0 {
                        continue;
                    }
                    step
                } else {
                    continue;
                }
            }
            AnimationSchedule::FixedPostUpdate => continue,
        };

        advance_root_tree(dt, compiled, &clips, &mut clip_nodes, &mut commands);
    }
}

/// Stage 2 system advancing playback in `FixedPostUpdate` (handles
/// [`AnimationSchedule::FixedPostUpdate`]).
pub(crate) fn advance_time_fixed(
    time: Res<Time<Fixed>>,
    mut commands: Commands,
    clips: Res<Assets<AnimationClip>>,
    roots: Query<(&AnimationRoot, &CompiledBlendGraph)>,
    mut clip_nodes: Query<(
        &mut AnimationTime,
        &PlaybackSpeed,
        &RepeatAnimation,
        Option<&AnimationPaused>,
        Option<&AnimationFinished>,
    )>,
) {
    let fixed_dt = time.delta_secs();
    for (root, compiled) in &roots {
        if root.schedule != AnimationSchedule::FixedPostUpdate {
            continue;
        }
        advance_root_tree(fixed_dt, compiled, &clips, &mut clip_nodes, &mut commands);
    }
}

fn advance_root_tree(
    root_dt: f32,
    compiled: &CompiledBlendGraph,
    clips: &Assets<AnimationClip>,
    clip_nodes: &mut Query<(
        &mut AnimationTime,
        &PlaybackSpeed,
        &RepeatAnimation,
        Option<&AnimationPaused>,
        Option<&AnimationFinished>,
    )>,
    commands: &mut Commands,
) {
    // Top-down pass: propagates time parameters (extensible in Phase 2 for
    // TimeScale / TimeSeek / BlendSpace phase sync).
    for node in &compiled.top_down {
        let CompiledNodeKind::Clip(clip_id) = node.kind else {
            continue;
        };
        let Ok((mut anim_time, speed, repeat, paused, finished)) = clip_nodes.get_mut(node.entity)
        else {
            continue;
        };
        if paused.is_some() || finished.is_some() {
            continue;
        }
        let Some(clip) = clips.get(clip_id) else {
            continue;
        };

        let is_first_tick = anim_time.last_seek_time().is_none() && anim_time.elapsed() == 0.0;
        if is_first_tick {
            commands.trigger(AnimationStarted {
                entity: node.entity,
            });
        }

        let outcome = anim_time.advance(root_dt, speed.0, *repeat, clip.duration());
        if outcome.just_finished {
            commands.entity(node.entity).insert(AnimationFinished);
            commands.trigger(AnimationFinishedEvent {
                entity: node.entity,
            });
        } else if outcome.just_looped {
            commands.trigger(AnimationLooped {
                entity: node.entity,
                completions: anim_time.completions(),
            });
        }
    }
}

/// Stage 3 typed system that samples and mixes all tracks targeting component `C`
/// in `PostUpdate` (for [`AnimationSchedule::PostUpdate`] and [`AnimationSchedule::Manual`]).
pub(crate) fn sample_and_mix_component_post_update<C: Component<Mutability = Mutable> + Clone>(
    clips: Res<Assets<AnimationClip>>,
    roots: Query<(&AnimationRoot, &CompiledBlendGraph)>,
    nodes: Query<(
        &AnimationWeight,
        Option<&AnimationTime>,
        &ComputedAnimationMask,
        &ComputedPropertyFilter,
    )>,
    mut targets: Query<
        (
            Entity,
            Option<&AnimationTargetId>,
            Option<&AnimatedBy>,
            Option<&AnimationRoot>,
            &mut C,
            Option<&mut AnimationPose<C>>,
            Option<&RestPose<C>>,
            Option<&AnimationMaskGroups>,
        ),
        Or<(With<AnimatedBy>, With<AnimationRoot>)>,
    >,
    scratch: Local<ThreadLocal<RefCell<ComponentEvalScratch<C>>>>,
) {
    sample_and_mix_component_impl(
        |schedule| matches!(schedule, AnimationSchedule::PostUpdate | AnimationSchedule::Manual),
        &clips,
        &roots,
        &nodes,
        &mut targets,
        &scratch,
    );
}

/// Stage 3 typed system that samples and mixes all tracks targeting component `C`
/// in `FixedPostUpdate`.
pub(crate) fn sample_and_mix_component_fixed<C: Component<Mutability = Mutable> + Clone>(
    clips: Res<Assets<AnimationClip>>,
    roots: Query<(&AnimationRoot, &CompiledBlendGraph)>,
    nodes: Query<(
        &AnimationWeight,
        Option<&AnimationTime>,
        &ComputedAnimationMask,
        &ComputedPropertyFilter,
    )>,
    mut targets: Query<
        (
            Entity,
            Option<&AnimationTargetId>,
            Option<&AnimatedBy>,
            Option<&AnimationRoot>,
            &mut C,
            Option<&mut AnimationPose<C>>,
            Option<&RestPose<C>>,
            Option<&AnimationMaskGroups>,
        ),
        Or<(With<AnimatedBy>, With<AnimationRoot>)>,
    >,
    scratch: Local<ThreadLocal<RefCell<ComponentEvalScratch<C>>>>,
) {
    sample_and_mix_component_impl(
        |schedule| schedule == AnimationSchedule::FixedPostUpdate,
        &clips,
        &roots,
        &nodes,
        &mut targets,
        &scratch,
    );
}

#[expect(clippy::type_complexity, reason = "ECS parallel target query")]
fn sample_and_mix_component_impl<C: Component<Mutability = Mutable> + Clone>(
    schedule_matches: impl Fn(AnimationSchedule) -> bool + Sync,
    clips: &Assets<AnimationClip>,
    roots: &Query<(&AnimationRoot, &CompiledBlendGraph)>,
    nodes: &Query<(
        &AnimationWeight,
        Option<&AnimationTime>,
        &ComputedAnimationMask,
        &ComputedPropertyFilter,
    )>,
    targets: &mut Query<
        (
            Entity,
            Option<&AnimationTargetId>,
            Option<&AnimatedBy>,
            Option<&AnimationRoot>,
            &mut C,
            Option<&mut AnimationPose<C>>,
            Option<&RestPose<C>>,
            Option<&AnimationMaskGroups>,
        ),
        Or<(With<AnimatedBy>, With<AnimationRoot>)>,
    >,
    scratch_tls: &Local<ThreadLocal<RefCell<ComponentEvalScratch<C>>>>,
) {
    let default_groups = AnimationMaskGroups::new();

    targets.par_iter_mut().for_each(
        |(
            entity,
            opt_target_id,
            opt_animated_by,
            opt_self_root,
            mut component,
            opt_pose,
            opt_rest,
            opt_groups,
        )| {
            let (root_entity, target_id) = if let Some(animated_by) = opt_animated_by {
                (
                    animated_by.root(),
                    opt_target_id.copied().unwrap_or(AnimationTargetId::SELF),
                )
            } else if opt_self_root.is_some() {
                (
                    entity,
                    opt_target_id.copied().unwrap_or(AnimationTargetId::SELF),
                )
            } else {
                return;
            };

            let Ok((root, compiled)) = roots.get(root_entity) else {
                return;
            };
            if !schedule_matches(root.schedule) {
                return;
            }
            let Some(subgraph) = compiled.target_subgraph(target_id) else {
                return;
            };

            let target_groups = opt_groups.unwrap_or(&default_groups);
            let rest_ref = opt_rest.map(|r| &r.0);

            let mut scratch_guard = scratch_tls.get_or_default().borrow_mut();
            let scratch = &mut *scratch_guard;

            for (post_idx, &(node_entity, kind)) in subgraph.postorder.iter().enumerate() {
                match kind {
                    CompiledNodeKind::Clip(clip_id) => {
                        let Ok((weight, Some(anim_time), computed_mask, computed_filter)) =
                            nodes.get(node_entity)
                        else {
                            continue;
                        };
                        if weight.0 == 0.0 || !computed_mask.0.allows(target_groups) {
                            continue;
                        }
                        let Some(clip) = clips.get(clip_id) else {
                            continue;
                        };
                        let Some(tracks) = clip.tracks_for_target::<C>(target_id) else {
                            continue;
                        };

                        let t = anim_time.seek_time();
                        for (&prop_id, track) in tracks {
                            if !computed_filter.0.allows(prop_id) {
                                continue;
                            }
                            let eval = scratch
                                .evaluators
                                .entry(prop_id)
                                .or_insert_with(|| track.curve.create_evaluator());
                            if let Err(err) = track.curve.apply(&mut **eval, t, weight.0, node_entity) {
                                warn!("Animation curve apply failed: {err}");
                                continue;
                            }
                            scratch.mark_active(prop_id);
                        }
                    }

                    CompiledNodeKind::Blend { deterministic } => {
                        let Ok((weight, _, _, _)) = nodes.get(node_entity) else {
                            continue;
                        };
                        let children = subgraph.child_edges(post_idx);
                        for &prop_id in &scratch.current_evaluators {
                            let eval = scratch.evaluators.get_mut(&prop_id).unwrap();
                            for &child in children {
                                if let Err(err) = eval.blend(child) {
                                    warn!("Animation blend failed: {err}");
                                }
                            }
                            if let Err(err) = eval.push_blend_register(
                                weight.0,
                                node_entity,
                                deterministic,
                                rest_ref,
                            ) {
                                warn!("Animation push_blend_register failed: {err}");
                            }
                        }
                    }

                    CompiledNodeKind::Add => {
                        let Ok((weight, _, _, _)) = nodes.get(node_entity) else {
                            continue;
                        };
                        let children = subgraph.child_edges(post_idx);
                        for &prop_id in &scratch.current_evaluators {
                            let eval = scratch.evaluators.get_mut(&prop_id).unwrap();
                            for &child in children {
                                if let Err(err) = eval.add(child) {
                                    warn!("Animation additive blend failed: {err}");
                                }
                            }
                            if let Err(err) =
                                eval.push_blend_register(weight.0, node_entity, false, None)
                            {
                                warn!("Animation push_blend_register failed: {err}");
                            }
                        }
                    }

                    CompiledNodeKind::Subtract => {
                        let Ok((weight, _, _, _)) = nodes.get(node_entity) else {
                            continue;
                        };
                        let children = subgraph.child_edges(post_idx);
                        for &prop_id in &scratch.current_evaluators {
                            let eval = scratch.evaluators.get_mut(&prop_id).unwrap();
                            for &child in children {
                                if let Err(err) = eval.subtract(child) {
                                    warn!("Animation subtractive blend failed: {err}");
                                }
                            }
                            if let Err(err) =
                                eval.push_blend_register(weight.0, node_entity, false, None)
                            {
                                warn!("Animation push_blend_register failed: {err}");
                            }
                        }
                    }

                    CompiledNodeKind::PassThrough => {}
                }
            }

            if !scratch.current_evaluators.is_empty() {
                if let Some(mut pose) = opt_pose {
                    // Preserve unanimated fields by seeding from live component first.
                    pose.value = (*component).clone();
                    for prop_id in scratch.current_evaluators.drain(..) {
                        if let Some(eval) = scratch.evaluators.get_mut(&prop_id)
                            && let Err(err) = eval.commit(&mut pose.value)
                        {
                            warn!("Animation commit to AnimationPose failed: {err}");
                        }
                    }
                    pose.dirty = true;
                    scratch.current_set.clear();
                } else {
                    for prop_id in scratch.current_evaluators.drain(..) {
                        if let Some(eval) = scratch.evaluators.get_mut(&prop_id)
                            && let Err(err) = eval.commit(&mut component)
                        {
                            warn!("Animation commit failed: {err}");
                        }
                    }
                    scratch.current_set.clear();
                }
            } else {
                scratch.clear_active();
            }
        },
    );
}

/// Stage 5 system that commits dirty opt-in [`AnimationPose<C>`] buffers into `&mut C`.
///
/// Zero overhead when no entities attach [`AnimationPose<C>`].
pub(crate) fn commit_poses<C: Component<Mutability = Mutable> + Clone>(
    mut query: Query<(&mut C, &mut AnimationPose<C>)>,
) {
    for (mut component, mut pose) in &mut query {
        if pose.dirty {
            *component = pose.value.clone();
            pose.dirty = false;
        }
    }
}

/// Stage 5 unified event dispatch system (handles both root-scoped and
/// target-scoped clip events consistently for `PostUpdate` and `Manual` roots).
pub(crate) fn trigger_animation_events_post_update(
    commands: Commands,
    clips: Res<Assets<AnimationClip>>,
    roots: Query<(Entity, &AnimationRoot, &CompiledBlendGraph, &TargetBindingIndex)>,
    clip_nodes: Query<(
        &AnimationTime,
        &PlaybackSpeed,
        &RepeatAnimation,
        &AnimationWeight,
        &ComputedAnimationMask,
        Option<&AnimationPaused>,
    )>,
    target_masks: Query<&AnimationMaskGroups>,
) {
    trigger_animation_events_impl(
        |s| matches!(s, AnimationSchedule::PostUpdate | AnimationSchedule::Manual),
        commands,
        &clips,
        &roots,
        &clip_nodes,
        &target_masks,
    );
}

/// Stage 5 unified event dispatch system for `FixedPostUpdate` roots.
pub(crate) fn trigger_animation_events_fixed(
    commands: Commands,
    clips: Res<Assets<AnimationClip>>,
    roots: Query<(Entity, &AnimationRoot, &CompiledBlendGraph, &TargetBindingIndex)>,
    clip_nodes: Query<(
        &AnimationTime,
        &PlaybackSpeed,
        &RepeatAnimation,
        &AnimationWeight,
        &ComputedAnimationMask,
        Option<&AnimationPaused>,
    )>,
    target_masks: Query<&AnimationMaskGroups>,
) {
    trigger_animation_events_impl(
        |s| s == AnimationSchedule::FixedPostUpdate,
        commands,
        &clips,
        &roots,
        &clip_nodes,
        &target_masks,
    );
}

#[expect(clippy::type_complexity, reason = "ECS event dispatch query")]
fn trigger_animation_events_impl(
    schedule_matches: impl Fn(AnimationSchedule) -> bool,
    mut commands: Commands,
    clips: &Assets<AnimationClip>,
    roots: &Query<(Entity, &AnimationRoot, &CompiledBlendGraph, &TargetBindingIndex)>,
    clip_nodes: &Query<(
        &AnimationTime,
        &PlaybackSpeed,
        &RepeatAnimation,
        &AnimationWeight,
        &ComputedAnimationMask,
        Option<&AnimationPaused>,
    )>,
    target_masks: &Query<&AnimationMaskGroups>,
) {
    let default_groups = AnimationMaskGroups::new();

    for (root_entity, root, compiled, bindings) in roots {
        if !schedule_matches(root.schedule) {
            continue;
        }

        for node in &compiled.top_down {
            let CompiledNodeKind::Clip(clip_id) = node.kind else {
                continue;
            };
            let Ok((anim_time, speed, repeat, weight, computed_mask, paused)) =
                clip_nodes.get(node.entity)
            else {
                continue;
            };
            if paused.is_some() || weight.0 == 0.0 {
                continue;
            }
            let Some(clip) = clips.get(clip_id) else {
                continue;
            };

            // 1. Root-scoped events
            if let Some(events) = TriggeredEvents::from_playback(
                AnimationEventTarget::Root,
                clip,
                anim_time,
                speed.0,
                *repeat,
            ) && !events.is_empty()
            {
                for timed in events.iter() {
                    (timed.trigger)(&mut commands, root_entity, node.entity, timed.time, weight.0);
                }
            }

            // 2. Target-scoped events (bound targets, or self if unbound)
            if bindings.is_empty() {
                let groups = target_masks.get(root_entity).unwrap_or(&default_groups);
                if computed_mask.0.allows(groups)
                    && let Some(events) = TriggeredEvents::from_playback(
                        AnimationEventTarget::Node(AnimationTargetId::SELF),
                        clip,
                        anim_time,
                        speed.0,
                        *repeat,
                    )
                    && !events.is_empty()
                {
                    for timed in events.iter() {
                        (timed.trigger)(
                            &mut commands,
                            root_entity,
                            node.entity,
                            timed.time,
                            weight.0,
                        );
                    }
                }
            } else {
                for (target_id, target_entity) in bindings.iter() {
                    let groups = target_masks.get(target_entity).unwrap_or(&default_groups);
                    if !computed_mask.0.allows(groups) {
                        continue;
                    }
                    if let Some(events) = TriggeredEvents::from_playback(
                        AnimationEventTarget::Node(target_id),
                        clip,
                        anim_time,
                        speed.0,
                        *repeat,
                    ) && !events.is_empty()
                    {
                        for timed in events.iter() {
                            (timed.trigger)(
                                &mut commands,
                                target_entity,
                                node.entity,
                                timed.time,
                                weight.0,
                            );
                        }
                    }
                }
            }
        }
    }
}
