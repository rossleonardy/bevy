#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(
    html_logo_url = "https://bevy.org/assets/icon.png",
    html_favicon_url = "https://bevy.org/assets/icon.png"
)]

//! ECS-native animation crate for Bevy (`bevy_animation2`).
//!
//! Represents animation blend trees, playback state, masks, and transitions as
//! first-class ECS entities, relationships, components, and [`EntityEvent`](bevy_ecs::event::EntityEvent)s.

extern crate alloc;

pub mod blendable;
pub mod clip;
pub mod curve;
pub mod evaluation;
pub mod event;
pub mod graph;
pub mod mask;
#[cfg(feature = "bevy_mesh")]
pub mod morph;
pub mod playback;
pub mod target;
pub mod transition;

mod util;

use bevy_app::{
    AnimationSystems as AppAnimationSystems, App, FixedPostUpdate, HierarchyPropagatePlugin,
    Plugin, PostUpdate,
};
use bevy_asset::{AssetApp, AssetEventSystems};
use bevy_ecs::{
    component::{Component, Mutable},
    schedule::{IntoScheduleConfigs, SystemSet},
};
use bevy_transform::{components::Transform, TransformSystems};

use crate::{
    clip::{AnimationClip, AnimationLibrary},
    mask::AnimationMaskGroups,
};

/// Ordered stages within the animation evaluation pipeline.
///
/// Runs inside [`bevy_app::AnimationSystems`] before [`TransformSystems::Propagate`]
/// in `PostUpdate` (and in `FixedPostUpdate` for fixed-timestep animation roots).
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub enum AnimationStage {
    /// Rebuilds dirty [`CompiledBlendGraph`](graph::CompiledBlendGraph) /
    /// [`TargetBindingIndex`](target::TargetBindingIndex) caches and propagates masks.
    CompileGraphs,
    /// Evaluates graph control nodes (transitions / fade-outs, and future state
    /// machines, blend spaces, one-shots, queues).
    GraphControl,
    /// Top-down pass advancing clip playback time and emitting lifecycle events.
    AdvanceTime,
    /// Bottom-up typed per-component sampling and blending.
    SampleAndMix,
    /// Insertion point for post-animation pose modifiers (root motion, retargeting,
    /// IK, look-at, spring bones) before transform propagation.
    PostProcessPose,
    /// Commits opt-in [`AnimationPose`](target::AnimationPose) buffers, expires
    /// finished transitions, and fires timeline events.
    CommitAndEvents,
}

/// Extension trait for registering custom animatable components with [`App`].
pub trait AnimationAppExt {
    /// Registers typed parallel animation evaluation systems for component `C`.
    ///
    /// [`Transform`] (and [`MorphWeights`](bevy_mesh::morph::MorphWeights) when
    /// the `bevy_mesh` feature is enabled) are registered automatically by
    /// [`AnimationPlugin`].
    fn register_animated_component<C: Component<Mutability = Mutable> + Clone>(
        &mut self,
    ) -> &mut Self;
}

impl AnimationAppExt for App {
    fn register_animated_component<C: Component<Mutability = Mutable> + Clone>(
        &mut self,
    ) -> &mut Self {
        self.add_systems(
            PostUpdate,
            (
                evaluation::sample_and_mix_component_post_update::<C>
                    .in_set(AnimationStage::SampleAndMix),
                evaluation::commit_poses::<C>.in_set(AnimationStage::CommitAndEvents),
            ),
        )
        .add_systems(
            FixedPostUpdate,
            (
                evaluation::sample_and_mix_component_fixed::<C>
                    .in_set(AnimationStage::SampleAndMix),
                evaluation::commit_poses::<C>.in_set(AnimationStage::CommitAndEvents),
            ),
        )
    }
}

/// Adds ECS-native animation support to a Bevy [`App`].
#[derive(Default)]
pub struct AnimationPlugin;

