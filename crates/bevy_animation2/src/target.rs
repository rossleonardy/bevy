//! Animation target identification, entity relationships, rest poses, and opt-in pose buffers.

use alloc::vec::Vec;
use bevy_ecs::{
    component::Component,
    entity::Entity,
    name::Name,
    reflect::{ReflectComponent, ReflectFromWorld},
    template::FromTemplate,
    world::{FromWorld, World},
};
use bevy_platform::{collections::HashMap, hash::NoOpHash};
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use core::{
    hash::{Hash, Hasher},
    iter,
    ops::{Deref, DerefMut},
};
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use uuid::Uuid;

/// The [UUID namespace] of animation targets (e.g. bones).
///
/// Kept identical to `bevy_animation::ANIMATION_TARGET_NAMESPACE` so target IDs
/// derived from glTF hierarchies and saved assets are byte-for-byte compatible.
///
/// [UUID namespace]: https://en.wikipedia.org/wiki/Universally_unique_identifier#Versions_3_and_5_(namespace_name-based)
pub static ANIMATION_TARGET_NAMESPACE: Uuid = Uuid::from_u128(0x3179f519d9274ff2b5966fd077023911);

/// Identifies which tracks in an [`AnimationClip`](crate::clip::AnimationClip)
/// apply to an entity.
///
/// Typically paired with [`AnimatedBy`] on skeleton/hierarchy entities. For
/// single-entity animations without a separate target hierarchy, curves added
/// with [`AnimationTargetId::SELF`] automatically animate the root entity itself.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Reflect, Debug, Serialize, Deserialize, Component,
)]
#[reflect(Component, Clone)]
pub struct AnimationTargetId(pub Uuid);

impl AnimationTargetId {
    /// Sentinel target ID that targets the [`AnimationRoot`](crate::graph::AnimationRoot)
    /// entity itself when no separate [`AnimatedTargets`] are bound.
    pub const SELF: Self = Self(ANIMATION_TARGET_NAMESPACE);

    /// Creates a new [`AnimationTargetId`] by hashing a list of [`Name`]s.
    ///
    /// Typically, this is the path from the animation root to the animated target
    /// (e.g. bone).
    pub fn from_names<'a>(names: impl Iterator<Item = &'a Name>) -> Self {
        Self::from_iter(names.map(Name::as_str))
    }

    /// Creates a new [`AnimationTargetId`] by hashing a single [`Name`].
    pub fn from_name(name: &Name) -> Self {
        Self::from_names(iter::once(name))
    }
}

impl Hash for AnimationTargetId {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let (hi, lo) = self.0.as_u64_pair();
        state.write_u64(hi ^ lo);
    }
}

impl<T: AsRef<str>> FromIterator<T> for AnimationTargetId {
    /// Creates a new [`AnimationTargetId`] by hashing a sequence of path segments
    /// using BLAKE3 with fixed-width 64-bit little-endian lengths (platform-independent)
    /// formatted as a `UUIDv5`.
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut blake3 = blake3::Hasher::new();
        blake3.update(ANIMATION_TARGET_NAMESPACE.as_bytes());
        for segment in iter {
            let segment = segment.as_ref();
            blake3.update(&(segment.len() as u64).to_le_bytes());
            blake3.update(segment.as_bytes());
        }
        let hash: [u8; 16] = blake3.finalize().as_bytes()[0..16].try_into().unwrap();
        Self(*uuid::Builder::from_sha1_bytes(hash).as_uuid())
    }
}

impl From<&Name> for AnimationTargetId {
    fn from(name: &Name) -> Self {
        Self::from_name(name)
    }
}

