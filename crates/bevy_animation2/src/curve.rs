//! Animation properties, curves, stack-based evaluators, and keyframe curve implementations.

use alloc::{boxed::Box, vec::Vec};
use bevy_curve::{
    cores::{ChunkedUnevenCore, ChunkedUnevenCoreError, InterpolationDatum, UnevenCore, UnevenCoreError},
    iterable::IterableCurve,
    Curve, Interval,
};
use bevy_ecs::{
    component::{Component, Mutable},
    entity::Entity,
};
use bevy_math::{vec4, FloatOrd, Quat, Vec4, VectorSpace};
use bevy_reflect::{prelude::ReflectDefault, Reflect, Reflectable};
use core::{
    any::{Any, TypeId},
    fmt::{self, Debug, Formatter},
    marker::PhantomData,
};
use either::Either;
use thiserror::Error;

use crate::blendable::{BlendTarget, Blendable};

/// Errors that can occur while evaluating an animation curve.
#[derive(Clone, Debug, Error)]
pub enum AnimationEvaluationError {
    /// The component was present, but the targeted sub-property was not available
    /// (for example, an `Option` field was `None`).
    #[error("animated property {0:?} is not present on the target component")]
    PropertyNotPresent(TypeId),

    /// An internal invariant of a [`ComponentCurveEvaluator`] was violated.
    #[error("inconsistent curve evaluator implementation for {0:?}")]
    InconsistentEvaluatorImplementation(TypeId),
}

/// Identifies a specific animatable property on a component `C`.
///
/// Curves targeting the same [`PropertyId`] on the same target entity share a
/// single [`ComponentCurveEvaluator`] during graph blending.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PropertyId {
    /// A field (or nested field) on a component identified by compile-time byte
    /// offset and field [`TypeId`].
    ComponentField {
        /// The [`TypeId`] of the owning component `C`.
        component: TypeId,
        /// The byte offset of the field within `C` (`core::mem::offset_of!`).
        offset: usize,
        /// The [`TypeId`] of the field value type (disambiguates offset 0).
        field_type: TypeId,
    },
    /// A custom [`AnimatedProperty`] or [`ComponentAnimationCurve`] property.
    Custom {
        /// The [`TypeId`] of the owning component `C`.
        component: TypeId,
        /// The [`TypeId`] of the custom property/evaluator key.
        property: TypeId,
    },
}

/// How discrete (non-interpolatable) values resolve when multiple animations
/// blend the same property.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
#[reflect(Clone, Default)]
pub enum DiscreteBlendMode {
    /// The active input with the highest blend weight wins.
    #[default]
    Dominant,
    /// The first active input with a non-zero weight wins (recessive overwrite).
    Recessive,
}

/// Controls how a track samples and blends values onto a target component.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
#[reflect(Clone, Default)]
pub enum TrackUpdateMode {
    /// Continuously samples and interpolates values (default).
    #[default]
    Continuous,
    /// Discrete value selection without continuous interpolation.
    Discrete(DiscreteBlendMode),
    /// Captures the target's live component value when the clip starts and
    /// interpolates from it (future Phase 2 capture integration).
    Capture,
}

/// Additional bounds required on a [`Curve<T>`] to be stored in an animation clip.
pub trait AnimationCompatibleCurve<T>: Curve<T> + Debug + Clone + Reflectable {}

impl<T, C> AnimationCompatibleCurve<T> for C where C: Curve<T> + Debug + Clone + Reflectable {}

/// Exposes a [`Blendable`] property on a mutable ECS [`Component`] so it can be
/// animated and blended.
pub trait AnimatedProperty: Send + Sync + 'static {
    /// The ECS component containing this property.
    type Component: Component<Mutability = Mutable>;
    /// The [`Blendable`] value type of this property.
    type Value: Blendable;

    /// Returns a shared reference to the property (used e.g. to read [`RestPose`](crate::target::RestPose)).
    fn get<'a>(
        &self,
        component: &'a Self::Component,
    ) -> Result<&'a Self::Value, AnimationEvaluationError>;

    /// Returns a mutable reference to the property for writing the blended result.
    fn get_mut<'a>(
        &self,
        component: &'a mut Self::Component,
    ) -> Result<&'a mut Self::Value, AnimationEvaluationError>;

    /// Returns the stable [`PropertyId`] for this property.
    fn property_id(&self) -> PropertyId;
}

/// Exposes a discrete (non-[`Blendable`]) property on a mutable ECS [`Component`].
pub trait DiscreteProperty: Send + Sync + 'static {
    /// The ECS component containing this property.
    type Component: Component<Mutability = Mutable>;
    /// The discrete value type of this property.
    type Value: Clone + Send + Sync + 'static;

    /// Returns a mutable reference to the property.
    fn get_mut<'a>(
        &self,
        component: &'a mut Self::Component,
    ) -> Result<&'a mut Self::Value, AnimationEvaluationError>;

    /// Returns the stable [`PropertyId`] for this property.
    fn property_id(&self) -> PropertyId;
}

