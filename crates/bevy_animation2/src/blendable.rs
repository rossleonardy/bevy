//! Algebraic blending and interpolation traits for animatable values.

use alloc::vec::Vec;
use bevy_color::{Laba, LinearRgba, Oklaba, Srgba, Xyza};
use bevy_math::{DVec2, DVec3, DVec4, Quat, Rot2, Vec2, Vec3, Vec3A, Vec4};
use bevy_reflect::Reflect;
use bevy_transform::components::Transform;

/// A continuous value type that can be interpolated, additively combined, and
/// subtractively differenced by the animation system.
///
/// Implementors should satisfy the following algebraic laws (up to floating-point
/// precision):
/// - `add(x, &identity()) == x`
/// - `scale_additive(delta, 0.0) == identity()`
/// - `scale_additive(delta, 1.0) == delta`
/// - `add(b, &subtract(a, b)) == a`
pub trait Blendable: Reflect + Sized + Clone + Send + Sync + 'static {
    /// Returns the neutral (identity) element for additive and subtractive operations.
    fn identity() -> Self;

    /// Interpolates between `a` and `b` at factor `t`.
    ///
    /// Note that `t` is not required to be clamped to `[0.0, 1.0]`.
    fn interpolate(a: &Self, b: &Self, t: f32) -> Self;

    /// Scales an additive delta by `weight`.
    fn scale_additive(delta: &Self, weight: f32) -> Self;

    /// Combines `base` with an already-scaled additive delta.
    fn add(base: &Self, scaled_delta: &Self) -> Self;

    /// Computes the delta `d` such that `add(b, &d) == a`.
    ///
    /// For non-commutative transforms/rotations, this corresponds to Godot's
    /// `Sub2` subtractive pose extraction.
    fn subtract(a: &Self, b: &Self) -> Self;
}

/// Low-level in-place blending operations supporting both fixed-size [`Blendable`]
/// values and dynamically sized buffers (such as morph target weight slices).
pub trait BlendTarget: Sized + Send + Sync + 'static {
    /// Interpolates `dst` toward `other` by factor `t` in place.
    fn interpolate_in_place(dst: &mut Self, other: &Self, t: f32);

    /// Scales an additive delta in place by `weight`.
    fn scale_additive_in_place(val: &mut Self, weight: f32);

    /// Combines an already-scaled additive delta into `dst` in place.
    fn add_in_place(dst: &mut Self, scaled_delta: &Self);

    /// Subtracts `subtrahend` from `dst` scaled by `weight` in place.
    ///
    /// At `weight == 0.0`, `dst` is unchanged; at `weight == 1.0`, `dst` becomes
    /// `subtract(dst, subtrahend)`.
    fn subtract_weighted_in_place(dst: &mut Self, subtrahend: &Self, weight: f32);
}

impl<T: Blendable> BlendTarget for T {
    #[inline]
    fn interpolate_in_place(dst: &mut Self, other: &Self, t: f32) {
        *dst = T::interpolate(dst, other, t);
    }

    #[inline]
    fn scale_additive_in_place(val: &mut Self, weight: f32) {
        *val = T::scale_additive(val, weight);
    }

    #[inline]
    fn add_in_place(dst: &mut Self, scaled_delta: &Self) {
        *dst = T::add(dst, scaled_delta);
    }

    #[inline]
    fn subtract_weighted_in_place(dst: &mut Self, subtrahend: &Self, weight: f32) {
        let full_sub = T::subtract(dst, subtrahend);
        *dst = T::interpolate(dst, &full_sub, weight);
    }
}

impl BlendTarget for Vec<f32> {
    #[inline]
    fn interpolate_in_place(dst: &mut Self, other: &Self, t: f32) {
        for (d, o) in dst.iter_mut().zip(other.iter()) {
            *d = f32::interpolate(d, o, t);
        }
    }

    #[inline]
    fn scale_additive_in_place(val: &mut Self, weight: f32) {
        for v in val.iter_mut() {
            *v *= weight;
        }
    }

    #[inline]
    fn add_in_place(dst: &mut Self, scaled_delta: &Self) {
        for (d, s) in dst.iter_mut().zip(scaled_delta.iter()) {
            *d += *s;
        }
    }

    #[inline]
    fn subtract_weighted_in_place(dst: &mut Self, subtrahend: &Self, weight: f32) {
        for (d, s) in dst.iter_mut().zip(subtrahend.iter()) {
            *d -= *s * weight;
        }
    }
}

