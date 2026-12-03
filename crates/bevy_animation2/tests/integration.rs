//! End-to-end ECS integration tests for `bevy_animation2`.

use bevy_animation2::prelude::*;
use bevy_app::{App, PostUpdate, Propagate};
use bevy_asset::{AssetPlugin, Assets};
use bevy_curve::{ConstantCurve, Interval};
use bevy_ecs::{
    hierarchy::ChildOf,
    prelude::*,
    schedule::{LogLevel, ScheduleBuildSettings},
};
use bevy_math::{Quat, Vec3};
use bevy_time::{Time, TimeUpdateStrategy, Virtual};
use bevy_transform::{components::Transform, TransformPlugin};
use core::{f32::consts::FRAC_PI_2, time::Duration};

fn make_test_app() -> App {
    let mut app = App::new();
    app.add_plugins((
        bevy_app::TaskPoolPlugin::default(),
        bevy_time::TimePlugin,
        AssetPlugin::default(),
        TransformPlugin,
        AnimationPlugin,
    ));
    app.world_mut()
        .resource_mut::<Time<Virtual>>()
        .set_max_delta(Duration::from_secs(2));
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f32(
        0.5,
    )));
    // First update initializes Time delta to 0 -> 0.5 on subsequent updates.
    app.update();
    app
}

#[test]
fn self_target_shortcut_animates_without_animated_by() {
    let mut app = make_test_app();

    let mut clip = AnimationClip::default();
    clip.add_curve(BlendableCurve::new(
        animated_field!(Transform::translation),
        BlendableKeyframeCurve::new([(0.0, Vec3::ZERO), (1.0, Vec3::new(10.0, 0.0, 0.0))]).unwrap(),
    ));
    let clip_handle = app.world_mut().resource_mut::<Assets<AnimationClip>>().add(clip);

    let entity = app
        .world_mut()
        .spawn((
            Transform::default(),
            AnimationRoot::new(),
            AnimationClipNode::new(clip_handle),
        ))
        .id();

    app.update(); // advances 0.0 -> 0.5
    let t = app.world().get::<Transform>(entity).unwrap();
    assert!((t.translation.x - 5.0).abs() < 1e-4, "got {:?}", t.translation);

    app.update(); // advances 0.5 -> 1.0 (finishes)
    let t = app.world().get::<Transform>(entity).unwrap();
    assert!((t.translation.x - 10.0).abs() < 1e-4, "got {:?}", t.translation);
    assert!(app.world().get::<AnimationFinished>(entity).is_some());
}

#[test]
fn weighted_blend_additive_and_subtractive_tree() {
    let mut app = make_test_app();
    let target_id = AnimationTargetId::from_name(&Name::new("Bone"));

    let pose_rot = Quat::from_rotation_y(FRAC_PI_2);
    let ref_rot = Quat::from_rotation_x(0.4);

    let mut pose_clip = AnimationClip::default();
    pose_clip.add_curve_to_target(
        target_id,
        BlendableCurve::new(
            animated_field!(Transform::rotation),
            ConstantCurve::new(Interval::UNIT, pose_rot),
        ),
    );
    let mut ref_clip = AnimationClip::default();
    ref_clip.add_curve_to_target(
        target_id,
        BlendableCurve::new(
            animated_field!(Transform::rotation),
            ConstantCurve::new(Interval::UNIT, ref_rot),
        ),
    );

    let (pose_handle, ref_handle) = {
        let mut clips = app.world_mut().resource_mut::<Assets<AnimationClip>>();
        (clips.add(pose_clip), clips.add(ref_clip))
    };

    // Tree: Add(ref_clip, Sub(pose_clip, ref_clip)) == pose_rot!
    let root = app
        .world_mut()
        .spawn((AnimationRoot::new(), AdditiveBlendNode))
        .id();
    let _base_ref = app
        .world_mut()
        .spawn((
            BlendChildOf(root),
            AnimationClipNode::new(ref_handle.clone()),
            RepeatAnimation::Forever,
        ))
        .id();
    let sub_node = app
        .world_mut()
        .spawn((BlendChildOf(root), SubtractiveBlendNode))
        .id();
    let _sub_a = app
        .world_mut()
        .spawn((
            BlendChildOf(sub_node),
            AnimationClipNode::new(pose_handle),
            RepeatAnimation::Forever,
        ))
        .id();
    let _sub_b = app
        .world_mut()
        .spawn((
            BlendChildOf(sub_node),
            AnimationClipNode::new(ref_handle),
            RepeatAnimation::Forever,
        ))
        .id();

    let bone = app
        .world_mut()
        .spawn((Transform::IDENTITY, target_id, AnimatedBy(root)))
        .id();

    app.update();

    let rot = app.world().get::<Transform>(bone).unwrap().rotation;
    assert!(
        rot.angle_between(pose_rot) < 1e-4,
        "expected {pose_rot:?}, got {rot:?}"
    );
}