/// A compile-time verified field accessor on a [`Component`], typically created
/// via [`animated_field!`].
///
/// Unlike legacy reflection-based field accessors, [`AnimatedField`] uses
/// `core::mem::offset_of!`, requires no `Reflect`/`Typed` bound on `C`, never
/// panics at runtime, and supports nested fields (e.g. `Transform::translation.x`).
pub struct AnimatedField<C, V> {
    get_fn: fn(&C) -> &V,
    get_mut_fn: fn(&mut C) -> &mut V,
    property_id: PropertyId,
    _marker: PhantomData<fn(&mut C) -> &mut V>,
}

impl<C, V> Clone for AnimatedField<C, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C, V> Copy for AnimatedField<C, V> {}

impl<C: 'static, V: 'static> AnimatedField<C, V> {
    /// Creates an [`AnimatedField`] from a compile-time byte offset and field
    /// accessors. Prefer using [`animated_field!`] rather than calling this directly.
    #[inline]
    pub fn new_at_offset(
        offset: usize,
        get_fn: fn(&C) -> &V,
        get_mut_fn: fn(&mut C) -> &mut V,
    ) -> Self {
        Self {
            get_fn,
            get_mut_fn,
            property_id: PropertyId::ComponentField {
                component: TypeId::of::<C>(),
                offset,
                field_type: TypeId::of::<V>(),
            },
            _marker: PhantomData,
        }
    }

    /// Returns the [`PropertyId`] of this field.
    #[inline]
    pub fn property_id(&self) -> PropertyId {
        self.property_id
    }

    /// Reads the field from `component`.
    #[inline]
    pub fn get<'a>(&self, component: &'a C) -> &'a V {
        (self.get_fn)(component)
    }

    /// Mutably accesses the field on `component`.
    #[inline]
    pub fn get_mut<'a>(&self, component: &'a mut C) -> &'a mut V {
        (self.get_mut_fn)(component)
    }
}

impl<C, V> AnimatedProperty for AnimatedField<C, V>
where
    C: Component<Mutability = Mutable>,
    V: Blendable,
{
    type Component = C;
    type Value = V;

    #[inline]
    fn get<'a>(&self, component: &'a C) -> Result<&'a V, AnimationEvaluationError> {
        Ok((self.get_fn)(component))
    }

    #[inline]
    fn get_mut<'a>(&self, component: &'a mut C) -> Result<&'a mut V, AnimationEvaluationError> {
        Ok((self.get_mut_fn)(component))
    }

    #[inline]
    fn property_id(&self) -> PropertyId {
        self.property_id
    }
}

impl<C, V> DiscreteProperty for AnimatedField<C, V>
where
    C: Component<Mutability = Mutable>,
    V: Clone + Send + Sync + 'static,
{
    type Component = C;
    type Value = V;

    #[inline]
    fn get_mut<'a>(&self, component: &'a mut C) -> Result<&'a mut V, AnimationEvaluationError> {
        Ok((self.get_mut_fn)(component))
    }

    #[inline]
    fn property_id(&self) -> PropertyId {
        self.property_id
    }
}

/// Constructs a compile-time checked [`AnimatedField`] for a component field or
/// nested field path.
///
/// Supports named structs, tuple structs, and nested fields:
/// ```
/// # use bevy_animation2::animated_field;
/// # use bevy_transform::components::Transform;
/// let translation = animated_field!(Transform::translation);
/// let translation_x = animated_field!(Transform::translation.x);
/// ```
#[macro_export]
macro_rules! animated_field {
    ($component:ident :: $($field:tt).+) => {
        $crate::curve::AnimatedField::new_at_offset(
            ::core::mem::offset_of!($component, $($field).+),
            |component: &$component| &component.$($field).+,
            |component: &mut $component| &mut component.$($field).+,
        )
    };
}

/// Type-erased animation curve targeting a specific ECS component `C`.
pub trait ComponentAnimationCurve<C: Component<Mutability = Mutable>>:
    Debug + Send + Sync + 'static
{
    /// Returns a boxed clone of this curve.
    fn clone_box(&self) -> Box<dyn ComponentAnimationCurve<C>>;

    /// The time domain over which this curve is defined.
    fn domain(&self) -> Interval;

    /// Returns the [`PropertyId`] identifying which evaluator this curve shares.
    fn property_id(&self) -> PropertyId;

    /// Creates a new [`ComponentCurveEvaluator<C>`] matching [`Self::property_id`].
    fn create_evaluator(&self) -> Box<dyn ComponentCurveEvaluator<C>>;

    /// Samples the curve at time `t` and pushes the sampled value onto `evaluator`'s stack.
    fn apply(
        &self,
        evaluator: &mut dyn ComponentCurveEvaluator<C>,
        t: f32,
        weight: f32,
        node: Entity,
    ) -> Result<(), AnimationEvaluationError>;

    /// Samples the curve at time `t` and returns the type-erased sampled value.
    fn sample_any(&self, t: f32) -> Box<dyn Any>;
}

/// Stack + blend-register evaluator for a single property on component `C`.
pub trait ComponentCurveEvaluator<C: Component<Mutability = Mutable>>: Any + Send + Sync {
    /// Blends the top stack item belonging to `child_node` into the blend register.
    fn blend(&mut self, child_node: Entity) -> Result<(), AnimationEvaluationError>;