macro_rules! impl_float_blendable {
    ($ty:ty, $scalar:ty) => {
        impl Blendable for $ty {
            #[inline]
            fn identity() -> Self {
                Default::default()
            }

            #[inline]
            fn interpolate(a: &Self, b: &Self, t: f32) -> Self {
                let t = <$scalar>::from(t);
                (*a) * (1.0 - t) + (*b) * t
            }

            #[inline]
            fn scale_additive(delta: &Self, weight: f32) -> Self {
                *delta * <$scalar>::from(weight)
            }

            #[inline]
            fn add(base: &Self, scaled_delta: &Self) -> Self {
                *base + *scaled_delta
            }

            #[inline]
            fn subtract(a: &Self, b: &Self) -> Self {
                *a - *b
            }
        }
    };
}

macro_rules! impl_color_blendable {
    ($ty:ident) => {
        impl Blendable for $ty {
            #[inline]
            fn identity() -> Self {
                Default::default()
            }

            #[inline]
            fn interpolate(a: &Self, b: &Self, t: f32) -> Self {
                *a * (1.0 - t) + *b * t
            }

            #[inline]
            fn scale_additive(delta: &Self, weight: f32) -> Self {
                *delta * weight
            }

            #[inline]
            fn add(base: &Self, scaled_delta: &Self) -> Self {
                *base + *scaled_delta
            }

            #[inline]
            fn subtract(a: &Self, b: &Self) -> Self {
                *a - *b
            }
        }
    };
}

impl_float_blendable!(f32, f32);
impl_float_blendable!(Vec2, f32);
impl_float_blendable!(Vec3, f32);
impl_float_blendable!(Vec3A, f32);
impl_float_blendable!(Vec4, f32);

impl_float_blendable!(f64, f64);
impl_float_blendable!(DVec2, f64);
impl_float_blendable!(DVec3, f64);
impl_float_blendable!(DVec4, f64);

impl_color_blendable!(LinearRgba);
impl_color_blendable!(Laba);
impl_color_blendable!(Oklaba);
impl_color_blendable!(Srgba);
impl_color_blendable!(Xyza);

impl Blendable for Quat {
    #[inline]
    fn identity() -> Self {
        Self::IDENTITY
    }

    #[inline]
    fn interpolate(a: &Self, b: &Self, t: f32) -> Self {
        a.slerp(*b, t)
    }

    #[inline]
    fn scale_additive(delta: &Self, weight: f32) -> Self {
        Self::IDENTITY.slerp(*delta, weight)
    }

    #[inline]
    fn add(base: &Self, scaled_delta: &Self) -> Self {
        *scaled_delta * *base
    }

    #[inline]
    fn subtract(a: &Self, b: &Self) -> Self {
        *a * b.inverse()
    }
}

impl Blendable for Rot2 {
    #[inline]
    fn identity() -> Self {
        Self::IDENTITY
    }

    #[inline]
    fn interpolate(a: &Self, b: &Self, t: f32) -> Self {
        a.slerp(*b, t)
    }

    #[inline]
    fn scale_additive(delta: &Self, weight: f32) -> Self {
        Self::IDENTITY.slerp(*delta, weight)
    }

    #[inline]
    fn add(base: &Self, scaled_delta: &Self) -> Self {
        *scaled_delta * *base
    }

    #[inline]
    fn subtract(a: &Self, b: &Self) -> Self {
        *a * b.inverse()
    }
}

impl Blendable for Transform {
    #[inline]
    fn identity() -> Self {
        Self::IDENTITY
    }

    #[inline]
    fn interpolate(a: &Self, b: &Self, t: f32) -> Self {
        Self {
            translation: Vec3::interpolate(&a.translation, &b.translation, t),
            rotation: Quat::interpolate(&a.rotation, &b.rotation, t),
            scale: Vec3::interpolate(&a.scale, &b.scale, t),
        }
    }

    #[inline]
    fn scale_additive(delta: &Self, weight: f32) -> Self {
        Self {
            translation: Vec3::scale_additive(&delta.translation, weight),
            rotation: Quat::scale_additive(&delta.rotation, weight),
            scale: Vec3::ONE + (delta.scale - Vec3::ONE) * weight,
        }
    }

    #[inline]
    fn add(base: &Self, scaled_delta: &Self) -> Self {
        Self {
            translation: Vec3::add(&base.translation, &scaled_delta.translation),
            rotation: Quat::add(&base.rotation, &scaled_delta.rotation),
            scale: base.scale + (scaled_delta.scale - Vec3::ONE),
        }
    }

    #[inline]
    fn subtract(a: &Self, b: &Self) -> Self {
        Self {
            translation: Vec3::subtract(&a.translation, &b.translation),
            rotation: Quat::subtract(&a.rotation, &b.rotation),
            scale: Vec3::ONE + (a.scale - b.scale),
        }
    }
}