#[test]
fn deterministic_blend_toward_rest_pose() {
    let mut app = make_test_app();
    let target_id = AnimationTargetId::from_name(&Name::new("Arm"));

    let mut clip = AnimationClip::default();
    clip.add_curve_to_target(
        target_id,
        BlendableCurve::new(
            animated_field!(Transform::translation),
            ConstantCurve::new(Interval::UNIT, Vec3::new(10.0, 0.0, 0.0)),
        ),
    );
    let handle = app.world_mut().resource_mut::<Assets<AnimationClip>>().add(clip);

    let root = app
        .world_mut()
        .spawn((AnimationRoot::new(), BlendNode::deterministic()))
        .id();
    app.world_mut().spawn((
        BlendChildOf(root),
        AnimationClipNode::new(handle),
        AnimationWeight(0.25),
        RepeatAnimation::Forever,
    ));

    let arm = app
        .world_mut()
        .spawn((
            Transform::from_xyz(0.0, 0.0, 0.0),
            RestPose(Transform::from_xyz(2.0, 0.0, 0.0)),
            target_id,
            AnimatedBy(root),
        ))
        .id();

    app.update();

    // 25% of 10.0 + 75% of rest 2.0 = 2.5 + 1.5 = 4.0
    let x = app.world().get::<Transform>(arm).unwrap().translation.x;
    assert!((x - 4.0).abs() < 1e-4, "expected 4.0, got {x}");
}

#[test]
fn opt_in_animation_pose_allows_stage4_modifier_and_preserves_unanimated_fields() {
    let mut app = make_test_app();

    // Stage 4 modifier doubles X translation inside opt-in AnimationPose<Transform>.
    app.add_systems(
        PostUpdate,
        (|mut poses: Query<&mut AnimationPose<Transform>>| {
            for mut pose in &mut poses {
                if pose.is_dirty() {
                    pose.value.translation.x *= 2.0;
                }
            }
        })
        .in_set(AnimationStage::PostProcessPose),
    );

    let mut clip = AnimationClip::default();
    clip.add_curve(BlendableCurve::new(
        animated_field!(Transform::translation.x),
        ConstantCurve::new(Interval::UNIT, 3.0_f32),
    ));
    let handle = app.world_mut().resource_mut::<Assets<AnimationClip>>().add(clip);

    let entity = app
        .world_mut()
        .spawn((
            Transform::from_xyz(0.0, 7.0, 9.0),
            AnimationPose::<Transform>::default(),
            AnimationRoot::new(),
            AnimationClipNode::new(handle),
            RepeatAnimation::Forever,
        ))
        .id();

    app.update();

    let t = app.world().get::<Transform>(entity).unwrap();
    assert!((t.translation.x - 6.0).abs() < 1e-4, "got {}", t.translation.x);
    assert!((t.translation.y - 7.0).abs() < 1e-4);
    assert!((t.translation.z - 9.0).abs() < 1e-4);
}

