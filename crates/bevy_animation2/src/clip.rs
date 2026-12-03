//! Animation clips (property-keyed tracks, markers, events) and named clip libraries.

use alloc::{boxed::Box, string::String, sync::Arc, vec::Vec};
use bevy_asset::{Asset, Handle};
use bevy_ecs::{
    component::{Component, Mutable},
    entity::Entity,
    system::Commands,
};
use bevy_math::FloatOrd;
use bevy_platform::{
    collections::{HashMap, HashSet},
    hash::NoOpHash,
};
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use core::{
    any::{Any, TypeId},
    fmt::{self, Debug, Formatter},
};

use crate::{
    curve::{AnimatedProperty, ComponentAnimationCurve, PropertyId, TrackUpdateMode},
    event::{AnimationEvent, AnimationEventTarget, TimedAnimationEvent},
    playback::LoopMode,
    target::AnimationTargetId,
};

/// A single track inside an [`AnimationClip`] targeting component `C`.
pub struct ComponentTrack<C: Component<Mutability = Mutable>> {
    /// The type-erased curve evaluating this track.
    pub curve: Box<dyn ComponentAnimationCurve<C>>,
    /// How this track samples and blends onto the component.
    pub update_mode: TrackUpdateMode,
}

impl<C: Component<Mutability = Mutable>> Clone for ComponentTrack<C> {
    fn clone(&self) -> Self {
        Self {
            curve: self.curve.clone_box(),
            update_mode: self.update_mode,
        }
    }
}

impl<C: Component<Mutability = Mutable>> Debug for ComponentTrack<C> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComponentTrack")
            .field("curve", &self.curve)
            .field("update_mode", &self.update_mode)
            .finish()
    }
}

/// All tracks for a single component type `C` inside an [`AnimationClip`],
/// organized by [`AnimationTargetId`] and keyed by [`PropertyId`].
pub struct ComponentTrackBucket<C: Component<Mutability = Mutable>> {
    /// Mapping from target ID to its property-keyed tracks for component `C`.
    pub targets: HashMap<AnimationTargetId, HashMap<PropertyId, ComponentTrack<C>>, NoOpHash>,
}

impl<C: Component<Mutability = Mutable>> Default for ComponentTrackBucket<C> {
    fn default() -> Self {
        Self {
            targets: HashMap::default(),
        }
    }
}

impl<C: Component<Mutability = Mutable>> Clone for ComponentTrackBucket<C> {
    fn clone(&self) -> Self {
        Self {
            targets: self.targets.clone(),
        }
    }
}

impl<C: Component<Mutability = Mutable>> Debug for ComponentTrackBucket<C> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComponentTrackBucket")
            .field("targets", &self.targets)
            .finish()
    }
}

trait ErasedTrackBucket: Any + Debug + Send + Sync {
    fn clone_box(&self) -> Box<dyn ErasedTrackBucket>;
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn has_target(&self, target: AnimationTargetId) -> bool;
    fn collect_targets(&self, out: &mut HashSet<AnimationTargetId, NoOpHash>);
}

impl<C: Component<Mutability = Mutable>> ErasedTrackBucket for ComponentTrackBucket<C> {
    fn clone_box(&self) -> Box<dyn ErasedTrackBucket> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn has_target(&self, target: AnimationTargetId) -> bool {
        self.targets.get(&target).is_some_and(|m| !m.is_empty())
    }

    fn collect_targets(&self, out: &mut HashSet<AnimationTargetId, NoOpHash>) {
        for (&target, props) in &self.targets {
            if !props.is_empty() {
                out.insert(target);
            }
        }
    }
}

/// An animation clip asset containing component-bucketed, property-keyed tracks,
/// named timeline markers, loop metadata, and timed events.
#[derive(Asset, Reflect, Default)]
#[reflect(Clone, Default)]
pub struct AnimationClip {
    #[reflect(ignore, clone)]
    buckets: HashMap<TypeId, Box<dyn ErasedTrackBucket>>,
    #[reflect(ignore, clone)]
    events: HashMap<AnimationEventTarget, Vec<TimedAnimationEvent>>,
    markers: HashMap<String, f32>,
    loop_mode: LoopMode,
    duration: f32,
}