/// ECS [`Relationship`](bevy_ecs::relationship::Relationship) linking an animated
/// target entity to its [`AnimationRoot`](crate::graph::AnimationRoot) entity.
///
/// Paired with [`AnimatedTargets`] on the animation root. Removing or despawning
/// either end automatically keeps the relationship consistent.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Component, Reflect, FromTemplate)]
#[reflect(Component, PartialEq, Debug, FromWorld, Clone)]
#[relationship(relationship_target = AnimatedTargets)]
pub struct AnimatedBy(#[entities] pub Entity);

impl AnimatedBy {
    /// Returns the [`AnimationRoot`](crate::graph::AnimationRoot) entity driving this target.
    #[inline]
    pub fn root(&self) -> Entity {
        self.0
    }
}

impl FromWorld for AnimatedBy {
    #[inline(always)]
    fn from_world(_world: &mut World) -> Self {
        Self(Entity::PLACEHOLDER)
    }
}

/// ECS [`RelationshipTarget`](bevy_ecs::relationship::RelationshipTarget) listing
/// all entities animated by this [`AnimationRoot`](crate::graph::AnimationRoot).
#[derive(Component, Default, Debug, PartialEq, Eq, Reflect)]
#[reflect(Component, FromWorld, Default)]
#[relationship_target(relationship = AnimatedBy)]
pub struct AnimatedTargets(Vec<Entity>);

impl AnimatedTargets {
    /// Returns the slice of target entities bound to this animation root.
    #[inline]
    pub fn as_slice(&self) -> &[Entity] {
        &self.0
    }
}

impl Deref for AnimatedTargets {
    type Target = [Entity];

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Cached lookup table maintained on an [`AnimationRoot`](crate::graph::AnimationRoot)
/// mapping each [`AnimationTargetId`] to the bound target entities.
#[derive(Component, Default, Debug, Clone)]
pub struct TargetBindingIndex {
    /// Mapping from target ID to one or more bound target entities.
    pub(crate) targets: HashMap<AnimationTargetId, SmallVec<[Entity; 1]>, NoOpHash>,
}

impl TargetBindingIndex {
    /// Clears all cached bindings while retaining allocated capacity.
    pub fn clear(&mut self) {
        self.targets.clear();
    }

    /// Returns the bound target entities for `target_id`, if any.
    #[inline]
    pub fn get(&self, target_id: AnimationTargetId) -> Option<&[Entity]> {
        self.targets.get(&target_id).map(SmallVec::as_slice)
    }

    /// Iterates over all `(AnimationTargetId, Entity)` pairs bound to this root.
    pub fn iter(&self) -> impl Iterator<Item = (AnimationTargetId, Entity)> + '_ {
        self.targets
            .iter()
            .flat_map(|(&id, entities)| entities.iter().map(move |&e| (id, e)))
    }

    /// Returns `true` if no target bindings are present.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }
}

/// Optional rest/bind-pose baseline value for component `C` on an animated target.
///
/// Used by deterministic [`BlendNode`](crate::graph::BlendNode)s (to blend residual
/// weight `< 1.0` back toward the rest pose), `Capture` tracks, and future skeleton
/// retargeting.
#[derive(Component, Clone, Debug, PartialEq, Reflect)]
#[reflect(Component, Clone)]
pub struct RestPose<C: Component + Clone>(pub C);

impl<C: Component + Clone> Deref for RestPose<C> {
    type Target = C;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<C: Component + Clone> DerefMut for RestPose<C> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Opt-in staged animation pose buffer for component `C` on a target entity.
///
/// By default, the animation mixer writes blended values directly into `&mut C`
/// (zero extra memory or copy overhead). Attach [`AnimationPose<C>`] to a target
/// entity when a post-processing modifier or custom system needs to inspect or
/// modify the blended animation output separately from the live component `C`
/// before it is committed in [`AnimationSystems::CommitAndEvents`](crate::AnimationSystems::CommitAndEvents).
#[derive(Component, Clone, Debug, Reflect)]
#[reflect(Component, Clone)]
pub struct AnimationPose<C: Component + Clone> {
    /// The staged blended component value.
    pub value: C,
    /// Whether the animation system wrote to [`Self::value`] this tick.
    pub(crate) dirty: bool,
}

impl<C: Component + Clone> AnimationPose<C> {
    /// Creates a new opt-in pose buffer initialized with `value`.
    pub fn new(value: C) -> Self {
        Self {
            value,
            dirty: false,
        }
    }

    /// Returns `true` if the pose buffer was updated during the current tick and
    /// will be committed to `C`.
    #[inline]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Marks the pose buffer dirty so it will be committed to `C` this tick.
    #[inline]
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }
}

impl<C: Component + Clone + Default> Default for AnimationPose<C> {
    fn default() -> Self {
        Self::new(C::default())
    }
}

impl<C: Component + Clone> Deref for AnimationPose<C> {
    type Target = C;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl<C: Component + Clone> DerefMut for AnimationPose<C> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.dirty = true;
        &mut self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn test_animation_target_id_uniqueness_and_equivalence() {
        let paths = &[
            vec![],
            vec![""],
            vec!["", ""],
            vec!["a"],
            vec!["a", "a"],
            vec!["a", "b"],
            vec!["b", "a"],
            vec!["aa"],
            vec!["ab"],
            vec!["ba"],
            vec!["abc"],
            vec!["a", "b", "c"],
            vec!["ab", "c"],
            vec!["a", "bc"],
        ];

        for (li, lp) in paths.iter().enumerate() {
            for rp in paths.iter().skip(li + 1) {
                assert_ne!(
                    AnimationTargetId::from_iter(lp.iter()),
                    AnimationTargetId::from_iter(rp.iter())
                );
            }
        }

        for str_path in paths {
            let name_path: Vec<Name> = str_path.iter().map(|&s| Name::from(s)).collect();
            assert_eq!(
                AnimationTargetId::from_iter(str_path),
                AnimationTargetId::from_names(name_path.iter())
            );
        }
    }

    #[test]
    fn test_animation_target_id_matches_bevy_animation_vectors() {
        let cases: &[(&[&str], &str)] = &[
            (&[], "77da024c-dd93-5d43-8f9a-2af3d4b17c5b"),
            (&[""], "ea83f7ca-536c-5f62-bb2b-362d5f2cad69"),
            (&["", ""], "e4babacb-c388-5b98-b406-ddc3d644a17d"),
            (&["a"], "8c7055a2-6c1a-57cf-8939-10ce21bf2910"),
            (&["ab"], "d44e73cb-cdc2-5080-a0bc-74a0d628c148"),
            (&["a", "b"], "1c35e6a3-9b95-5fd2-a9c7-4bf7f2aa401b"),
            (
                &["Root", "Spine", "Head"],
                "143c6eef-2ad4-5db9-8774-287c06cb1459",
            ),
            (&["🦴"], "5598dbb7-6903-5b8d-9580-e045ee2b8b31"),
        ];

        for (path, expected_uuid) in cases {
            let expected = AnimationTargetId(Uuid::parse_str(expected_uuid).unwrap());
            assert_eq!(AnimationTargetId::from_iter(path.iter().copied()), expected);
            let names: Vec<Name> = path.iter().map(|&s| Name::from(s)).collect();
            assert_eq!(AnimationTargetId::from_names(names.iter()), expected);
        }
    }
}
