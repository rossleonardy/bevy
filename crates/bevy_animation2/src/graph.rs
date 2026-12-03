//! ECS-native tree-only animation blend graphs, node components, and per-root compiled caches.

use alloc::vec::Vec;
use bevy_asset::{AssetEvent, AssetId, Assets, Handle};
use bevy_ecs::{
    component::Component,
    entity::Entity,
    lifecycle::RemovedComponents,
    message::MessageReader,
    query::{Added, Changed, Or, With},
    reflect::{ReflectComponent, ReflectFromWorld},
    system::{Query, Res},
    template::FromTemplate,
    world::{FromWorld, World},
};
use bevy_platform::{
    collections::{HashMap, HashSet},
    hash::NoOpHash,
};
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use core::ops::{Deref, Range};

use crate::{
    clip::AnimationClip,
    mask::{AnimationMask, ComputedAnimationMask, ComputedPropertyFilter, PropertyFilter},
    playback::{AnimationTime, PlaybackSpeed, RepeatAnimation},
    target::{AnimatedTargets, AnimationTargetId, TargetBindingIndex},
};

/// Which Bevy schedule drives an [`AnimationRoot`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Reflect)]
#[reflect(Clone, Default)]
pub enum AnimationSchedule {
    /// Steps every render frame in `PostUpdate` using `Time` (default).
    #[default]
    PostUpdate,
    /// Steps in `FixedPostUpdate` using `Time<Fixed>` (ideal for physics-driven root motion).
    FixedPostUpdate,
    /// Only steps when an [`AnimationAdvance`] component is present on the root entity.
    Manual,
}

/// Optional component placed on an [`AnimationRoot`] with
/// [`AnimationSchedule::Manual`] to step playback by a specific delta (in seconds).
///
/// The delta is consumed (reset to `0.0`) after each tick.
#[derive(Component, Clone, Copy, Debug, Default, Reflect)]
#[reflect(Component, Clone, Default)]
pub struct AnimationAdvance(pub f32);

/// Marks the root entity of an ECS animation blend tree.
///
/// An [`AnimationRoot`] can itself be a blend/clip node (e.g. a single
/// [`AnimationClipNode`] or a root [`BlendNode`] with [`BlendChildOf`] children).
/// Target entities link to this root via [`AnimatedBy`](crate::target::AnimatedBy).
#[derive(Component, Clone, Copy, Debug, Default, Reflect)]
#[reflect(Component, Clone, Default)]
#[require(CompiledBlendGraph, TargetBindingIndex)]
pub struct AnimationRoot {
    /// Which schedule advances and evaluates this animation tree.
    pub schedule: AnimationSchedule,
}

impl AnimationRoot {
    /// Creates an [`AnimationRoot`] running in `PostUpdate`.
    pub const fn new() -> Self {
        Self {
            schedule: AnimationSchedule::PostUpdate,
        }
    }

    /// Creates an [`AnimationRoot`] running in `FixedPostUpdate`.
    pub const fn fixed() -> Self {
        Self {
            schedule: AnimationSchedule::FixedPostUpdate,
        }
    }

    /// Creates an [`AnimationRoot`] driven manually via [`AnimationAdvance`].
    pub const fn manual() -> Self {
        Self {
            schedule: AnimationSchedule::Manual,
        }
    }
}