impl Clone for AnimationClip {
    fn clone(&self) -> Self {
        let buckets = self
            .buckets
            .iter()
            .map(|(&ty, bucket)| (ty, bucket.clone_box()))
            .collect();
        Self {
            buckets,
            events: self.events.clone(),
            markers: self.markers.clone(),
            loop_mode: self.loop_mode,
            duration: self.duration,
        }
    }
}

impl Debug for AnimationClip {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnimationClip")
            .field("duration", &self.duration)
            .field("loop_mode", &self.loop_mode)
            .field("markers", &self.markers)
            .field("bucket_count", &self.buckets.len())
            .finish()
    }
}

impl AnimationClip {
    /// Duration of the clip in seconds.
    #[inline]
    pub fn duration(&self) -> f32 {
        self.duration
    }

    /// Overrides the duration of the clip in seconds.
    #[inline]
    pub fn set_duration(&mut self, duration_sec: f32) -> &mut Self {
        self.duration = duration_sec;
        self
    }

    /// Returns the default [`LoopMode`] for this clip.
    #[inline]
    pub fn loop_mode(&self) -> LoopMode {
        self.loop_mode
    }

    /// Sets the default [`LoopMode`] for this clip.
    #[inline]
    pub fn set_loop_mode(&mut self, mode: LoopMode) -> &mut Self {
        self.loop_mode = mode;
        self
    }

    /// Adds or replaces a named timeline marker at `time` (in seconds).
    pub fn add_marker(&mut self, name: impl Into<String>, time: f32) -> &mut Self {
        self.markers.insert(name.into(), time);
        self
    }

    /// Looks up a named timeline marker timestamp.
    pub fn marker(&self, name: &str) -> Option<f32> {
        self.markers.get(name).copied()
    }

    /// Returns all named timeline markers.
    #[inline]
    pub fn markers(&self) -> &HashMap<String, f32> {
        &self.markers
    }

    /// Adds a continuous [`ComponentAnimationCurve<C>`] for `target_id`.
    ///
    /// If a curve for the same `(target_id, property_id)` already exists, it is
    /// replaced rather than silently duplicating stack entries.
    pub fn add_curve_to_target<C: Component<Mutability = Mutable>>(
        &mut self,
        target_id: AnimationTargetId,
        curve: impl ComponentAnimationCurve<C>,
    ) -> &mut Self {
        self.add_track_to_target(target_id, curve, TrackUpdateMode::Continuous)
    }

    /// Adds a curve targeting [`AnimationTargetId::SELF`] (for single-entity animations).
    pub fn add_curve<C: Component<Mutability = Mutable>>(
        &mut self,
        curve: impl ComponentAnimationCurve<C>,
    ) -> &mut Self {
        self.add_curve_to_target(AnimationTargetId::SELF, curve)
    }

    /// Adds a curve with an explicit [`TrackUpdateMode`] for `target_id`.
    pub fn add_track_to_target<C: Component<Mutability = Mutable>>(
        &mut self,
        target_id: AnimationTargetId,
        curve: impl ComponentAnimationCurve<C>,
        update_mode: TrackUpdateMode,
    ) -> &mut Self {
        let end = curve.domain().end();
        if end.is_finite() {
            self.duration = self.duration.max(end);
        }
        let prop_id = curve.property_id();
        let bucket = self.bucket_mut::<C>();
        bucket.targets.entry(target_id).or_default().insert(
            prop_id,
            ComponentTrack {
                curve: Box::new(curve),
                update_mode,
            },
        );
        self
    }

    /// Returns the typed [`ComponentTrackBucket<C>`] if this clip contains any
    /// tracks for component `C`.
    #[inline]
    pub fn tracks_for_component<C: Component<Mutability = Mutable>>(
        &self,
    ) -> Option<&ComponentTrackBucket<C>> {
        self.buckets
            .get(&TypeId::of::<C>())
            .and_then(|b| b.as_any().downcast_ref::<ComponentTrackBucket<C>>())
    }

    /// Returns the property-keyed tracks for `(C, target_id)`.
    #[inline]
    pub fn tracks_for_target<C: Component<Mutability = Mutable>>(
        &self,
        target_id: AnimationTargetId,
    ) -> Option<&HashMap<PropertyId, ComponentTrack<C>>> {
        self.tracks_for_component::<C>()?.targets.get(&target_id)
    }