    /// Additively combines the top stack item belonging to `child_node` into the blend register.
    fn add(&mut self, child_node: Entity) -> Result<(), AnimationEvaluationError>;

    /// Subtractively combines the top stack item belonging to `child_node` into the blend register.
    fn subtract(&mut self, child_node: Entity) -> Result<(), AnimationEvaluationError>;

    /// Pushes the blend register back onto the stack under `node` with `weight`.
    ///
    /// If `deterministic` is `true`, `rest` is `Some`, and the accumulated blend
    /// register weight is `< 1.0`, the residual weight `1.0 - total_weight` is
    /// blended toward `rest`.
    fn push_blend_register(
        &mut self,
        weight: f32,
        node: Entity,
        deterministic: bool,
        rest: Option<&C>,
    ) -> Result<(), AnimationEvaluationError>;

    /// Pops the final value from the stack and writes it into `component`.
    fn commit(&mut self, component: &mut C) -> Result<(), AnimationEvaluationError>;

    /// Clears all stack and register state.
    fn reset(&mut self);
}

/// Reusable stack + blend-register evaluator for any [`BlendTarget`].
///
/// Shared by both [`BlendableCurveEvaluator`] (fixed-size [`Blendable`] values)
/// and morph weight evaluators (`Vec<f32>`).
pub struct BlendEvaluator<T: BlendTarget> {
    stack: Vec<(T, f32, Entity)>,
    blend_register: Option<(T, f32)>,
}

impl<T: BlendTarget> Default for BlendEvaluator<T> {
    fn default() -> Self {
        Self {
            stack: Vec::new(),
            blend_register: None,
        }
    }
}

impl<T: BlendTarget> BlendEvaluator<T> {
    /// Pushes a sampled value onto the evaluation stack.
    #[inline]
    pub fn push(&mut self, value: T, weight: f32, node: Entity) {
        self.stack.push((value, weight, node));
    }

    /// Blends the top stack item for `child_node` into the blend register.
    pub fn blend(&mut self, child_node: Entity) {
        let Some(&(_, _, top_node)) = self.stack.last() else {
            return;
        };
        if top_node != child_node {
            return;
        }
        let (value, weight, _) = self.stack.pop().unwrap();
        match &mut self.blend_register {
            None => {
                self.blend_register = Some((value, weight));
            }
            Some((current_val, current_weight)) => {
                *current_weight += weight;
                if *current_weight != 0.0 {
                    T::interpolate_in_place(current_val, &value, weight / *current_weight);
                }
            }
        }
    }

    /// Additively combines the top stack item for `child_node` into the blend register.
    pub fn add(&mut self, child_node: Entity) {
        let Some(&(_, _, top_node)) = self.stack.last() else {
            return;
        };
        if top_node != child_node {
            return;
        }
        let (mut value, weight, _) = self.stack.pop().unwrap();
        T::scale_additive_in_place(&mut value, weight);
        match &mut self.blend_register {
            None => {
                self.blend_register = Some((value, weight));
            }
            Some((current_val, current_weight)) => {
                *current_weight += weight;
                T::add_in_place(current_val, &value);
            }
        }
    }

    /// Subtractively combines the top stack item for `child_node` into the blend register.
    ///
    /// The first child establishes the base value; each subsequent child is
    /// subtracted from it weighted by that child's weight.
    pub fn subtract(&mut self, child_node: Entity) {
        let Some(&(_, _, top_node)) = self.stack.last() else {
            return;
        };
        if top_node != child_node {
            return;
        }
        let (value, weight, _) = self.stack.pop().unwrap();
        match &mut self.blend_register {
            None => {
                self.blend_register = Some((value, weight));
            }
            Some((current_val, current_weight)) => {
                *current_weight += weight;
                T::subtract_weighted_in_place(current_val, &value, weight);
            }
        }
    }

    /// Pushes the blend register onto the stack under `node` with `weight`.
    ///
    /// When `deterministic_rest` is `Some(rest)` and the accumulated register
    /// weight is `< 1.0`, blends the residual `1.0 - total_weight` toward `rest`.
    pub fn push_blend_register(
        &mut self,
        weight: f32,
        node: Entity,
        deterministic_rest: Option<&T>,
    ) {
        if let Some((mut value, total_weight)) = self.blend_register.take() {
            if let Some(rest) = deterministic_rest
                && total_weight < 1.0
            {
                let residual = (1.0 - total_weight).clamp(0.0, 1.0);
                T::interpolate_in_place(&mut value, rest, residual);
            }
            self.stack.push((value, weight, node));
        }
    }

    /// Pops the top value from the stack and clears any remaining state.
    pub fn pop_final(&mut self) -> Option<T> {
        let result = self.stack.pop().map(|(v, _, _)| v);
        self.reset();
        result
    }

    /// Clears all stack and register entries.
    pub fn reset(&mut self) {
        self.stack.clear();
        self.blend_register = None;
    }
}