/// Tree-only ECS [`Relationship`](bevy_ecs::relationship::Relationship) linking
/// a blend tree node to its single parent node.
///
/// Despawning a parent node automatically despawns its blend children
/// (`linked_spawn`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Component, Reflect, FromTemplate)]
#[reflect(Component, PartialEq, Debug, FromWorld, Clone)]
#[relationship(relationship_target = BlendChildren)]
pub struct BlendChildOf(#[entities] pub Entity);

impl BlendChildOf {
    /// Returns the parent node entity in the blend tree.
    #[inline]
    pub fn parent(&self) -> Entity {
        self.0
    }
}

impl FromWorld for BlendChildOf {
    #[inline(always)]
    fn from_world(_world: &mut World) -> Self {
        Self(Entity::PLACEHOLDER)
    }
}

/// Tree-only ECS [`RelationshipTarget`](bevy_ecs::relationship::RelationshipTarget)
/// storing the ordered child nodes of a blend tree node.
#[derive(Component, Default, Debug, PartialEq, Eq, Reflect)]
#[reflect(Component, FromWorld, Default)]
#[relationship_target(relationship = BlendChildOf, linked_spawn)]
pub struct BlendChildren(Vec<Entity>);

impl BlendChildren {
    /// Returns the slice of child node entities in blend order.
    #[inline]
    pub fn as_slice(&self) -> &[Entity] {
        &self.0
    }
}

impl Deref for BlendChildren {
    type Target = [Entity];

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Unified blend weight component placed on any blend tree node (clip, blend,
/// additive, or subtractive).
///
/// Mutating [`AnimationWeight`] never invalidates [`CompiledBlendGraph`].
#[derive(Component, Clone, Copy, Debug, PartialEq, Reflect)]
#[reflect(Component, Clone, Default)]
pub struct AnimationWeight(pub f32);

impl Default for AnimationWeight {
    fn default() -> Self {
        Self(1.0)
    }
}

/// Leaf node component that plays an [`AnimationClip`].
#[derive(Component, Clone, Debug, Default, Reflect)]
#[reflect(Component, Clone, Default)]
#[require(
    AnimationTime,
    PlaybackSpeed,
    RepeatAnimation,
    AnimationWeight,
    ComputedAnimationMask,
    ComputedPropertyFilter
)]
pub struct AnimationClipNode {
    /// Handle to the [`AnimationClip`] asset played by this leaf node.
    pub clip: Handle<AnimationClip>,
}

impl AnimationClipNode {
    /// Creates a new [`AnimationClipNode`] for `clip`.
    pub fn new(clip: Handle<AnimationClip>) -> Self {
        Self { clip }
    }
}

/// Internal blend node that combines its [`BlendChildren`] using normalized
/// weighted interpolation.
#[derive(Component, Clone, Copy, Debug, Default, Reflect)]
#[reflect(Component, Clone, Default)]
#[require(AnimationWeight, ComputedAnimationMask, ComputedPropertyFilter)]
pub struct BlendNode {
    /// When `true` and the sum of active children weights is `< 1.0`, residual
    /// weight `1.0 - total_weight` is blended toward the target's
    /// [`RestPose`](crate::target::RestPose) (Godot deterministic blending).
    pub deterministic: bool,
}

impl BlendNode {
    /// Creates a standard normalized [`BlendNode`].
    pub const fn new() -> Self {
        Self {
            deterministic: false,
        }
    }

    /// Creates a deterministic [`BlendNode`] that blends partial weights toward [`RestPose`](crate::target::RestPose).
    pub const fn deterministic() -> Self {
        Self {
            deterministic: true,
        }
    }
}

/// Internal blend node that combines its [`BlendChildren`] additively without
/// normalizing their weights.
#[derive(Component, Clone, Copy, Debug, Default, Reflect)]
#[reflect(Component, Clone, Default)]
#[require(AnimationWeight, ComputedAnimationMask, ComputedPropertyFilter)]
pub struct AdditiveBlendNode;

/// Internal blend node that subtracts subsequent children from the first child
/// (Godot `Sub2` non-commutative subtractive pose extraction).
#[derive(Component, Clone, Copy, Debug, Default, Reflect)]
#[reflect(Component, Clone, Default)]
#[require(AnimationWeight, ComputedAnimationMask, ComputedPropertyFilter)]
pub struct SubtractiveBlendNode;

/// Classification of a compiled blend tree node for fast evaluation dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompiledNodeKind {
    Clip(AssetId<AnimationClip>),
    Blend { deterministic: bool },
    Add,
    Subtract,
    PassThrough,
}

/// A node entry in [`CompiledBlendGraph::top_down`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct TopDownNode {
    pub(crate) entity: Entity,
    pub(crate) parent: Option<usize>,
    pub(crate) kind: CompiledNodeKind,
}

/// Pruned postorder evaluation plan for a single [`AnimationTargetId`].
#[derive(Default, Debug, Clone)]
pub struct CompiledTargetSubgraph {
    /// Nodes in postorder (children visited in descending order so stack pops
    /// process children in ascending order).
    pub(crate) postorder: Vec<(Entity, CompiledNodeKind)>,
    /// Start offsets into [`Self::edges`] parallel to [`Self::postorder`].
    pub(crate) edge_offsets: Vec<u32>,
    /// Relevant child entities in ascending blend order.
    pub(crate) edges: Vec<Entity>,
}

