//! Composable animation masks, target mask groups, and property-level filters.

use alloc::vec::Vec;
use bevy_ecs::{component::Component, reflect::ReflectComponent};
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use serde::{Deserialize, Serialize};

use crate::curve::PropertyId;

/// Identifies a logical animation mask group (e.g. `MaskGroup(0)` for "Head").
///
/// Unlike legacy 64-bit masks, [`MaskGroup`] supports arbitrary group indices
/// while keeping groups `0..64` completely allocation-free.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Reflect, Serialize, Deserialize,
)]
#[reflect(Clone, Default, PartialEq)]
pub struct MaskGroup(pub u32);

/// A compact, reflectable bitset for [`MaskGroup`]s.
///
/// Groups `0..64` are stored inline in a single `u64` with zero heap allocations;
/// groups `>= 64` spill automatically into `overflow`.
#[derive(Clone, Debug, Default, Reflect, Serialize, Deserialize)]
#[reflect(Clone, Default)]
pub struct MaskBitSet {
    inline: u64,
    overflow: Vec<u64>,
}

impl PartialEq for MaskBitSet {
    fn eq(&self, other: &Self) -> bool {
        if self.inline != other.inline {
            return false;
        }
        let max_len = self.overflow.len().max(other.overflow.len());
        for i in 0..max_len {
            let a = self.overflow.get(i).copied().unwrap_or(0);
            let b = other.overflow.get(i).copied().unwrap_or(0);
            if a != b {
                return false;
            }
        }
        true
    }
}

impl Eq for MaskBitSet {}

impl MaskBitSet {
    /// Creates an empty bitset.
    pub const fn new() -> Self {
        Self {
            inline: 0,
            overflow: Vec::new(),
        }
    }

    /// Creates a bitset from a legacy 64-bit mask value.
    pub const fn from_u64(bits: u64) -> Self {
        Self {
            inline: bits,
            overflow: Vec::new(),
        }
    }

    /// Creates a bitset containing a single [`MaskGroup`].
    pub fn from_group(group: MaskGroup) -> Self {
        let mut set = Self::new();
        set.insert(group);
        set
    }

    /// Inserts `group` into the bitset.
    #[inline]
    pub fn insert(&mut self, group: MaskGroup) -> &mut Self {
        let bit = group.0 as usize;
        if bit < 64 {
            self.inline |= 1u64 << bit;
        } else {
            let word = (bit / 64) - 1;
            if self.overflow.len() <= word {
                self.overflow.resize(word + 1, 0);
            }
            self.overflow[word] |= 1u64 << (bit % 64);
        }
        self
    }

    /// Removes `group` from the bitset.
    #[inline]
    pub fn remove(&mut self, group: MaskGroup) -> &mut Self {
        let bit = group.0 as usize;
        if bit < 64 {
            self.inline &= !(1u64 << bit);
        } else {
            let word = (bit / 64) - 1;
            if let Some(slot) = self.overflow.get_mut(word) {
                *slot &= !(1u64 << (bit % 64));
            }
            self.trim_trailing_zeros();
        }
        self
    }

    /// Returns `true` if `group` is set.
    #[inline]
    pub fn contains(&self, group: MaskGroup) -> bool {
        let bit = group.0 as usize;
        if bit < 64 {
            (self.inline & (1u64 << bit)) != 0
        } else {
            let word = (bit / 64) - 1;
            self.overflow
                .get(word)
                .is_some_and(|w| (*w & (1u64 << (bit % 64))) != 0)
        }
    }