/// Adapts a [`Curve`] and an [`AnimatedProperty`] into a [`ComponentAnimationCurve`].
pub struct BlendableCurve<P, K> {
    /// The property accessor on component `P::Component`.
    pub property: P,
    /// The underlying curve producing `P::Value` samples.
    pub curve: K,
}

impl<P, K> BlendableCurve<P, K>
where
    P: AnimatedProperty,
    K: AnimationCompatibleCurve<P::Value>,
{
    /// Creates a new [`BlendableCurve`].
    pub fn new(property: P, curve: K) -> Self {
        Self { property, curve }
    }
}

impl<P: Clone, K: Clone> Clone for BlendableCurve<P, K> {
    fn clone(&self) -> Self {
        Self {
            property: self.property.clone(),
            curve: self.curve.clone(),
        }
    }
}

impl<P, K: Debug> Debug for BlendableCurve<P, K> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlendableCurve")
            .field("curve", &self.curve)
            .finish()
    }
}

/// Evaluator backing [`BlendableCurve`], keyed only by `(C, V)` so any two
/// [`AnimatedProperty`] implementations targeting the same [`PropertyId`] share
/// a single evaluator instance during blending.
pub struct BlendableCurveEvaluator<C: Component<Mutability = Mutable>, V: Blendable> {
    evaluator: BlendEvaluator<V>,
    property: Box<dyn AnimatedProperty<Component = C, Value = V>>,
}

impl<P, K> ComponentAnimationCurve<P::Component> for BlendableCurve<P, K>
where
    P: AnimatedProperty + Clone,
    K: AnimationCompatibleCurve<P::Value>,
{
    fn clone_box(&self) -> Box<dyn ComponentAnimationCurve<P::Component>> {
        Box::new(self.clone())
    }

    fn domain(&self) -> Interval {
        self.curve.domain()
    }

    fn property_id(&self) -> PropertyId {
        self.property.property_id()
    }

    fn create_evaluator(&self) -> Box<dyn ComponentCurveEvaluator<P::Component>> {
        Box::new(BlendableCurveEvaluator::<P::Component, P::Value> {
            evaluator: BlendEvaluator::default(),
            property: Box::new(self.property.clone()),
        })
    }

    fn apply(
        &self,
        evaluator: &mut dyn ComponentCurveEvaluator<P::Component>,
        t: f32,
        weight: f32,
        node: Entity,
    ) -> Result<(), AnimationEvaluationError> {
        let evaluator = (evaluator as &mut dyn Any)
            .downcast_mut::<BlendableCurveEvaluator<P::Component, P::Value>>()
            .ok_or_else(|| {
                AnimationEvaluationError::InconsistentEvaluatorImplementation(TypeId::of::<
                    BlendableCurveEvaluator<P::Component, P::Value>,
                >())
            })?;
        let value = self.curve.sample_clamped(t);
        evaluator.evaluator.push(value, weight, node);
        Ok(())
    }

    fn sample_any(&self, t: f32) -> Box<dyn Any> {
        Box::new(self.curve.sample_clamped(t))
    }
}

impl<C: Component<Mutability = Mutable>, V: Blendable> ComponentCurveEvaluator<C>
    for BlendableCurveEvaluator<C, V>
{
    fn blend(&mut self, child_node: Entity) -> Result<(), AnimationEvaluationError> {
        self.evaluator.blend(child_node);
        Ok(())
    }

    fn add(&mut self, child_node: Entity) -> Result<(), AnimationEvaluationError> {
        self.evaluator.add(child_node);
        Ok(())
    }

    fn subtract(&mut self, child_node: Entity) -> Result<(), AnimationEvaluationError> {
        self.evaluator.subtract(child_node);
        Ok(())
    }

    fn push_blend_register(
        &mut self,
        weight: f32,
        node: Entity,
        deterministic: bool,
        rest: Option<&C>,
    ) -> Result<(), AnimationEvaluationError> {
        let rest_val = if deterministic {
            rest.and_then(|c| self.property.get(c).ok())
        } else {
            None
        };
        self.evaluator.push_blend_register(weight, node, rest_val);
        Ok(())
    }

    fn commit(&mut self, component: &mut C) -> Result<(), AnimationEvaluationError> {
        if let Some(value) = self.evaluator.pop_final() {
            let prop = self.property.get_mut(component)?;
            *prop = value;
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.evaluator.reset();
    }
}

/// Adapts a [`Curve`] and a [`DiscreteProperty`] into a [`ComponentAnimationCurve`]
/// for non-interpolatable values (such as `bool`, enums, handles, or sprite indices).
pub struct DiscreteCurve<P, K> {
    /// The discrete property accessor on component `P::Component`.
    pub property: P,
    /// The underlying curve producing `P::Value` samples.
    pub curve: K,
    /// How multiple active animations resolve conflicts.
    pub mode: DiscreteBlendMode,
}

impl<P, K> DiscreteCurve<P, K>
where
    P: DiscreteProperty,
    K: AnimationCompatibleCurve<P::Value>,
{
    /// Creates a new [`DiscreteCurve`] with [`DiscreteBlendMode::Dominant`].
    pub fn new(property: P, curve: K) -> Self {
        Self {
            property,
            curve,
            mode: DiscreteBlendMode::Dominant,
        }
    }

    /// Sets the [`DiscreteBlendMode`].
    pub fn with_mode(mut self, mode: DiscreteBlendMode) -> Self {
        self.mode = mode;
        self
    }
}

impl<P: Clone, K: Clone> Clone for DiscreteCurve<P, K> {
    fn clone(&self) -> Self {
        Self {
            property: self.property.clone(),
            curve: self.curve.clone(),
            mode: self.mode,
        }
    }
}

impl<P, K: Debug> Debug for DiscreteCurve<P, K> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscreteCurve")
            .field("curve", &self.curve)
            .field("mode", &self.mode)
            .finish()
    }
}