impl CompiledTargetSubgraph {
    /// Returns the number of nodes in this pruned target subgraph.
    #[inline]
    pub fn node_count(&self) -> usize {
        self.postorder.len()
    }

    /// Iterates over the node entities in this pruned target subgraph.
    pub fn node_entities(&self) -> impl Iterator<Item = Entity> + '_ {
        self.postorder.iter().map(|(e, _)| *e)
    }

    #[inline]
    pub(crate) fn child_edges(&self, postorder_idx: usize) -> &[Entity] {
        let start = self.edge_offsets[postorder_idx] as usize;
        let end = self
            .edge_offsets
            .get(postorder_idx + 1)
            .map_or(self.edges.len(), |&v| v as usize);
        &self.edges[start..end]
    }
}

/// Per-root compiled acceleration structure cached on each [`AnimationRoot`].
///
/// Rebuilt automatically only when tree topology (`BlendChildOf`/`BlendChildren`),
/// clip node handles, or referenced [`AnimationClip`] assets change. Mutating
/// runtime parameters ([`AnimationWeight`], [`AnimationMask`], [`AnimationTime`],
/// [`PlaybackSpeed`]) never triggers recompilation.
#[derive(Component, Default, Debug, Clone)]
pub struct CompiledBlendGraph {
    /// Top-down traversal order from root to leaves (used for mask propagation
    /// and Stage 2 time advancement).
    pub(crate) top_down: Vec<TopDownNode>,
    /// Full postorder traversal of the tree.
    pub(crate) postorder: Vec<(Entity, CompiledNodeKind)>,
    /// Child edge ranges for each entry in [`Self::postorder`].
    pub(crate) full_edge_ranges: Vec<Range<u32>>,
    /// Flattened child entities referenced by [`Self::full_edge_ranges`].
    pub(crate) full_edges: Vec<Entity>,
    /// All [`AnimationClip`] asset IDs referenced by clip leaves in this tree.
    pub(crate) clip_assets: HashSet<AssetId<AnimationClip>>,
    /// Per-target pruned evaluation subgraphs.
    pub(crate) target_subgraphs: HashMap<AnimationTargetId, CompiledTargetSubgraph, NoOpHash>,
    /// Number of times this graph has been compiled (useful for diagnostics & tests).
    compile_generation: u64,
}

impl CompiledBlendGraph {
    /// Returns how many times this graph's topology/subgraphs have been compiled.
    #[inline]
    pub fn compile_generation(&self) -> u64 {
        self.compile_generation
    }

    /// Returns the pruned subgraph for `target_id`, if any clip in this tree
    /// animates or fires targeted events for `target_id`.
    #[inline]
    pub fn target_subgraph(&self, target_id: AnimationTargetId) -> Option<&CompiledTargetSubgraph> {
        self.target_subgraphs.get(&target_id)
    }

    /// Returns all clip leaf entities in top-down order.
    pub fn clip_nodes(&self) -> impl Iterator<Item = Entity> + '_ {
        self.top_down.iter().filter_map(|n| match n.kind {
            CompiledNodeKind::Clip(_) => Some(n.entity),
            _ => None,
        })
    }

    fn clear(&mut self) {
        self.top_down.clear();
        self.postorder.clear();
        self.full_edge_ranges.clear();
        self.full_edges.clear();
        self.clip_assets.clear();
        self.target_subgraphs.clear();
    }
}

type NodeMetaQuery<'w, 's> = Query<
    'w,
    's,
    (
        Option<&'static BlendChildren>,
        Option<&'static AnimationClipNode>,
        Option<&'static BlendNode>,
        Option<&'static AdditiveBlendNode>,
        Option<&'static SubtractiveBlendNode>,
    ),
>;

fn classify_node(
    clip_node: Option<&AnimationClipNode>,
    blend_node: Option<&BlendNode>,
    add_node: Option<&AdditiveBlendNode>,
    sub_node: Option<&SubtractiveBlendNode>,
) -> CompiledNodeKind {
    if let Some(clip) = clip_node {
        CompiledNodeKind::Clip(clip.clip.id())
    } else if let Some(blend) = blend_node {
        CompiledNodeKind::Blend {
            deterministic: blend.deterministic,
        }
    } else if add_node.is_some() {
        CompiledNodeKind::Add
    } else if sub_node.is_some() {
        CompiledNodeKind::Subtract
    } else {
        CompiledNodeKind::PassThrough
    }
}