    /// Returns `true` if no bits are set.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inline == 0 && self.overflow.iter().all(|&w| w == 0)
    }

    /// Returns `true` if `self` and `other` share at least one set bit.
    #[inline]
    pub fn intersects(&self, other: &Self) -> bool {
        if (self.inline & other.inline) != 0 {
            return true;
        }
        self.overflow
            .iter()
            .zip(other.overflow.iter())
            .any(|(&a, &b)| (a & b) != 0)
    }

    /// Computes bitwise union (`self | other`).
    pub fn union(&self, other: &Self) -> Self {
        let inline = self.inline | other.inline;
        let max_len = self.overflow.len().max(other.overflow.len());
        let mut overflow = Vec::with_capacity(max_len);
        for i in 0..max_len {
            let a = self.overflow.get(i).copied().unwrap_or(0);
            let b = other.overflow.get(i).copied().unwrap_or(0);
            overflow.push(a | b);
        }
        let mut out = Self { inline, overflow };
        out.trim_trailing_zeros();
        out
    }

    /// Computes bitwise intersection (`self & other`).
    pub fn intersection(&self, other: &Self) -> Self {
        let inline = self.inline & other.inline;
        let min_len = self.overflow.len().min(other.overflow.len());
        let mut overflow = Vec::with_capacity(min_len);
        for i in 0..min_len {
            overflow.push(self.overflow[i] & other.overflow[i]);
        }
        let mut out = Self { inline, overflow };
        out.trim_trailing_zeros();
        out
    }

    /// Computes bitwise difference (`self & !other`).
    pub fn difference(&self, other: &Self) -> Self {
        let inline = self.inline & !other.inline;
        let mut overflow = Vec::with_capacity(self.overflow.len());
        for (i, &a) in self.overflow.iter().enumerate() {
            let b = other.overflow.get(i).copied().unwrap_or(0);
            overflow.push(a & !b);
        }
        let mut out = Self { inline, overflow };
        out.trim_trailing_zeros();
        out
    }

    fn trim_trailing_zeros(&mut self) {
        while self.overflow.last() == Some(&0) {
            self.overflow.pop();
        }
    }
}

/// Masking mode for [`AnimationMask`].
#[derive(Clone, Debug, PartialEq, Eq, Reflect, Serialize, Deserialize)]
#[reflect(Clone, PartialEq)]
enum MaskMode {
    /// Animates all targets EXCEPT those belonging to any group in the bitset.
    Exclude(MaskBitSet),
    /// Animates ONLY targets belonging to at least one group in the bitset.
    IncludeOnly(MaskBitSet),
}

/// Component attached to any blend tree node restricting which [`MaskGroup`]s
/// that node and its descendants can animate.
///
/// Uses intuitive, non-inverted semantics:
/// - [`AnimationMask::all()`] (the default) allows all targets.
/// - [`AnimationMask::none()`] blocks all targets.
/// - [`AnimationMask::only`] restricts animation to specific groups.
/// - [`AnimationMask::exclude_group`] disables specific groups.
#[derive(Component, Clone, Debug, PartialEq, Eq, Reflect, Serialize, Deserialize)]
#[reflect(Component, Clone, Default, PartialEq)]
pub struct AnimationMask {
    mode: MaskMode,
}

impl Default for AnimationMask {
    fn default() -> Self {
        Self::all()
    }
}

impl AnimationMask {
    /// Allows all animation targets (default).
    pub const fn all() -> Self {
        Self {
            mode: MaskMode::Exclude(MaskBitSet::new()),
        }
    }

    /// Blocks all animation targets.
    pub const fn none() -> Self {
        Self {
            mode: MaskMode::IncludeOnly(MaskBitSet::new()),
        }
    }

    /// Allows only targets belonging to at least one of `groups`.
    pub fn only(groups: impl IntoIterator<Item = MaskGroup>) -> Self {
        let mut set = MaskBitSet::new();
        for g in groups {
            set.insert(g);
        }
        Self {
            mode: MaskMode::IncludeOnly(set),
        }
    }

    /// Allows all targets except those in `groups`.
    pub fn excluding(groups: impl IntoIterator<Item = MaskGroup>) -> Self {
        let mut set = MaskBitSet::new();
        for g in groups {
            set.insert(g);
        }
        Self {
            mode: MaskMode::Exclude(set),
        }
    }