/// Evaluator backing [`DiscreteCurve`].
pub struct DiscreteCurveEvaluator<C: Component<Mutability = Mutable>, V: Clone + Send + Sync + 'static>
{
    stack: Vec<(V, f32, Entity)>,
    blend_register: Option<(V, f32)>,
    property: Box<dyn DiscreteProperty<Component = C, Value = V>>,
    mode: DiscreteBlendMode,
}

impl<P, K> ComponentAnimationCurve<P::Component> for DiscreteCurve<P, K>
where
    P: DiscreteProperty + Clone,
    K: AnimationCompatibleCurve<P::Value>,
{
    fn clone_box(&self) -> Box<dyn ComponentAnimationCurve<P::Component>> {
        Box::new(self.clone())
    }

    fn domain(&self) -> Interval {
        self.curve.domain()
    }

    fn property_id(&self) -> PropertyId {
        self.property.property_id()
    }

    fn create_evaluator(&self) -> Box<dyn ComponentCurveEvaluator<P::Component>> {
        Box::new(DiscreteCurveEvaluator::<P::Component, P::Value> {
            stack: Vec::new(),
            blend_register: None,
            property: Box::new(self.property.clone()),
            mode: self.mode,
        })
    }

    fn apply(
        &self,
        evaluator: &mut dyn ComponentCurveEvaluator<P::Component>,
        t: f32,
        weight: f32,
        node: Entity,
    ) -> Result<(), AnimationEvaluationError> {
        let evaluator = (evaluator as &mut dyn Any)
            .downcast_mut::<DiscreteCurveEvaluator<P::Component, P::Value>>()
            .ok_or_else(|| {
                AnimationEvaluationError::InconsistentEvaluatorImplementation(TypeId::of::<
                    DiscreteCurveEvaluator<P::Component, P::Value>,
                >())
            })?;
        evaluator
            .stack
            .push((self.curve.sample_clamped(t), weight, node));
        Ok(())
    }

    fn sample_any(&self, t: f32) -> Box<dyn Any> {
        Box::new(self.curve.sample_clamped(t))
    }
}

impl<C: Component<Mutability = Mutable>, V: Clone + Send + Sync + 'static>
    DiscreteCurveEvaluator<C, V>
{
    fn combine(&mut self, child_node: Entity) {
        let Some(&(_, _, top_node)) = self.stack.last() else {
            return;
        };
        if top_node != child_node {
            return;
        }
        let (value, weight, _) = self.stack.pop().unwrap();
        match &mut self.blend_register {
            None => self.blend_register = Some((value, weight)),
            Some((current_val, current_weight)) => match self.mode {
                DiscreteBlendMode::Dominant => {
                    if FloatOrd(weight) > FloatOrd(*current_weight) {
                        *current_val = value;
                        *current_weight = weight;
                    }
                }
                DiscreteBlendMode::Recessive => {
                    // Keep the first non-zero value.
                    if *current_weight == 0.0 && weight > 0.0 {
                        *current_val = value;
                        *current_weight = weight;
                    }
                }
            },
        }
    }
}

impl<C: Component<Mutability = Mutable>, V: Clone + Send + Sync + 'static>
    ComponentCurveEvaluator<C> for DiscreteCurveEvaluator<C, V>
{
    fn blend(&mut self, child_node: Entity) -> Result<(), AnimationEvaluationError> {
        self.combine(child_node);
        Ok(())
    }

    fn add(&mut self, child_node: Entity) -> Result<(), AnimationEvaluationError> {
        self.combine(child_node);
        Ok(())
    }

    fn subtract(&mut self, child_node: Entity) -> Result<(), AnimationEvaluationError> {
        self.combine(child_node);
        Ok(())
    }

    fn push_blend_register(
        &mut self,
        weight: f32,
        node: Entity,
        _deterministic: bool,
        _rest: Option<&C>,
    ) -> Result<(), AnimationEvaluationError> {
        if let Some((value, _)) = self.blend_register.take() {
            self.stack.push((value, weight, node));
        }
        Ok(())
    }

    fn commit(&mut self, component: &mut C) -> Result<(), AnimationEvaluationError> {
        if let Some((value, _, _)) = self.stack.pop() {
            let prop = self.property.get_mut(component)?;
            *prop = value;
        }
        self.reset();
        Ok(())
    }

    fn reset(&mut self) {
        self.stack.clear();
        self.blend_register = None;
    }
}