fn build_tree_recursive(
    entity: Entity,
    parent_top_down_idx: Option<usize>,
    nodes: &NodeMetaQuery,
    compiled: &mut CompiledBlendGraph,
) {
    let Ok((children, clip_node, blend_node, add_node, sub_node)) = nodes.get(entity) else {
        return;
    };

    let kind = classify_node(clip_node, blend_node, add_node, sub_node);
    if let CompiledNodeKind::Clip(clip_id) = kind {
        compiled.clip_assets.insert(clip_id);
    }

    let my_top_down_idx = compiled.top_down.len();
    compiled.top_down.push(TopDownNode {
        entity,
        parent: parent_top_down_idx,
        kind,
    });

    let child_slice = children.map_or(&[][..], BlendChildren::as_slice);

    // Recurse children in reverse order so postorder evaluation pushes children
    // onto the stack in reverse, causing stack pops to blend children in
    // ascending `BlendChildren` order.
    for &child in child_slice.iter().rev() {
        build_tree_recursive(child, Some(my_top_down_idx), nodes, compiled);
    }

    let edge_start = compiled.full_edges.len() as u32;
    compiled.full_edges.extend_from_slice(child_slice);
    let edge_end = compiled.full_edges.len() as u32;

    compiled.postorder.push((entity, kind));
    compiled.full_edge_ranges.push(edge_start..edge_end);
}

fn rebuild_target_subgraphs(compiled: &mut CompiledBlendGraph, clips: &Assets<AnimationClip>) {
    compiled.target_subgraphs.clear();

    let mut all_targets: HashSet<AnimationTargetId, NoOpHash> = HashSet::default();
    for &clip_id in &compiled.clip_assets {
        if let Some(clip) = clips.get(clip_id) {
            clip.collect_targets(&mut all_targets);
        }
    }

    let mut relevant: HashSet<Entity> = HashSet::default();
    for target_id in all_targets {
        relevant.clear();
        let mut subgraph = CompiledTargetSubgraph::default();

        for (post_idx, &(entity, kind)) in compiled.postorder.iter().enumerate() {
            let is_relevant = match kind {
                CompiledNodeKind::Clip(clip_id) => clips
                    .get(clip_id)
                    .is_some_and(|c| c.is_relevant_to_target(target_id)),
                CompiledNodeKind::Blend { .. }
                | CompiledNodeKind::Add
                | CompiledNodeKind::Subtract
                | CompiledNodeKind::PassThrough => {
                    let range = compiled.full_edge_ranges[post_idx].clone();
                    compiled.full_edges[range.start as usize..range.end as usize]
                        .iter()
                        .any(|child| relevant.contains(child))
                }
            };

            if is_relevant {
                relevant.insert(entity);
                subgraph.postorder.push((entity, kind));
                let offset = subgraph.edges.len() as u32;
                subgraph.edge_offsets.push(offset);
                let range = compiled.full_edge_ranges[post_idx].clone();
                for &child in &compiled.full_edges[range.start as usize..range.end as usize] {
                    if relevant.contains(&child) {
                        subgraph.edges.push(child);
                    }
                }
            }
        }

        if !subgraph.postorder.is_empty() {
            compiled.target_subgraphs.insert(target_id, subgraph);
        }
    }
}

/// Stage 0 system that keeps [`TargetBindingIndex`] up to date on every [`AnimationRoot`].
pub(crate) fn update_target_binding_indices(
    mut roots: Query<
        (Entity, Option<&AnimatedTargets>, &mut TargetBindingIndex),
        With<AnimationRoot>,
    >,
    changed_roots: Query<Entity, Or<(Added<AnimationRoot>, Changed<AnimatedTargets>)>>,
    changed_targets: Query<&crate::target::AnimatedBy, Changed<AnimationTargetId>>,
    target_ids: Query<&AnimationTargetId>,
) {
    let mut dirty_roots: HashSet<Entity> = HashSet::default();
    for root in &changed_roots {
        dirty_roots.insert(root);
    }
    for animated_by in &changed_targets {
        dirty_roots.insert(animated_by.root());
    }

    if dirty_roots.is_empty() {
        return;
    }

    for root_entity in dirty_roots {
        let Ok((_, animated_targets, mut index)) = roots.get_mut(root_entity) else {
            continue;
        };
        index.clear();
        if let Some(targets) = animated_targets {
            for &target_entity in targets.as_slice() {
                if let Ok(&target_id) = target_ids.get(target_entity) {
                    index
                        .targets
                        .entry(target_id)
                        .or_default()
                        .push(target_entity);
                }
            }
        }
    }
}

