//! Morph target weight animation support (enabled with the `bevy_mesh` feature).

use alloc::{boxed::Box, vec::Vec};
use bevy_curve::{iterable::IterableCurve, Interval};
use bevy_ecs::entity::Entity;
use bevy_mesh::morph::MorphWeights;
use bevy_reflect::{FromReflect, Reflect, Reflectable};
use core::{
    any::{Any, TypeId},
    fmt::Debug,
};

use crate::curve::{
    AnimationEvaluationError, BlendEvaluator, ComponentAnimationCurve, ComponentCurveEvaluator,
    PropertyId,
};

/// Adapts an [`IterableCurve<f32>`] into a [`ComponentAnimationCurve<MorphWeights>`]
/// animating morph target weights.
#[derive(Debug, Clone, Reflect, FromReflect)]
#[reflect(from_reflect = false)]
pub struct WeightsCurve<C>(pub C);

/// Sampled output returned when calling [`AnimationClip::sample_morph_weights`](crate::clip::AnimationClip::sample_morph_weights)
/// or [`ComponentAnimationCurve::sample_any`] on a [`WeightsCurve`].
#[derive(Debug, Clone, PartialEq, Reflect)]
pub struct WeightsCurveSample(pub Vec<f32>);

/// Evaluator for [`WeightsCurve`] reusing the unified [`BlendEvaluator<Vec<f32>>`].
#[derive(Default)]
pub struct WeightsCurveEvaluator {
    evaluator: BlendEvaluator<Vec<f32>>,
}

/// Returns the canonical [`PropertyId`] used by [`WeightsCurve`] on [`MorphWeights`].
#[inline]
pub fn morph_weights_property_id() -> PropertyId {
    PropertyId::Custom {
        component: TypeId::of::<MorphWeights>(),
        property: TypeId::of::<WeightsCurveEvaluator>(),
    }
}

impl<C> ComponentAnimationCurve<MorphWeights> for WeightsCurve<C>
where
    C: IterableCurve<f32> + Debug + Clone + Reflectable,
{
    fn clone_box(&self) -> Box<dyn ComponentAnimationCurve<MorphWeights>> {
        Box::new(self.clone())
    }

    fn domain(&self) -> Interval {
        self.0.domain()
    }

    fn property_id(&self) -> PropertyId {
        morph_weights_property_id()
    }

    fn create_evaluator(&self) -> Box<dyn ComponentCurveEvaluator<MorphWeights>> {
        Box::new(WeightsCurveEvaluator::default())
    }

    fn apply(
        &self,
        evaluator: &mut dyn ComponentCurveEvaluator<MorphWeights>,
        t: f32,
        weight: f32,
        node: Entity,
    ) -> Result<(), AnimationEvaluationError> {
        let evaluator = (evaluator as &mut dyn Any)
            .downcast_mut::<WeightsCurveEvaluator>()
            .ok_or_else(|| {
                AnimationEvaluationError::InconsistentEvaluatorImplementation(TypeId::of::<
                    WeightsCurveEvaluator,
                >())
            })?;
        let sampled: Vec<f32> = self.0.sample_iter_clamped(t).collect();
        evaluator.evaluator.push(sampled, weight, node);
        Ok(())
    }

    fn sample_any(&self, t: f32) -> Box<dyn Any> {
        Box::new(WeightsCurveSample(
            self.0.sample_iter_clamped(t).collect(),
        ))
    }
}

impl ComponentCurveEvaluator<MorphWeights> for WeightsCurveEvaluator {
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
        rest: Option<&MorphWeights>,
    ) -> Result<(), AnimationEvaluationError> {
        let rest_vec = if deterministic {
            rest.map(|r| r.weights().to_vec())
        } else {
            None
        };
        self.evaluator
            .push_blend_register(weight, node, rest_vec.as_ref());
        Ok(())
    }

    fn commit(&mut self, component: &mut MorphWeights) -> Result<(), AnimationEvaluationError> {
        if let Some(values) = self.evaluator.pop_final() {
            for (dst, src) in component.weights_mut().iter_mut().zip(values.iter()) {
                *dst = *src;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.evaluator.reset();
    }
}