    /// Excludes `group` from being animated by this node and its descendants.
    pub fn exclude_group(&mut self, group: MaskGroup) -> &mut Self {
        match &mut self.mode {
            MaskMode::Exclude(set) => {
                set.insert(group);
            }
            MaskMode::IncludeOnly(set) => {
                set.remove(group);
            }
        }
        self
    }

    /// Allows `group` to be animated by this node (unless blocked by an ancestor mask).
    pub fn include_group(&mut self, group: MaskGroup) -> &mut Self {
        match &mut self.mode {
            MaskMode::Exclude(set) => {
                set.remove(group);
            }
            MaskMode::IncludeOnly(set) => {
                set.insert(group);
            }
        }
        self
    }

    /// Combines a parent mask with a child mask via set intersection.
    pub fn combine(&self, child: &Self) -> Self {
        match (&self.mode, &child.mode) {
            (MaskMode::Exclude(a), MaskMode::Exclude(b)) => Self {
                mode: MaskMode::Exclude(a.union(b)),
            },
            (MaskMode::IncludeOnly(a), MaskMode::IncludeOnly(b)) => Self {
                mode: MaskMode::IncludeOnly(a.intersection(b)),
            },
            (MaskMode::IncludeOnly(inc), MaskMode::Exclude(exc))
            | (MaskMode::Exclude(exc), MaskMode::IncludeOnly(inc)) => Self {
                mode: MaskMode::IncludeOnly(inc.difference(exc)),
            },
        }
    }

    /// Returns `true` if a target with the given `target_groups` is allowed to
    /// be animated under this mask.
    #[inline]
    pub fn allows(&self, target_groups: &AnimationMaskGroups) -> bool {
        match &self.mode {
            MaskMode::Exclude(excluded) => !target_groups.0.intersects(excluded),
            MaskMode::IncludeOnly(included) => target_groups.0.intersects(included),
        }
    }

    /// Returns `true` if this mask blocks every possible target.
    #[inline]
    pub fn blocks_all(&self) -> bool {
        matches!(&self.mode, MaskMode::IncludeOnly(inc) if inc.is_empty())
    }
}

/// Component on animated target entities (e.g. skeleton bones) specifying which
/// [`MaskGroup`]s the entity belongs to.
///
/// Can be propagated automatically down an entity hierarchy using
/// [`bevy_app::Propagate<AnimationMaskGroups>`](bevy_app::Propagate).
#[derive(Component, Clone, Debug, Default, PartialEq, Eq, Reflect, Serialize, Deserialize)]
#[reflect(Component, Clone, Default, PartialEq)]
pub struct AnimationMaskGroups(pub MaskBitSet);

impl AnimationMaskGroups {
    /// Creates an empty group membership set.
    pub const fn new() -> Self {
        Self(MaskBitSet::new())
    }

    /// Creates a membership set containing a single group.
    pub fn from_group(group: MaskGroup) -> Self {
        Self(MaskBitSet::from_group(group))
    }

    /// Creates a membership set containing all provided groups.
    pub fn from_groups(groups: impl IntoIterator<Item = MaskGroup>) -> Self {
        let mut set = MaskBitSet::new();
        for g in groups {
            set.insert(g);
        }
        Self(set)
    }

    /// Adds this target to `group`.
    #[inline]
    pub fn add_group(&mut self, group: MaskGroup) -> &mut Self {
        self.0.insert(group);
        self
    }

    /// Removes this target from `group`.
    #[inline]
    pub fn remove_group(&mut self, group: MaskGroup) -> &mut Self {
        self.0.remove(group);
        self
    }

    /// Returns `true` if this target belongs to `group`.
    #[inline]
    pub fn has_group(&self, group: MaskGroup) -> bool {
        self.0.contains(group)
    }
}