#[test]
fn runtime_weight_and_mask_changes_do_not_recompile_graph() {
    let mut app = make_test_app();
    let target_a = AnimationTargetId::from_name(&Name::new("A"));
    let target_b = AnimationTargetId::from_name(&Name::new("B"));

    let mut clip_a = AnimationClip::default();
    clip_a.add_curve_to_target(
        target_a,
        BlendableCurve::new(
            animated_field!(Transform::translation),
            ConstantCurve::new(Interval::UNIT, Vec3::X),
        ),
    );
    let mut clip_b = AnimationClip::default();
    clip_b.add_curve_to_target(
        target_b,
        BlendableCurve::new(
            animated_field!(Transform::translation),
            ConstantCurve::new(Interval::UNIT, Vec3::Y),
        ),
    );

    let (handle_a, handle_b) = {
        let mut clips = app.world_mut().resource_mut::<Assets<AnimationClip>>();
        (clips.add(clip_a), clips.add(clip_b))
    };

    let root = app
        .world_mut()
        .spawn((AnimationRoot::new(), BlendNode::new()))
        .id();
    let child_a = app
        .world_mut()
        .spawn((
            BlendChildOf(root),
            AnimationClipNode::new(handle_a),
            RepeatAnimation::Forever,
        ))
        .id();
    let child_b = app
        .world_mut()
        .spawn((
            BlendChildOf(root),
            AnimationClipNode::new(handle_b),
            RepeatAnimation::Forever,
        ))
        .id();

    app.update();

    let compiled = app.world().get::<CompiledBlendGraph>(root).unwrap();
    let gen_after_init = compiled.compile_generation();
    assert!(gen_after_init >= 1);

    // Subgraph pruning: target_a only includes root + child_a (not child_b).
    let sub_a = compiled.target_subgraph(target_a).unwrap();
    let nodes_a: Vec<Entity> = sub_a.node_entities().collect();
    assert!(nodes_a.contains(&root));
    assert!(nodes_a.contains(&child_a));
    assert!(!nodes_a.contains(&child_b));

    // Mutate runtime weight and mask: compile generation MUST NOT increase.
    app.world_mut().get_mut::<AnimationWeight>(child_a).unwrap().0 = 0.5;
    app.world_mut()
        .entity_mut(child_a)
        .insert(AnimationMask::excluding([MaskGroup(0)]));
    app.update();

    let gen_after_runtime = app
        .world()
        .get::<CompiledBlendGraph>(root)
        .unwrap()
        .compile_generation();
    assert_eq!(gen_after_init, gen_after_runtime);

    // Structural edit (despawn child_b) MUST trigger recompile.
    app.world_mut().despawn(child_b);
    app.update();

    let gen_after_topology = app
        .world()
        .get::<CompiledBlendGraph>(root)
        .unwrap()
        .compile_generation();
    assert!(gen_after_topology > gen_after_runtime);
}

#[test]
fn mask_propagation_and_property_filter() {
    let mut app = make_test_app();
    let group_arm = MaskGroup(0);
    let shoulder_id = AnimationTargetId::from_name(&Name::new("Shoulder"));
    let hand_id = AnimationTargetId::from_name(&Name::new("Hand"));

    let mut clip = AnimationClip::default();
    for id in [shoulder_id, hand_id] {
        clip.add_curve_to_target(
            id,
            BlendableCurve::new(
                animated_field!(Transform::translation),
                ConstantCurve::new(Interval::UNIT, Vec3::new(9.0, 0.0, 0.0)),
            ),
        );
        clip.add_curve_to_target(
            id,
            BlendableCurve::new(
                animated_field!(Transform::scale),
                ConstantCurve::new(Interval::UNIT, Vec3::splat(3.0)),
            ),
        );
    }
    let handle = app.world_mut().resource_mut::<Assets<AnimationClip>>().add(clip);

    // Mask out translation on root via PropertyFilter, and mask out group_arm via AnimationMask.
    let root = app
        .world_mut()
        .spawn((
            AnimationRoot::new(),
            AnimationClipNode::new(handle),
            PropertyFilter::Exclude(vec![animated_field!(Transform::translation).property_id()]),
            RepeatAnimation::Forever,
        ))
        .id();

    let shoulder = app
        .world_mut()
        .spawn((
            Transform::IDENTITY,
            shoulder_id,
            AnimatedBy(root),
            Propagate(AnimationMaskGroups::from_group(group_arm)),
        ))
        .id();
    let hand = app
        .world_mut()
        .spawn((
            Transform::IDENTITY,
            hand_id,
            AnimatedBy(root),
            ChildOf(shoulder),
        ))
        .id();

    // First update propagates AnimationMaskGroups down ChildOf and evaluates clip.
    app.update();
    // PropertyFilter blocked translation, allowed scale.
    assert_eq!(app.world().get::<Transform>(hand).unwrap().translation, Vec3::ZERO);
    assert_eq!(app.world().get::<Transform>(hand).unwrap().scale, Vec3::splat(3.0));

    // Now exclude group_arm on the clip node and reset hand scale; hand must NOT be re-animated.
    app.world_mut()
        .entity_mut(root)
        .insert(AnimationMask::excluding([group_arm]));
    app.world_mut().get_mut::<Transform>(hand).unwrap().scale = Vec3::ONE;
    app.update();
    assert_eq!(app.world().get::<Transform>(hand).unwrap().scale, Vec3::ONE);
}