/// Stage 0 system that compiles/rebuilds [`CompiledBlendGraph`] for `PostUpdate`
/// and `Manual` roots when tree topology or referenced [`AnimationClip`] assets change.
#[expect(clippy::type_complexity, reason = "ECS change-detection filter query")]
pub(crate) fn compile_blend_graphs_post_update(
    roots: Query<(Entity, &AnimationRoot, &mut CompiledBlendGraph)>,
    changed_topology_nodes: Query<
        Entity,
        Or<(
            Added<AnimationRoot>,
            Changed<BlendChildren>,
            Changed<AnimationClipNode>,
            Changed<BlendNode>,
            Changed<AdditiveBlendNode>,
            Changed<SubtractiveBlendNode>,
        )>,
    >,
    removed_child_links: RemovedComponents<BlendChildOf>,
    parents: Query<&BlendChildOf>,
    nodes: NodeMetaQuery,
    clips: Res<Assets<AnimationClip>>,
    clip_events: MessageReader<AssetEvent<AnimationClip>>,
) {
    compile_blend_graphs_impl(
        |s| matches!(s, AnimationSchedule::PostUpdate | AnimationSchedule::Manual),
        roots,
        changed_topology_nodes,
        removed_child_links,
        parents,
        nodes,
        clips,
        clip_events,
    );
}

/// Stage 0 system that compiles/rebuilds [`CompiledBlendGraph`] for `FixedPostUpdate` roots.
#[expect(clippy::type_complexity, reason = "ECS change-detection filter query")]
pub(crate) fn compile_blend_graphs_fixed(
    roots: Query<(Entity, &AnimationRoot, &mut CompiledBlendGraph)>,
    changed_topology_nodes: Query<
        Entity,
        Or<(
            Added<AnimationRoot>,
            Changed<BlendChildren>,
            Changed<AnimationClipNode>,
            Changed<BlendNode>,
            Changed<AdditiveBlendNode>,
            Changed<SubtractiveBlendNode>,
        )>,
    >,
    removed_child_links: RemovedComponents<BlendChildOf>,
    parents: Query<&BlendChildOf>,
    nodes: NodeMetaQuery,
    clips: Res<Assets<AnimationClip>>,
    clip_events: MessageReader<AssetEvent<AnimationClip>>,
) {
    compile_blend_graphs_impl(
        |s| s == AnimationSchedule::FixedPostUpdate,
        roots,
        changed_topology_nodes,
        removed_child_links,
        parents,
        nodes,
        clips,
        clip_events,
    );
}

