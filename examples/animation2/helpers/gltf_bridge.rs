//! Standalone glTF bridge for `examples/animation2/*`.
//!
//! Loads glTF animation clips directly into `bevy_animation2::clip::AnimationClip`
//! and binds spawned glTF scene hierarchies to `bevy_animation2` targets without
//! modifying `crates/bevy_gltf`.

use bevy::prelude::*;
use bevy_animation2::{
    animated_field,
    clip::AnimationClip as Anim2Clip,
    curve::{
        BlendableCurve as Anim2BlendableCurve, BlendableKeyframeCurve as Anim2KeyframeCurve,
        CubicKeyframeCurve as Anim2CubicCurve, CubicRotationCurve as Anim2CubicRotCurve,
        SteppedKeyframeCurve as Anim2SteppedCurve,
        WideCubicKeyframeCurve as Anim2WideCubicCurve,
        WideLinearKeyframeCurve as Anim2WideLinearCurve,
        WideSteppedKeyframeCurve as Anim2WideSteppedCurve,
    },
    morph::WeightsCurve as Anim2WeightsCurve,
    target::{
        AnimatedBy as Anim2AnimatedBy, AnimationTargetId as Anim2TargetId,
        RestPose as Anim2RestPose,
    },
};
use gltf::animation::util::ReadOutputs;
use std::collections::HashMap;
use std::path::Path;

fn gltf_node_name(node: &gltf::Node) -> Name {
    match node.name() {
        Some(name) => Name::new(name.to_owned()),
        None => Name::new(format!("GltfNode{}", node.index())),
    }
}

fn collect_node_paths(
    node: &gltf::Node,
    current_path: &mut Vec<Name>,
    paths: &mut HashMap<usize, Vec<Name>>,
) {
    current_path.push(gltf_node_name(node));
    paths.insert(node.index(), current_path.clone());
    for child in node.children() {
        collect_node_paths(&child, current_path, paths);
    }
    current_path.pop();
}