#[test]
fn concurrent_per_blend_node_transitions() {
    let mut app = make_test_app();
    let upper_id = AnimationTargetId::from_name(&Name::new("Upper"));
    let lower_id = AnimationTargetId::from_name(&Name::new("Lower"));

    let make_const_clip = |clips: &mut Assets<AnimationClip>, id: AnimationTargetId, x: f32| {
        let mut c = AnimationClip::default();
        c.add_curve_to_target(
            id,
            BlendableCurve::new(
                animated_field!(Transform::translation),
                ConstantCurve::new(Interval::UNIT, Vec3::new(x, 0.0, 0.0)),
            ),
        );
        clips.add(c)
    };

    let (u1, u2, l1, l2) = {
        let mut clips = app.world_mut().resource_mut::<Assets<AnimationClip>>();
        (
            make_const_clip(&mut clips, upper_id, 0.0),
            make_const_clip(&mut clips, upper_id, 10.0),
            make_const_clip(&mut clips, lower_id, 0.0),
            make_const_clip(&mut clips, lower_id, 20.0),
        )
    };

    let root = app
        .world_mut()
        .spawn((AnimationRoot::new(), BlendNode::new()))
        .id();
    let upper_blend = app
        .world_mut()
        .spawn((BlendChildOf(root), BlendNode::new()))
        .id();
    let lower_blend = app
        .world_mut()
        .spawn((BlendChildOf(root), BlendNode::new()))
        .id();

    let upper_c1 = app
        .world_mut()
        .spawn((
            BlendChildOf(upper_blend),
            AnimationClipNode::new(u1),
            AnimationWeight(0.0),
            AnimationPaused,
            RepeatAnimation::Forever,
        ))
        .id();
    let upper_c2 = app
        .world_mut()
        .spawn((
            BlendChildOf(upper_blend),
            AnimationClipNode::new(u2),
            AnimationWeight(0.0),
            AnimationPaused,
            RepeatAnimation::Forever,
        ))
        .id();
    let lower_c1 = app
        .world_mut()
        .spawn((
            BlendChildOf(lower_blend),
            AnimationClipNode::new(l1),
            AnimationWeight(0.0),
            AnimationPaused,
            RepeatAnimation::Forever,
        ))
        .id();
    let lower_c2 = app
        .world_mut()
        .spawn((
            BlendChildOf(lower_blend),
            AnimationClipNode::new(l2),
            AnimationWeight(0.0),
            AnimationPaused,
            RepeatAnimation::Forever,
        ))
        .id();

    let upper_bone = app
        .world_mut()
        .spawn((Transform::IDENTITY, upper_id, AnimatedBy(root)))
        .id();
    let lower_bone = app
        .world_mut()
        .spawn((Transform::IDENTITY, lower_id, AnimatedBy(root)))
        .id();

    // Start c1 instantly on both layers.
    app.world_mut().trigger(PlayTransition::new(
        upper_blend,
        upper_c1,
        Duration::ZERO,
    ));
    app.world_mut().trigger(PlayTransition::new(
        lower_blend,
        lower_c1,
        Duration::ZERO,
    ));
    app.update();
    assert_eq!(app.world().get::<Transform>(upper_bone).unwrap().translation.x, 0.0);
    assert_eq!(app.world().get::<Transform>(lower_bone).unwrap().translation.x, 0.0);

    // Cross-fade upper over 1.0s (halfway after 0.5s tick -> 5.0), lower instantly -> 20.0.
    app.world_mut().trigger(PlayTransition::new(
        upper_blend,
        upper_c2,
        Duration::from_secs(1),
    ));
    app.world_mut().trigger(PlayTransition::new(
        lower_blend,
        lower_c2,
        Duration::ZERO,
    ));
    app.update();

    let ux = app.world().get::<Transform>(upper_bone).unwrap().translation.x;
    let lx = app.world().get::<Transform>(lower_bone).unwrap().translation.x;
    assert!((ux - 5.0).abs() < 1e-4, "expected 5.0, got {ux}");
    assert!((lx - 20.0).abs() < 1e-4, "expected 20.0, got {lx}");

    // Another 0.5s completes upper transition -> 10.0 and pauses upper_c1.
    app.update();
    let ux = app.world().get::<Transform>(upper_bone).unwrap().translation.x;
    assert!((ux - 10.0).abs() < 1e-4, "expected 10.0, got {ux}");
    assert!(app.world().get::<AnimationPaused>(upper_c1).is_some());
}