// ============================================================================
// General Keyframe Curves (formerly split across animation_curves & gltf_curves)
// ============================================================================

/// A keyframe-defined curve interpolated using [`Blendable::interpolate`].
#[derive(Debug, Clone, Reflect)]
pub struct BlendableKeyframeCurve<T> {
    core: UnevenCore<T>,
}

impl<T: Blendable> Curve<T> for BlendableKeyframeCurve<T> {
    #[inline]
    fn domain(&self) -> Interval {
        self.core.domain()
    }

    #[inline]
    fn sample_clamped(&self, t: f32) -> T {
        self.core.sample_with(t, <T as Blendable>::interpolate)
    }

    #[inline]
    fn sample_unchecked(&self, t: f32) -> T {
        self.sample_clamped(t)
    }
}

impl<T: Blendable> BlendableKeyframeCurve<T> {
    /// Creates a new [`BlendableKeyframeCurve`] from at least two `(time, value)` keyframes.
    pub fn new(keyframes: impl IntoIterator<Item = (f32, T)>) -> Result<Self, UnevenCoreError> {
        Ok(Self {
            core: UnevenCore::new(keyframes)?,
        })
    }
}

/// A keyframe-defined curve that steps to the next keyframe at `t >= 1.0`.
#[derive(Debug, Clone, Reflect)]
pub struct SteppedKeyframeCurve<T> {
    core: UnevenCore<T>,
}

impl<T: Clone> Curve<T> for SteppedKeyframeCurve<T> {
    #[inline]
    fn domain(&self) -> Interval {
        self.core.domain()
    }

    #[inline]
    fn sample_clamped(&self, t: f32) -> T {
        self.core.sample_with(t, |x, y, s| {
            crate::util::step_unclamped(x, y, s).clone()
        })
    }

    #[inline]
    fn sample_unchecked(&self, t: f32) -> T {
        self.sample_clamped(t)
    }
}

impl<T> SteppedKeyframeCurve<T> {
    /// Creates a new [`SteppedKeyframeCurve`].
    #[inline]
    pub fn new(timed_samples: impl IntoIterator<Item = (f32, T)>) -> Result<Self, UnevenCoreError> {
        Ok(Self {
            core: UnevenCore::new(timed_samples)?,
        })
    }
}

/// A keyframe-defined cubic Hermite spline curve backed by a contiguous buffer.
///
/// Each keyframe consists of 3 values `[in_tangent, value, out_tangent]`.
#[derive(Debug, Clone, Reflect)]
pub struct CubicKeyframeCurve<T> {
    core: ChunkedUnevenCore<T>,
}

impl<V: VectorSpace<Scalar = f32>> Curve<V> for CubicKeyframeCurve<V> {
    #[inline]
    fn domain(&self) -> Interval {
        self.core.domain()
    }

    #[inline]
    fn sample_clamped(&self, t: f32) -> V {
        match self.core.sample_interp_timed(t) {
            InterpolationDatum::Exact((_, v))
            | InterpolationDatum::LeftTail((_, v))
            | InterpolationDatum::RightTail((_, v)) => v[1],
            InterpolationDatum::Between((t0, u), (t1, v), s) => {
                cubic_spline_interpolation(u[1], u[2], v[0], v[1], s, t1 - t0)
            }
        }
    }

    #[inline]
    fn sample_unchecked(&self, t: f32) -> V {
        self.sample_clamped(t)
    }
}

impl<T> CubicKeyframeCurve<T> {
    /// Creates a new [`CubicKeyframeCurve`] from `times` and `values` (length `3 * times.len()`).
    #[inline]
    pub fn new(
        times: impl IntoIterator<Item = f32>,
        values: impl IntoIterator<Item = T>,
    ) -> Result<Self, ChunkedUnevenCoreError> {
        Ok(Self {
            core: ChunkedUnevenCore::new(times, values, 3)?,
        })
    }
}

/// A keyframe-defined cubic Hermite spline curve outputting normalized [`Quat`]s.
#[derive(Debug, Clone, Reflect)]
#[reflect(Clone)]
pub struct CubicRotationCurve {
    core: ChunkedUnevenCore<Vec4>,
}

impl Curve<Quat> for CubicRotationCurve {
    #[inline]
    fn domain(&self) -> Interval {
        self.core.domain()
    }

    #[inline]
    fn sample_clamped(&self, t: f32) -> Quat {
        let vec = match self.core.sample_interp_timed(t) {
            InterpolationDatum::Exact((_, v))
            | InterpolationDatum::LeftTail((_, v))
            | InterpolationDatum::RightTail((_, v)) => v[1],
            InterpolationDatum::Between((t0, u), (t1, v), s) => {
                cubic_spline_interpolation(u[1], u[2], v[0], v[1], s, t1 - t0)
            }
        };
        Quat::from_vec4(vec.normalize())
    }

    #[inline]
    fn sample_unchecked(&self, t: f32) -> Quat {
        self.sample_clamped(t)
    }
}