/// Propagated effective [`AnimationMask`] computed top-down along the blend tree.
#[derive(Component, Clone, Debug, Default, PartialEq, Eq, Reflect)]
#[reflect(Component, Clone, Default, PartialEq)]
pub struct ComputedAnimationMask(pub AnimationMask);

/// Optional property-level filter on a blend tree node.
///
/// Allows masking specific properties on a target (e.g. animating
/// `Transform::rotation` while excluding `Transform::translation`).
#[derive(Component, Clone, Debug, Default, PartialEq, Eq)]
pub enum PropertyFilter {
    /// All properties are allowed (default).
    #[default]
    AllowAll,
    /// All properties except those listed are allowed.
    Exclude(Vec<PropertyId>),
    /// Only the listed properties are allowed.
    IncludeOnly(Vec<PropertyId>),
}

impl PropertyFilter {
    /// Returns `true` if `property_id` is allowed by this filter.
    #[inline]
    pub fn allows(&self, property_id: PropertyId) -> bool {
        match self {
            Self::AllowAll => true,
            Self::Exclude(excluded) => !excluded.contains(&property_id),
            Self::IncludeOnly(included) => included.contains(&property_id),
        }
    }

    /// Combines a parent and child property filter via intersection.
    pub fn combine(&self, child: &Self) -> Self {
        match (self, child) {
            (Self::AllowAll, other) | (other, Self::AllowAll) => other.clone(),
            (Self::Exclude(a), Self::Exclude(b)) => {
                let mut combined = a.clone();
                for &id in b {
                    if !combined.contains(&id) {
                        combined.push(id);
                    }
                }
                Self::Exclude(combined)
            }
            (Self::IncludeOnly(a), Self::IncludeOnly(b)) => {
                Self::IncludeOnly(a.iter().copied().filter(|id| b.contains(id)).collect())
            }
            (Self::IncludeOnly(inc), Self::Exclude(exc))
            | (Self::Exclude(exc), Self::IncludeOnly(inc)) => {
                Self::IncludeOnly(inc.iter().copied().filter(|id| !exc.contains(id)).collect())
            }
        }
    }
}

/// Propagated effective [`PropertyFilter`] computed top-down along the blend tree.
#[derive(Component, Clone, Debug, Default, PartialEq, Eq)]
pub struct ComputedPropertyFilter(pub PropertyFilter);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mask_bitset_inline_and_overflow() {
        let mut set = MaskBitSet::new();
        assert!(set.is_empty());

        set.insert(MaskGroup(0));
        set.insert(MaskGroup(63));
        set.insert(MaskGroup(64));
        set.insert(MaskGroup(130));

        assert!(set.contains(MaskGroup(0)));
        assert!(set.contains(MaskGroup(63)));
        assert!(set.contains(MaskGroup(64)));
        assert!(set.contains(MaskGroup(130)));
        assert!(!set.contains(MaskGroup(65)));

        set.remove(MaskGroup(130));
        assert!(!set.contains(MaskGroup(130)));
        assert!(set.contains(MaskGroup(64)));
    }

    #[test]
    fn test_mask_composition_and_allows() {
        let head = MaskGroup(0);
        let arm = MaskGroup(1);
        let high = MaskGroup(100);

        let target_head = AnimationMaskGroups::from_group(head);
        let target_arm = AnimationMaskGroups::from_group(arm);
        let target_high = AnimationMaskGroups::from_group(high);

        let mut parent = AnimationMask::all();
        parent.exclude_group(head);
        assert!(!parent.allows(&target_head));
        assert!(parent.allows(&target_arm));

        let child = AnimationMask::only([head, arm, high]);
        let combined = parent.combine(&child);
        assert!(!combined.allows(&target_head));
        assert!(combined.allows(&target_arm));
        assert!(combined.allows(&target_high));
        assert!(!combined.allows(&AnimationMaskGroups::new()));

        assert!(AnimationMask::none().blocks_all());
    }
}