#[test]
fn timeline_and_lifecycle_entity_events() {
    #[derive(Clone)]
    struct Step(&'static str);

    #[derive(Resource, Default)]
    struct Log {
        steps: Vec<(&'static str, f32, f32)>,
        started: u32,
        looped: u32,
        finished: u32,
    }

    let mut app = make_test_app();
    app.init_resource::<Log>();
    app.add_observer(|ev: On<AnimationEvent<Step>>, mut log: ResMut<Log>| {
        log.steps.push((ev.event.0, ev.time, ev.weight));
    });
    app.add_observer(|_ev: On<AnimationStarted>, mut log: ResMut<Log>| {
        log.started += 1;
    });
    app.add_observer(|_ev: On<AnimationLooped>, mut log: ResMut<Log>| {
        log.looped += 1;
    });
    app.add_observer(|_ev: On<AnimationFinishedEvent>, mut log: ResMut<Log>| {
        log.finished += 1;
    });

    let foot_id = AnimationTargetId::from_name(&Name::new("Foot"));
    let mut clip = AnimationClip::default();
    clip.set_duration(1.0);
    clip.add_event(0.25, Step("root"));
    clip.add_event_to_target(foot_id, 0.75, Step("foot"));
    let handle = app.world_mut().resource_mut::<Assets<AnimationClip>>().add(clip);

    let root = app
        .world_mut()
        .spawn((
            AnimationRoot::new(),
            AnimationClipNode::new(handle),
            RepeatAnimation::Count(2),
            AnimationWeight(0.8),
        ))
        .id();
    app.world_mut().spawn((foot_id, AnimatedBy(root)));

    app.update(); // 0.0 -> 0.5: started, root@0.25
    app.update(); // 0.5 -> 1.0 (loops): foot@0.75, looped
    app.update(); // 0.0 -> 0.5: root@0.25
    app.update(); // 0.5 -> 1.0 (finishes): foot@0.75, finished

    let log = app.world().resource::<Log>();
    assert_eq!(log.started, 1);
    assert_eq!(log.looped, 1);
    assert_eq!(log.finished, 1);
    assert_eq!(log.steps.len(), 4);
    assert_eq!(log.steps[0], ("root", 0.25, 0.8));
    assert_eq!(log.steps[1], ("foot", 0.75, 0.8));
    assert_eq!(log.steps[2], ("root", 0.25, 0.8));
    assert_eq!(log.steps[3], ("foot", 0.75, 0.8));
}

#[test]
fn custom_component_discrete_curve_and_zero_schedule_ambiguities() {
    #[derive(Component, Clone, Default, Debug, PartialEq)]
    struct CustomState {
        energy: f32,
        active: bool,
    }

    let mut app = make_test_app();
    app.register_animated_component::<CustomState>();

    // Enable strict ambiguity detection on PostUpdate to verify we never need
    // `ambiguous_with_all()`.
    app.edit_schedule(PostUpdate, |schedule| {
        schedule.set_build_settings(ScheduleBuildSettings {
            ambiguity_detection: LogLevel::Error,
            ..Default::default()
        });
    });

    let mut clip = AnimationClip::default();
    clip.add_curve(BlendableCurve::new(
        animated_field!(CustomState::energy),
        BlendableKeyframeCurve::new([(0.0, 0.0_f32), (1.0, 100.0_f32)]).unwrap(),
    ));
    clip.add_curve(DiscreteCurve::new(
        animated_field!(CustomState::active),
        SteppedKeyframeCurve::new([(0.0, false), (0.4, true), (1.0, true)]).unwrap(),
    ));
    let handle = app.world_mut().resource_mut::<Assets<AnimationClip>>().add(clip);

    let entity = app
        .world_mut()
        .spawn((
            CustomState::default(),
            AnimationRoot::new(),
            AnimationClipNode::new(handle),
        ))
        .id();

    app.update(); // 0.0 -> 0.5
    let state = app.world().get::<CustomState>(entity).unwrap();
    assert!((state.energy - 50.0).abs() < 1e-4);
    assert!(state.active);
}

#[test]
fn manual_and_fixed_schedule_roots() {
    let mut app = make_test_app();
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f32(
        0.25,
    )));

    let mut clip = AnimationClip::default();
    clip.add_curve(BlendableCurve::new(
        animated_field!(Transform::translation.x),
        BlendableKeyframeCurve::new([(0.0, 0.0_f32), (1.0, 4.0_f32)]).unwrap(),
    ));
    let handle = app.world_mut().resource_mut::<Assets<AnimationClip>>().add(clip);

    let manual_entity = app
        .world_mut()
        .spawn((
            Transform::IDENTITY,
            AnimationRoot::manual(),
            AnimationAdvance(0.0),
            AnimationClipNode::new(handle.clone()),
        ))
        .id();

    // Update without manual advance -> stays at 0.0
    app.update();
    assert_eq!(app.world().get::<Transform>(manual_entity).unwrap().translation.x, 0.0);

    // Manually advance by 0.5s -> moves to 2.0 and resets AnimationAdvance to 0.0
    app.world_mut().get_mut::<AnimationAdvance>(manual_entity).unwrap().0 = 0.5;
    app.update();
    assert!((app.world().get::<Transform>(manual_entity).unwrap().translation.x - 2.0).abs() < 1e-4);
    assert_eq!(app.world().get::<AnimationAdvance>(manual_entity).unwrap().0, 0.0);

    // FixedPostUpdate root advances only when FixedPostUpdate runs.
    let fixed_entity = app
        .world_mut()
        .spawn((
            Transform::IDENTITY,
            AnimationRoot::fixed(),
            AnimationClipNode::new(handle),
        ))
        .id();
    app.update();
    assert!(app.world().get::<Transform>(fixed_entity).unwrap().translation.x > 0.0);
}