/// Loads all animation clips from a glTF/GLB asset file relative to `assets/`
/// into `Assets<bevy_animation2::clip::AnimationClip>`.
pub fn load_gltf_clips(
    asset_relative_path: &str,
    clips: &mut Assets<Anim2Clip>,
) -> Vec<Handle<Anim2Clip>> {
    let full_path = Path::new("assets").join(asset_relative_path);
    let (document, buffers, _) =
        gltf::import(&full_path).unwrap_or_else(|e| panic!("failed to import {full_path:?}: {e}"));

    let mut paths: HashMap<usize, Vec<Name>> = HashMap::new();
    for scene in document.scenes() {
        let mut stack = Vec::new();
        for node in scene.nodes() {
            collect_node_paths(&node, &mut stack, &mut paths);
        }
    }

    let mut handles = Vec::new();
    for animation in document.animations() {
        let mut clip = Anim2Clip::default();

        for channel in animation.channels() {
            let target_node = channel.target().node();
            let Some(path) = paths.get(&target_node.index()) else {
                continue;
            };
            let target_id = Anim2TargetId::from_names(path.iter());
            let interpolation = channel.sampler().interpolation();
            let reader = channel.reader(|buffer| Some(&buffers[buffer.index()]));

            let Some(inputs) = reader.read_inputs() else {
                continue;
            };
            let timestamps: Vec<f32> = inputs.collect();
            let Some(outputs) = reader.read_outputs() else {
                continue;
            };

            match outputs {
                ReadOutputs::Translations(tr) => {
                    let values: Vec<Vec3> = tr.map(Vec3::from).collect();
                    if timestamps.len() == 1 {
                        clip.add_curve_to_target(
                            target_id,
                            Anim2BlendableCurve::new(
                                animated_field!(Transform::translation),
                                ConstantCurve::new(Interval::EVERYWHERE, values[0]),
                            ),
                        );
                    } else {
                        match interpolation {
                            gltf::animation::Interpolation::Linear => {
                                if let Ok(c) =
                                    Anim2KeyframeCurve::new(timestamps.into_iter().zip(values))
                                {
                                    clip.add_curve_to_target(
                                        target_id,
                                        Anim2BlendableCurve::new(
                                            animated_field!(Transform::translation),
                                            c,
                                        ),
                                    );
                                }
                            }
                            gltf::animation::Interpolation::Step => {
                                if let Ok(c) =
                                    Anim2SteppedCurve::new(timestamps.into_iter().zip(values))
                                {
                                    clip.add_curve_to_target(
                                        target_id,
                                        Anim2BlendableCurve::new(
                                            animated_field!(Transform::translation),
                                            c,
                                        ),
                                    );
                                }
                            }
                            gltf::animation::Interpolation::CubicSpline => {
                                if let Ok(c) = Anim2CubicCurve::new(timestamps, values) {
                                    clip.add_curve_to_target(
                                        target_id,
                                        Anim2BlendableCurve::new(
                                            animated_field!(Transform::translation),
                                            c,
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
                ReadOutputs::Rotations(rots) => {
                    if timestamps.len() == 1 {
                        let first = rots
                            .into_f32()
                            .next()
                            .map(Quat::from_array)
                            .map(Quat::normalize);
                        if let Some(q) = first {
                            clip.add_curve_to_target(
                                target_id,
                                Anim2BlendableCurve::new(
                                    animated_field!(Transform::rotation),
                                    ConstantCurve::new(Interval::EVERYWHERE, q),
                                ),
                            );
                        }
                    } else {
                        match interpolation {
                            gltf::animation::Interpolation::Linear => {
                                let values: Vec<Quat> = rots
                                    .into_f32()
                                    .map(Quat::from_array)
                                    .map(Quat::normalize)
                                    .collect();
                                if let Ok(c) =
                                    Anim2KeyframeCurve::new(timestamps.into_iter().zip(values))
                                {
                                    clip.add_curve_to_target(
                                        target_id,
                                        Anim2BlendableCurve::new(
                                            animated_field!(Transform::rotation),
                                            c,
                                        ),
                                    );
                                }
                            }
                            gltf::animation::Interpolation::Step => {
                                let values: Vec<Quat> = rots
                                    .into_f32()
                                    .map(Quat::from_array)
                                    .map(Quat::normalize)
                                    .collect();
                                if let Ok(c) =
                                    Anim2SteppedCurve::new(timestamps.into_iter().zip(values))
                                {
                                    clip.add_curve_to_target(
                                        target_id,
                                        Anim2BlendableCurve::new(
                                            animated_field!(Transform::rotation),
                                            c,
                                        ),
                                    );
                                }
                            }
                            gltf::animation::Interpolation::CubicSpline => {
                                let vec4s: Vec<Vec4> =
                                    rots.into_f32().map(Vec4::from_array).collect();
                                if let Ok(c) = Anim2CubicRotCurve::new(timestamps, vec4s) {
                                    clip.add_curve_to_target(
                                        target_id,
                                        Anim2BlendableCurve::new(
                                            animated_field!(Transform::rotation),
                                            c,
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
                ReadOutputs::Scales(sc) => {
                    let values: Vec<Vec3> = sc.map(Vec3::from).collect();
                    if timestamps.len() == 1 {
                        clip.add_curve_to_target(
                            target_id,
                            Anim2BlendableCurve::new(
                                animated_field!(Transform::scale),
                                ConstantCurve::new(Interval::EVERYWHERE, values[0]),
                            ),
                        );
                    } else {
                        match interpolation {
                            gltf::animation::Interpolation::Linear => {
                                if let Ok(c) =
                                    Anim2KeyframeCurve::new(timestamps.into_iter().zip(values))
                                {
                                    clip.add_curve_to_target(
                                        target_id,
                                        Anim2BlendableCurve::new(
                                            animated_field!(Transform::scale),
                                            c,
                                        ),
                                    );
                                }
                            }
                            gltf::animation::Interpolation::Step => {
                                if let Ok(c) =
                                    Anim2SteppedCurve::new(timestamps.into_iter().zip(values))
                                {
                                    clip.add_curve_to_target(
                                        target_id,
                                        Anim2BlendableCurve::new(
                                            animated_field!(Transform::scale),
                                            c,
                                        ),
                                    );
                                }
                            }
                            gltf::animation::Interpolation::CubicSpline => {
                                if let Ok(c) = Anim2CubicCurve::new(timestamps, values) {
                                    clip.add_curve_to_target(
                                        target_id,
                                        Anim2BlendableCurve::new(
                                            animated_field!(Transform::scale),
                                            c,
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
                ReadOutputs::MorphTargetWeights(weights) => {
                    let values: Vec<f32> = weights.into_f32().collect();
                    if timestamps.len() == 1 {
                        clip.add_curve_to_target(
                            target_id,
                            Anim2WeightsCurve(ConstantCurve::new(Interval::EVERYWHERE, values)),
                        );
                    } else {
                        match interpolation {
                            gltf::animation::Interpolation::Linear => {
                                if let Ok(c) = Anim2WideLinearCurve::new(timestamps, values) {
                                    clip.add_curve_to_target(target_id, Anim2WeightsCurve(c));
                                }
                            }
                            gltf::animation::Interpolation::Step => {
                                if let Ok(c) = Anim2WideSteppedCurve::new(timestamps, values) {
                                    clip.add_curve_to_target(target_id, Anim2WeightsCurve(c));
                                }
                            }
                            gltf::animation::Interpolation::CubicSpline => {
                                if let Ok(c) = Anim2WideCubicCurve::new(timestamps, values) {
                                    clip.add_curve_to_target(target_id, Anim2WeightsCurve(c));
                                }
                            }
                        }
                    }
                }
            }
        }

        handles.push(clips.add(clip));
    }

    handles
}

/// Walks a spawned glTF hierarchy rooted at `root_entity` and attaches
/// `bevy_animation2` target components (`AnimationTargetId`, `AnimatedBy`, and
/// `RestPose<Transform>`) matching glTF's node path naming.
///
/// Returns the map of `(AnimationTargetId -> Entity)` that were bound.
pub fn bind_gltf_hierarchy_to_animation2(
    commands: &mut Commands,
    anim_root: Entity,
    scene_root: Entity,
    children_query: &Query<&Children>,
    names_query: &Query<&Name>,
    transforms_query: &Query<&Transform>,
) -> HashMap<Anim2TargetId, Entity> {
    let mut bound = HashMap::new();
    let mut path = Vec::new();
    bind_recursive(
        commands,
        anim_root,
        scene_root,
        &mut path,
        children_query,
        names_query,
        transforms_query,
        &mut bound,
    );
    bound
}

fn bind_recursive(
    commands: &mut Commands,
    anim_root: Entity,
    entity: Entity,
    path: &mut Vec<Name>,
    children_query: &Query<&Children>,
    names_query: &Query<&Name>,
    transforms_query: &Query<&Transform>,
    bound: &mut HashMap<Anim2TargetId, Entity>,
) {
    let pushed = if let Ok(name) = names_query.get(entity) {
        path.push(name.clone());
        let target_id = Anim2TargetId::from_names(path.iter());
        let mut ec = commands.entity(entity);
        ec.insert((target_id, Anim2AnimatedBy(anim_root)));
        if let Ok(&transform) = transforms_query.get(entity) {
            ec.insert(Anim2RestPose(transform));
        }
        bound.insert(target_id, entity);
        true
    } else {
        false
    };

    if let Ok(children) = children_query.get(entity) {
        for child in children.iter() {
            bind_recursive(
                commands,
                anim_root,
                child,
                path,
                children_query,
                names_query,
                transforms_query,
                bound,
            );
        }
    }

    if pushed {
        path.pop();
    }
}