impl CubicRotationCurve {
    /// Creates a new [`CubicRotationCurve`] from `times` and `Vec4` `[in, value, out]` triples.
    pub fn new(
        times: impl IntoIterator<Item = f32>,
        values: impl IntoIterator<Item = Vec4>,
    ) -> Result<Self, ChunkedUnevenCoreError> {
        Ok(Self {
            core: ChunkedUnevenCore::new(times, values, 3)?,
        })
    }
}

/// An error indicating that a multisampling (wide) keyframe curve could not be constructed.
#[derive(Debug, Error)]
#[error("unable to construct a wide keyframe curve using this data")]
pub enum WideKeyframeCurveError {
    /// The number of values was not divisible by the required keyframe stride.
    #[error("number of values ({values_given}) is not divisible by {divisor}")]
    LengthMismatch {
        /// The number of values provided.
        values_given: usize,
        /// The divisor that `values_given` had to be a multiple of.
        divisor: usize,
    },
    /// An error returned by the underlying [`ChunkedUnevenCore`].
    #[error(transparent)]
    CoreError(#[from] ChunkedUnevenCoreError),
}

/// A multisampling keyframe curve using linear interpolation over many channels at once.
#[derive(Debug, Clone, Reflect)]
pub struct WideLinearKeyframeCurve<T> {
    core: ChunkedUnevenCore<T>,
}

impl<T: VectorSpace<Scalar = f32>> IterableCurve<T> for WideLinearKeyframeCurve<T> {
    #[inline]
    fn domain(&self) -> Interval {
        self.core.domain()
    }

    #[inline]
    fn sample_iter_clamped(&self, t: f32) -> impl Iterator<Item = T> {
        match self.core.sample_interp(t) {
            InterpolationDatum::Exact(v)
            | InterpolationDatum::LeftTail(v)
            | InterpolationDatum::RightTail(v) => Either::Left(v.iter().copied()),
            InterpolationDatum::Between(u, v, s) => {
                Either::Right(u.iter().zip(v.iter()).map(move |(x, y)| x.lerp(*y, s)))
            }
        }
    }

    #[inline]
    fn sample_iter_unchecked(&self, t: f32) -> impl Iterator<Item = T> {
        self.sample_iter_clamped(t)
    }
}

impl<T> WideLinearKeyframeCurve<T> {
    /// Creates a new [`WideLinearKeyframeCurve`].
    #[inline]
    pub fn new(
        times: impl IntoIterator<Item = f32>,
        values: impl IntoIterator<Item = T>,
    ) -> Result<Self, WideKeyframeCurveError> {
        Ok(Self {
            core: ChunkedUnevenCore::new_width_inferred(times, values)?,
        })
    }
}

/// A multisampling keyframe curve using stepped interpolation over many channels at once.
#[derive(Debug, Clone, Reflect)]
pub struct WideSteppedKeyframeCurve<T> {
    core: ChunkedUnevenCore<T>,
}

impl<T: Clone> IterableCurve<T> for WideSteppedKeyframeCurve<T> {
    #[inline]
    fn domain(&self) -> Interval {
        self.core.domain()
    }

    #[inline]
    fn sample_iter_clamped(&self, t: f32) -> impl Iterator<Item = T> {
        match self.core.sample_interp(t) {
            InterpolationDatum::Exact(v)
            | InterpolationDatum::LeftTail(v)
            | InterpolationDatum::RightTail(v) => Either::Left(v.iter().cloned()),
            InterpolationDatum::Between(u, v, s) => Either::Right(
                u.iter()
                    .zip(v.iter())
                    .map(move |(x, y)| crate::util::step_unclamped(x, y, s).clone()),
            ),
        }
    }

    #[inline]
    fn sample_iter_unchecked(&self, t: f32) -> impl Iterator<Item = T> {
        self.sample_iter_clamped(t)
    }
}

impl<T> WideSteppedKeyframeCurve<T> {
    /// Creates a new [`WideSteppedKeyframeCurve`].
    #[inline]
    pub fn new(
        times: impl IntoIterator<Item = f32>,
        values: impl IntoIterator<Item = T>,
    ) -> Result<Self, WideKeyframeCurveError> {
        Ok(Self {
            core: ChunkedUnevenCore::new_width_inferred(times, values)?,
        })
    }
}

/// A multisampling keyframe curve using cubic Hermite interpolation over many channels at once.
#[derive(Debug, Clone, Reflect)]
pub struct WideCubicKeyframeCurve<T> {
    core: ChunkedUnevenCore<T>,
}

impl<T: VectorSpace<Scalar = f32>> IterableCurve<T> for WideCubicKeyframeCurve<T> {
    #[inline]
    fn domain(&self) -> Interval {
        self.core.domain()
    }

    fn sample_iter_clamped(&self, t: f32) -> impl Iterator<Item = T> {
        match self.core.sample_interp_timed(t) {
            InterpolationDatum::Exact((_, v))
            | InterpolationDatum::LeftTail((_, v))
            | InterpolationDatum::RightTail((_, v)) => {
                let width = self.core.width() / 3;
                Either::Left(v[width..(width * 2)].iter().copied())
            }
            InterpolationDatum::Between((t0, u), (t1, v), s) => Either::Right(
                cubic_spline_interpolate_slices(self.core.width() / 3, u, v, s, t1 - t0),
            ),
        }
    }