#[cfg(feature = "bevy_mesh")]
#[test]
fn morph_weights_blending() {
    use bevy_mesh::morph::MorphWeights;

    let mut app = make_test_app();
    let mut clip_a = AnimationClip::default();
    clip_a.add_curve(WeightsCurve(
        WideLinearKeyframeCurve::new([0.0, 1.0], [0.0, 1.0, 1.0, 0.0]).unwrap(),
    ));
    let mut clip_b = AnimationClip::default();
    clip_b.add_curve(WeightsCurve(
        WideLinearKeyframeCurve::new([0.0, 1.0], [0.5, 0.5, 0.5, 0.5]).unwrap(),
    ));

    let (ha, hb) = {
        let mut clips = app.world_mut().resource_mut::<Assets<AnimationClip>>();
        (clips.add(clip_a), clips.add(clip_b))
    };

    let root = app
        .world_mut()
        .spawn((
            MorphWeights::new(vec![0.0, 0.0], None).unwrap(),
            AnimationRoot::new(),
            BlendNode::new(),
        ))
        .id();
    app.world_mut().spawn((
        BlendChildOf(root),
        AnimationClipNode::new(ha),
        AnimationWeight(1.0),
    ));
    app.world_mut().spawn((
        BlendChildOf(root),
        AnimationClipNode::new(hb),
        AnimationWeight(1.0),
    ));

    app.update(); // t = 0.5 -> clip_a = [0.5, 0.5], clip_b = [0.5, 0.5] -> avg = [0.5, 0.5]
    let weights = app.world().get::<MorphWeights>(root).unwrap().weights();
    assert!((weights[0] - 0.5).abs() < 1e-4);
    assert!((weights[1] - 0.5).abs() < 1e-4);
}