impl Plugin for AnimationPlugin {
    fn build(&self, app: &mut App) {
        app.init_asset::<AnimationClip>()
            .init_asset::<AnimationLibrary>()
            .register_asset_reflect::<AnimationClip>()
            .register_asset_reflect::<AnimationLibrary>()
            .add_plugins(HierarchyPropagatePlugin::<AnimationMaskGroups>::new(
                PostUpdate,
            ))
            .add_observer(transition::on_play_transition)
            .configure_sets(
                PostUpdate,
                (
                    AnimationStage::CompileGraphs.after(AssetEventSystems),
                    AnimationStage::GraphControl,
                    AnimationStage::AdvanceTime,
                    AnimationStage::SampleAndMix,
                    AnimationStage::PostProcessPose,
                    AnimationStage::CommitAndEvents,
                )
                    .chain()
                    .in_set(AppAnimationSystems)
                    .before(TransformSystems::Propagate),
            )
            .configure_sets(
                FixedPostUpdate,
                (
                    AnimationStage::CompileGraphs,
                    AnimationStage::GraphControl,
                    AnimationStage::AdvanceTime,
                    AnimationStage::SampleAndMix,
                    AnimationStage::PostProcessPose,
                    AnimationStage::CommitAndEvents,
                )
                    .chain()
                    .in_set(AppAnimationSystems),
            )
            .add_systems(
                PostUpdate,
                (
                    (
                        graph::update_target_binding_indices,
                        graph::compile_blend_graphs_post_update,
                        graph::propagate_node_masks,
                    )
                        .chain()
                        .in_set(AnimationStage::CompileGraphs),
                    transition::advance_transitions.in_set(AnimationStage::GraphControl),
                    evaluation::advance_time_post_update.in_set(AnimationStage::AdvanceTime),
                    (
                        evaluation::trigger_animation_events_post_update,
                        transition::expire_completed_transitions,
                    )
                        .chain()
                        .in_set(AnimationStage::CommitAndEvents),
                ),
            )
            .add_systems(
                FixedPostUpdate,
                (
                    (
                        graph::update_target_binding_indices,
                        graph::compile_blend_graphs_fixed,
                        graph::propagate_node_masks,
                    )
                        .chain()
                        .in_set(AnimationStage::CompileGraphs),
                    evaluation::advance_time_fixed.in_set(AnimationStage::AdvanceTime),
                    evaluation::trigger_animation_events_fixed
                        .in_set(AnimationStage::CommitAndEvents),
                ),
            )
            .register_animated_component::<Transform>();

        #[cfg(feature = "bevy_mesh")]
        app.register_animated_component::<bevy_mesh::morph::MorphWeights>();
    }
}

/// Commonly used types and traits from `bevy_animation2`.
pub mod prelude {
    #[doc(hidden)]
    pub use crate::{
        animated_field,
        blendable::{interpolate_with_cubic_bezier, BlendTarget, Blendable},
        clip::{AnimationClip, AnimationLibrary},
        curve::{
            AnimatedField, AnimatedProperty, AnimationEvaluationError, BlendableCurve,
            BlendableKeyframeCurve, ComponentAnimationCurve, CubicKeyframeCurve,
            CubicRotationCurve, DiscreteBlendMode, DiscreteCurve, DiscreteProperty, PropertyId,
            SteppedKeyframeCurve, TrackUpdateMode, WideCubicKeyframeCurve, WideKeyframeCurveError,
            WideLinearKeyframeCurve, WideSteppedKeyframeCurve,
        },
        event::{AnimationEvent, AnimationFinishedEvent, AnimationLooped, AnimationStarted},
        graph::{
            AdditiveBlendNode, AnimationAdvance, AnimationClipNode, AnimationRoot,
            AnimationSchedule, AnimationWeight, BlendChildOf, BlendChildren, BlendNode,
            CompiledBlendGraph, SubtractiveBlendNode,
        },
        mask::{
            AnimationMask, AnimationMaskGroups, ComputedAnimationMask, ComputedPropertyFilter,
            MaskBitSet, MaskGroup, PropertyFilter,
        },
        playback::{
            AnimationFinished, AnimationPaused, AnimationTime, LoopMode, PlaybackSpeed,
            RepeatAnimation, SeekMode,
        },
        target::{
            AnimatedBy, AnimatedTargets, AnimationPose, AnimationTargetId, RestPose,
            TargetBindingIndex,
        },
        transition::{FadeOut, PlayTransition, TransitionState},
        AnimationAppExt, AnimationPlugin, AnimationStage,
    };

    #[cfg(feature = "bevy_mesh")]
    #[doc(hidden)]
    pub use crate::morph::{WeightsCurve, WeightsCurveSample};
}