#[expect(clippy::type_complexity, reason = "ECS change-detection filter query")]
fn compile_blend_graphs_impl(
    schedule_matches: impl Fn(AnimationSchedule) -> bool,
    mut roots: Query<(Entity, &AnimationRoot, &mut CompiledBlendGraph)>,
    changed_topology_nodes: Query<
        Entity,
        Or<(
            Added<AnimationRoot>,
            Changed<BlendChildren>,
            Changed<AnimationClipNode>,
            Changed<BlendNode>,
            Changed<AdditiveBlendNode>,
            Changed<SubtractiveBlendNode>,
        )>,
    >,
    mut removed_child_links: RemovedComponents<BlendChildOf>,
    parents: Query<&BlendChildOf>,
    nodes: NodeMetaQuery,
    clips: Res<Assets<AnimationClip>>,
    mut clip_events: MessageReader<AssetEvent<AnimationClip>>,
) {
    let mut changed_clips: HashSet<AssetId<AnimationClip>> = HashSet::default();
    for ev in clip_events.read() {
        match *ev {
            AssetEvent::Added { id }
            | AssetEvent::Modified { id }
            | AssetEvent::LoadedWithDependencies { id }
            | AssetEvent::Removed { id } => {
                changed_clips.insert(id);
            }
            AssetEvent::Unused { .. } => {}
        }
    }

    let has_removed_links = removed_child_links.read().next().is_some();

    let mut dirty_roots: HashSet<Entity> = HashSet::default();

    if has_removed_links {
        for (root_entity, root, _) in &roots {
            if schedule_matches(root.schedule) {
                dirty_roots.insert(root_entity);
            }
        }
    } else {
        for mut entity in &changed_topology_nodes {
            while let Ok(parent) = parents.get(entity) {
                entity = parent.parent();
            }
            if let Ok((_, root, _)) = roots.get(entity)
                && schedule_matches(root.schedule)
            {
                dirty_roots.insert(entity);
            }
        }
    }

    if !changed_clips.is_empty() {
        for (root_entity, root, compiled) in &roots {
            if schedule_matches(root.schedule)
                && compiled
                    .clip_assets
                    .iter()
                    .any(|id| changed_clips.contains(id))
            {
                dirty_roots.insert(root_entity);
            }
        }
    }

    if dirty_roots.is_empty() {
        return;
    }

    for root_entity in dirty_roots {
        let Ok((_, _, mut compiled)) = roots.get_mut(root_entity) else {
            continue;
        };
        compiled.clear();
        build_tree_recursive(root_entity, None, &nodes, &mut compiled);
        rebuild_target_subgraphs(&mut compiled, &clips);
        compiled.compile_generation += 1;
    }
}

/// Stage 0 system that propagates [`AnimationMask`] and [`PropertyFilter`]
/// top-down into [`ComputedAnimationMask`] and [`ComputedPropertyFilter`]
/// without triggering [`CompiledBlendGraph`] recompilation.
#[expect(clippy::type_complexity, reason = "ECS change-detection filter query")]
pub(crate) fn propagate_node_masks(
    roots: Query<(Entity, &CompiledBlendGraph), With<AnimationRoot>>,
    changed_roots: Query<Entity, (With<AnimationRoot>, Changed<CompiledBlendGraph>)>,
    changed_masks: Query<Entity, Or<(Changed<AnimationMask>, Changed<PropertyFilter>)>>,
    parents: Query<&BlendChildOf>,
    mut node_masks: Query<(
        Option<&AnimationMask>,
        &mut ComputedAnimationMask,
        Option<&PropertyFilter>,
        &mut ComputedPropertyFilter,
    )>,
) {
    let mut dirty_roots: HashSet<Entity> = HashSet::default();
    for root in &changed_roots {
        dirty_roots.insert(root);
    }
    for mut entity in &changed_masks {
        while let Ok(parent) = parents.get(entity) {
            entity = parent.parent();
        }
        dirty_roots.insert(entity);
    }

    if dirty_roots.is_empty() {
        return;
    }

    let mut scratch_masks: Vec<AnimationMask> = Vec::new();
    let mut scratch_filters: Vec<PropertyFilter> = Vec::new();

    for root_entity in dirty_roots {
        let Ok((_, compiled)) = roots.get(root_entity) else {
            continue;
        };
        scratch_masks.clear();
        scratch_filters.clear();

        for node in &compiled.top_down {
            let parent_mask = node
                .parent
                .map(|p| &scratch_masks[p])
                .cloned()
                .unwrap_or_else(AnimationMask::all);
            let parent_filter = node
                .parent
                .map(|p| &scratch_filters[p])
                .cloned()
                .unwrap_or(PropertyFilter::AllowAll);

            let (effective_mask, effective_filter) =
                if let Ok((local_mask, mut computed_mask, local_filter, mut computed_filter)) =
                    node_masks.get_mut(node.entity)
                {
                    let mask = match local_mask {
                        Some(m) => parent_mask.combine(m),
                        None => parent_mask,
                    };
                    let filter = match local_filter {
                        Some(f) => parent_filter.combine(f),
                        None => parent_filter,
                    };
                    if computed_mask.0 != mask {
                        computed_mask.0 = mask.clone();
                    }
                    if computed_filter.0 != filter {
                        computed_filter.0 = filter.clone();
                    }
                    (mask, filter)
                } else {
                    (parent_mask, parent_filter)
                };

            scratch_masks.push(effective_mask);
            scratch_filters.push(effective_filter);
        }
    }
}