/// Evaluates a cubic Bézier curve at `t`, given endpoints `p0`, `p3` and
/// derivatives `d0`, `d3` scaled by `duration`.
pub fn interpolate_with_cubic_bezier<T: Blendable>(
    p0: &T,
    d0: &T,
    d3: &T,
    p3: &T,
    t: f32,
    duration: f32,
) -> T {
    let p1 = T::add(p0, &T::scale_additive(d0, duration / 3.0));
    let p2 = T::add(p3, &T::scale_additive(d3, duration / -3.0));

    let p0p1 = T::interpolate(p0, &p1, t);
    let p1p2 = T::interpolate(&p1, &p2, t);
    let p2p3 = T::interpolate(&p2, p3, t);
    let p0p1p2 = T::interpolate(&p0p1, &p1p2, t);
    let p1p2p3 = T::interpolate(&p1p2, &p2p3, t);
    T::interpolate(&p0p1p2, &p1p2p3, t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::{FRAC_PI_2, PI};

    const EPSILON: f32 = 1e-5;

    #[test]
    fn test_rot2_shortest_path() {
        let a = Rot2::radians(FRAC_PI_2 - EPSILON);
        let b = Rot2::radians(EPSILON - FRAC_PI_2);
        let mid = Rot2::interpolate(&a, &b, 0.5);
        assert!(mid.as_radians().abs() < EPSILON);
    }

    #[test]
    fn test_quat_add_subtract_roundtrip() {
        let a = Quat::from_rotation_y(1.1) * Quat::from_rotation_x(0.4);
        let b = Quat::from_rotation_z(-0.7) * Quat::from_rotation_y(0.3);
        let delta = Quat::subtract(&a, &b);
        let reconstructed = Quat::add(&b, &delta);
        assert!(reconstructed.angle_between(a) < EPSILON);

        // Weighted subtraction at 0.0 keeps `a`, at 1.0 yields `delta`.
        let mut sub0 = a;
        Quat::subtract_weighted_in_place(&mut sub0, &b, 0.0);
        assert!(sub0.angle_between(a) < EPSILON);

        let mut sub1 = a;
        Quat::subtract_weighted_in_place(&mut sub1, &b, 1.0);
        assert!(sub1.angle_between(delta) < EPSILON);
    }

    #[test]
    fn test_rot2_add_subtract_roundtrip() {
        let a = Rot2::radians(3.0 * PI / 4.0);
        let b = Rot2::radians(PI / 4.0);
        let delta = Rot2::subtract(&a, &b);
        assert!((delta.as_radians() - FRAC_PI_2).abs() < EPSILON);
        let reconstructed = Rot2::add(&b, &delta);
        assert!((reconstructed.as_radians() - a.as_radians()).abs() < EPSILON);
    }

    #[test]
    fn test_transform_algebraic_laws() {
        let a = Transform {
            translation: Vec3::new(3.0, -2.0, 5.0),
            rotation: Quat::from_rotation_y(0.8),
            scale: Vec3::new(2.0, 0.5, 1.5),
        };
        let b = Transform {
            translation: Vec3::new(1.0, 4.0, -1.0),
            rotation: Quat::from_rotation_x(0.5),
            scale: Vec3::new(1.2, 1.5, 0.8),
        };

        // Identity law
        let id = Transform::identity();
        let added_id = Transform::add(&a, &id);
        assert!(added_id.translation.distance(a.translation) < EPSILON);
        assert!(added_id.rotation.angle_between(a.rotation) < EPSILON);
        assert!(added_id.scale.distance(a.scale) < EPSILON);

        // Subtract + add roundtrip
        let delta = Transform::subtract(&a, &b);
        let roundtrip = Transform::add(&b, &delta);
        assert!(roundtrip.translation.distance(a.translation) < EPSILON);
        assert!(roundtrip.rotation.angle_between(a.rotation) < EPSILON);
        assert!(roundtrip.scale.distance(a.scale) < EPSILON);

        // Zero-weighted delta is identity
        let zero_delta = Transform::scale_additive(&delta, 0.0);
        assert!(zero_delta.translation.distance(Vec3::ZERO) < EPSILON);
        assert!(zero_delta.rotation.angle_between(Quat::IDENTITY) < EPSILON);
        assert!(zero_delta.scale.distance(Vec3::ONE) < EPSILON);
    }

    #[test]
    fn test_cubic_bezier_endpoints() {
        let p0 = Vec3::new(0.0, 0.0, 0.0);
        let p3 = Vec3::new(2.0, 4.0, -1.0);
        let d0 = Vec3::new(1.0, 2.0, 0.0);
        let d3 = Vec3::new(0.5, -1.0, 1.0);

        assert!(interpolate_with_cubic_bezier(&p0, &d0, &d3, &p3, 0.0, 2.0).distance(p0) < EPSILON);
        assert!(interpolate_with_cubic_bezier(&p0, &d0, &d3, &p3, 1.0, 2.0).distance(p3) < EPSILON);
    }
}