    /// Samples a [`Blendable`](crate::blendable::Blendable) property at `time` in $O(1)$.
    pub fn sample_clamped<P: AnimatedProperty>(
        &self,
        property: P,
        target_id: AnimationTargetId,
        time: f32,
    ) -> Option<P::Value> {
        let track = self
            .tracks_for_target::<P::Component>(target_id)?
            .get(&property.property_id())?;
        track.curve.sample_any(time).downcast::<P::Value>().ok().map(|b| *b)
    }

    /// Samples morph target weights for `target_id` at `time`, if present.
    #[cfg(feature = "bevy_mesh")]
    pub fn sample_morph_weights(
        &self,
        target_id: AnimationTargetId,
        time: f32,
    ) -> Option<Vec<f32>> {
        let track = self
            .tracks_for_target::<bevy_mesh::morph::MorphWeights>(target_id)?
            .get(&crate::morph::morph_weights_property_id())?;
        track
            .curve
            .sample_any(time)
            .downcast::<crate::morph::WeightsCurveSample>()
            .ok()
            .map(|b| b.0)
    }

    /// Adds a typed event triggered as [`AnimationEvent<E>`] on the
    /// [`AnimationRoot`](crate::graph::AnimationRoot) entity when `time` is reached.
    pub fn add_event<E: Clone + Send + Sync + 'static>(&mut self, time: f32, event: E) -> &mut Self {
        self.add_event_fn(time, move |commands, entity, clip_node, time, weight| {
            commands.trigger(AnimationEvent {
                entity,
                clip_node,
                time,
                weight,
                event: event.clone(),
            });
        })
    }

    /// Adds a typed event triggered as [`AnimationEvent<E>`] on the entity
    /// matching `target_id` when `time` is reached.
    pub fn add_event_to_target<E: Clone + Send + Sync + 'static>(
        &mut self,
        target_id: AnimationTargetId,
        time: f32,
        event: E,
    ) -> &mut Self {
        self.add_event_fn_to_target(
            target_id,
            time,
            move |commands, entity, clip_node, time, weight| {
                commands.trigger(AnimationEvent {
                    entity,
                    clip_node,
                    time,
                    weight,
                    event: event.clone(),
                });
            },
        )
    }

    /// Adds a callback triggered on the [`AnimationRoot`](crate::graph::AnimationRoot)
    /// entity when `time` is reached.
    pub fn add_event_fn(
        &mut self,
        time: f32,
        func: impl Fn(&mut Commands, Entity, Entity, f32, f32) + Send + Sync + 'static,
    ) -> &mut Self {
        self.add_event_internal(AnimationEventTarget::Root, time, func);
        self
    }

    /// Adds a callback triggered on the target entity matching `target_id` when
    /// `time` is reached.
    pub fn add_event_fn_to_target(
        &mut self,
        target_id: AnimationTargetId,
        time: f32,
        func: impl Fn(&mut Commands, Entity, Entity, f32, f32) + Send + Sync + 'static,
    ) -> &mut Self {
        self.add_event_internal(AnimationEventTarget::Node(target_id), time, func);
        self
    }

    fn add_event_internal(
        &mut self,
        target: AnimationEventTarget,
        time: f32,
        func: impl Fn(&mut Commands, Entity, Entity, f32, f32) + Send + Sync + 'static,
    ) {
        self.duration = self.duration.max(time);
        let triggers = self.events.entry(target).or_default();
        let index = match triggers.binary_search_by_key(&FloatOrd(time), |e| FloatOrd(e.time)) {
            Ok(i) | Err(i) => i,
        };
        triggers.insert(
            index,
            TimedAnimationEvent {
                time,
                trigger: Arc::new(func),
            },
        );
    }

    /// Returns the sorted events for `target`, if any.
    pub(crate) fn events_for(&self, target: &AnimationEventTarget) -> Option<&[TimedAnimationEvent]> {
        self.events.get(target).map(Vec::as_slice)
    }

    /// Returns `true` if this clip has any curves or targeted events for `target_id`.
    pub fn is_relevant_to_target(&self, target_id: AnimationTargetId) -> bool {
        self.buckets.values().any(|b| b.has_target(target_id))
            || self
                .events
                .get(&AnimationEventTarget::Node(target_id))
                .is_some_and(|e| !e.is_empty())
    }

    /// Collects all [`AnimationTargetId`]s referenced by curves or targeted events
    /// in this clip.
    pub fn collect_targets(&self, out: &mut HashSet<AnimationTargetId, NoOpHash>) {
        for bucket in self.buckets.values() {
            bucket.collect_targets(out);
        }
        for target in self.events.keys() {
            if let AnimationEventTarget::Node(id) = *target {
                out.insert(id);
            }
        }
    }

    fn bucket_mut<C: Component<Mutability = Mutable>>(&mut self) -> &mut ComponentTrackBucket<C> {
        let entry = self
            .buckets
            .entry(TypeId::of::<C>())
            .or_insert_with(|| Box::new(ComponentTrackBucket::<C>::default()));
        entry
            .as_any_mut()
            .downcast_mut::<ComponentTrackBucket<C>>()
            .unwrap()
    }
}