    #[inline]
    fn sample_iter_unchecked(&self, t: f32) -> impl Iterator<Item = T> {
        self.sample_iter_clamped(t)
    }
}

impl<T> WideCubicKeyframeCurve<T> {
    /// Creates a new [`WideCubicKeyframeCurve`].
    #[inline]
    pub fn new(
        times: impl IntoIterator<Item = f32>,
        values: impl IntoIterator<Item = T>,
    ) -> Result<Self, WideKeyframeCurveError> {
        let times: Vec<f32> = times.into_iter().collect();
        let values: Vec<T> = values.into_iter().collect();
        let divisor = times.len() * 3;
        if !values.len().is_multiple_of(divisor) {
            return Err(WideKeyframeCurveError::LengthMismatch {
                values_given: values.len(),
                divisor,
            });
        }
        Ok(Self {
            core: ChunkedUnevenCore::new_width_inferred(times, values)?,
        })
    }
}

#[inline]
fn cubic_spline_interpolation<T: VectorSpace<Scalar = f32>>(
    value_start: T,
    tangent_out_start: T,
    tangent_in_end: T,
    value_end: T,
    lerp: f32,
    step_duration: f32,
) -> T {
    let coeffs = (vec4(2.0, 1.0, -2.0, 1.0) * lerp + vec4(-3.0, -2.0, 3.0, -1.0)) * lerp;
    value_start * (coeffs.x * lerp + 1.0)
        + tangent_out_start * step_duration * lerp * (coeffs.y + 1.0)
        + value_end * lerp * coeffs.z
        + tangent_in_end * step_duration * lerp * coeffs.w
}

fn cubic_spline_interpolate_slices<'a, T: VectorSpace<Scalar = f32>>(
    width: usize,
    first: &'a [T],
    second: &'a [T],
    s: f32,
    step_between: f32,
) -> impl Iterator<Item = T> + 'a {
    (0..width).map(move |idx| {
        cubic_spline_interpolation(
            first[idx + width],
            first[idx + (width * 2)],
            second[idx],
            second[idx + width],
            s,
            step_between,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use bevy_math::Vec3;
    use bevy_transform::components::Transform;

    #[test]
    fn test_animated_field_offset_disambiguation() {
        let full = animated_field!(Transform::translation);
        let nested_x = animated_field!(Transform::translation.x);
        let nested_y = animated_field!(Transform::translation.y);

        assert_ne!(full.property_id(), nested_x.property_id());
        assert_ne!(nested_x.property_id(), nested_y.property_id());

        let mut t = Transform::from_xyz(1.0, 2.0, 3.0);
        *nested_x.get_mut(&mut t) = 42.0;
        assert_eq!(t.translation, Vec3::new(42.0, 2.0, 3.0));
    }

    #[test]
    fn test_animated_field_tuple_struct_no_reflect_needed() {
        #[derive(Component)]
        struct PlainTuple(f32, Vec3);

        let f0 = animated_field!(PlainTuple::0);
        let f1 = animated_field!(PlainTuple::1);
        assert_ne!(f0.property_id(), f1.property_id());

        let mut c = PlainTuple(1.0, Vec3::ZERO);
        *f0.get_mut(&mut c) = 5.0;
        assert_eq!(c.0, 5.0);
    }

    #[test]
    fn test_wide_cubic_keyframe_curve() {
        fn hermite(p0: f32, m0: f32, m1: f32, p1: f32, s: f32, dt: f32) -> f32 {
            let s2 = s * s;
            let s3 = s2 * s;
            (2.0 * s3 - 3.0 * s2 + 1.0) * p0
                + (s3 - 2.0 * s2 + s) * dt * m0
                + (-2.0 * s3 + 3.0 * s2) * p1
                + (s3 - s2) * dt * m1
        }

        let times = [0.0, 2.0];
        let mut values = Vec::new();
        values.extend_from_slice(&[0.2, -0.4]);
        values.extend_from_slice(&[0.0, 1.0]);
        values.extend_from_slice(&[0.5, -0.25]);
        values.extend_from_slice(&[-0.3, 0.6]);
        values.extend_from_slice(&[2.0, -1.0]);
        values.extend_from_slice(&[0.1, 0.4]);

        let curve = WideCubicKeyframeCurve::new(times, values).unwrap();
        let sampled: Vec<f32> = curve.sample_iter_clamped(0.75).collect();
        let expected = [
            hermite(0.0, 0.5, -0.3, 2.0, 0.375, 2.0),
            hermite(1.0, -0.25, 0.6, -1.0, 0.375, 2.0),
        ];
        assert!((sampled[0] - expected[0]).abs() <= 1e-5);
        assert!((sampled[1] - expected[1]).abs() <= 1e-5);

        assert_eq!(
            curve.sample_iter_clamped(-1.0).collect::<Vec<_>>(),
            vec![0.0, 1.0]
        );
        assert_eq!(
            curve.sample_iter_clamped(5.0).collect::<Vec<_>>(),
            vec![2.0, -1.0]
        );
    }
}