/// A named collection of [`AnimationClip`] handles (mirroring Godot's `AnimationLibrary`).
///
/// Allows blend trees and state machines to reference clips by logical name
/// (e.g. `"locomotion/run"`) and swap libraries across characters without
/// rebuilding graph topology.
#[derive(Asset, Reflect, Clone, Debug, Default)]
#[reflect(Clone, Default)]
pub struct AnimationLibrary {
    clips: HashMap<String, Handle<AnimationClip>>,
}

impl AnimationLibrary {
    /// Creates an empty [`AnimationLibrary`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a clip under `name`.
    pub fn insert(&mut self, name: impl Into<String>, clip: Handle<AnimationClip>) -> &mut Self {
        self.clips.insert(name.into(), clip);
        self
    }

    /// Removes a clip by `name`, returning its handle if present.
    pub fn remove(&mut self, name: &str) -> Option<Handle<AnimationClip>> {
        self.clips.remove(name)
    }

    /// Looks up a clip handle by `name`.
    pub fn get(&self, name: &str) -> Option<&Handle<AnimationClip>> {
        self.clips.get(name)
    }

    /// Iterates over all `(name, handle)` entries.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Handle<AnimationClip>)> {
        self.clips.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Returns the number of clips stored in this library.
    #[inline]
    pub fn len(&self) -> usize {
        self.clips.len()
    }

    /// Returns `true` if the library contains no clips.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.clips.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        animated_field,
        curve::{BlendableCurve, BlendableKeyframeCurve},
    };
    use bevy_ecs::name::Name;
    use bevy_math::Vec3;
    use bevy_transform::components::Transform;

    #[test]
    fn test_clip_sample_clamped_and_overwrite_dedup() {
        let mut clip = AnimationClip::default();
        let target = AnimationTargetId::from_name(&Name::new("Target 1"));
        let other = AnimationTargetId::from_name(&Name::new("Target 2"));

        clip.add_curve_to_target(
            target,
            BlendableCurve::new(
                animated_field!(Transform::translation),
                BlendableKeyframeCurve::new([
                    (0.0, Vec3::new(0.0, 0.0, 1.0)),
                    (1.0, Vec3::new(1.0, 0.0, 0.0)),
                ])
                .unwrap(),
            ),
        );

        assert_eq!(clip.duration(), 1.0);
        assert_eq!(
            clip.sample_clamped(animated_field!(Transform::translation), target, 1.0),
            Some(Vec3::new(1.0, 0.0, 0.0))
        );
        assert_eq!(
            clip.sample_clamped(animated_field!(Transform::scale), target, 1.0),
            None
        );
        assert_eq!(
            clip.sample_clamped(animated_field!(Transform::translation), other, 1.0),
            None
        );

        // Replacing the same property overwrites cleanly instead of duplicating.
        clip.add_curve_to_target(
            target,
            BlendableCurve::new(
                animated_field!(Transform::translation),
                BlendableKeyframeCurve::new([
                    (0.0, Vec3::ZERO),
                    (2.0, Vec3::splat(5.0)),
                ])
                .unwrap(),
            ),
        );
        assert_eq!(clip.tracks_for_target::<Transform>(target).unwrap().len(), 1);
        assert_eq!(
            clip.sample_clamped(animated_field!(Transform::translation), target, 2.0),
            Some(Vec3::splat(5.0))
        );
    }
}
