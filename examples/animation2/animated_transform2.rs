//! Side-by-side `bevy_animation2` equivalent of `examples/animation/animated_transform.rs`.
//!
//! Creates and plays a hierarchical animation operating on [`Transform`] without
//! any `BlendGraph` asset or `AnimationPlayer`.

use std::f32::consts::PI;

use bevy::prelude::*;
use bevy_animation2::{
    animated_field,
    clip::AnimationClip as Anim2Clip,
    curve::BlendableCurve as Anim2BlendableCurve,
    graph::{AnimationClipNode, AnimationRoot},
    playback::RepeatAnimation as Anim2Repeat,
    target::{AnimatedBy as Anim2AnimatedBy, AnimationTargetId as Anim2TargetId},
    AnimationPlugin as Animation2Plugin,
};

fn main() {
    App::new()
        .add_plugins((DefaultPlugins, Animation2Plugin))
        .insert_resource(GlobalAmbientLight {
            color: Color::WHITE,
            brightness: 150.0,
            ..default()
        })
        .add_systems(Startup, setup)
        .run();
}

fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut clips: ResMut<Assets<Anim2Clip>>,
) {
    // Camera
    commands.spawn((
        Camera3d::default(),
        Transform::from_xyz(-2.0, 2.5, 5.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Light
    commands.spawn((
        PointLight {
            intensity: 500_000.0,
            ..default()
        },
        Transform::from_xyz(0.0, 2.5, 0.0),
    ));

    let planet = Name::new("planet");
    let orbit_controller = Name::new("orbit_controller");
    let satellite = Name::new("satellite");

    let planet_id = Anim2TargetId::from_name(&planet);
    let orbit_id = Anim2TargetId::from_names([planet.clone(), orbit_controller.clone()].iter());
    let satellite_id = Anim2TargetId::from_names(
        [planet.clone(), orbit_controller.clone(), satellite.clone()].iter(),
    );

    let mut clip = Anim2Clip::default();
    clip.add_curve_to_target(
        planet_id,
        Anim2BlendableCurve::new(
            animated_field!(Transform::translation),
            UnevenSampleAutoCurve::new([0.0, 1.0, 2.0, 3.0, 4.0].into_iter().zip([
                Vec3::new(1.0, 0.0, 1.0),
                Vec3::new(-1.0, 0.0, 1.0),
                Vec3::new(-1.0, 0.0, -1.0),
                Vec3::new(1.0, 0.0, -1.0),
                Vec3::new(1.0, 0.0, 1.0),
            ]))
            .expect("valid translation samples"),
        ),
    );
    clip.add_curve_to_target(
        orbit_id,
        Anim2BlendableCurve::new(
            animated_field!(Transform::rotation),
            UnevenSampleAutoCurve::new([0.0, 1.0, 2.0, 3.0, 4.0].into_iter().zip([
                Quat::IDENTITY,
                Quat::from_axis_angle(Vec3::Y, PI / 2.),
                Quat::from_axis_angle(Vec3::Y, PI),
                Quat::from_axis_angle(Vec3::Y, PI * 1.5),
                Quat::IDENTITY,
            ]))
            .expect("valid rotation samples"),
        ),
    );
    clip.add_curve_to_target(
        satellite_id,
        Anim2BlendableCurve::new(
            animated_field!(Transform::scale),
            UnevenSampleAutoCurve::new(
                [0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0]
                    .into_iter()
                    .zip([
                        Vec3::splat(0.8),
                        Vec3::splat(1.2),
                        Vec3::splat(0.8),
                        Vec3::splat(1.2),
                        Vec3::splat(0.8),
                        Vec3::splat(1.2),
                        Vec3::splat(0.8),
                        Vec3::splat(1.2),
                        Vec3::splat(0.8),
                    ]),
            )
            .expect("valid scale samples"),
        ),
    );
    clip.add_curve_to_target(
        satellite_id,
        Anim2BlendableCurve::new(
            animated_field!(Transform::rotation),
            UnevenSampleAutoCurve::new([0.0, 1.0, 2.0, 3.0, 4.0].into_iter().zip([
                Quat::IDENTITY,
                Quat::from_axis_angle(Vec3::Y, PI / 2.),
                Quat::from_axis_angle(Vec3::Y, PI),
                Quat::from_axis_angle(Vec3::Y, PI * 1.5),
                Quat::IDENTITY,
            ]))
            .expect("valid rotation samples"),
        ),
    );

    let clip_handle = clips.add(clip);

    // No BlendGraph asset or AnimationPlayer needed: spawn AnimationRoot + AnimationClipNode directly.
    let planet_entity = commands
        .spawn((
            Mesh3d(meshes.add(Sphere::default())),
            MeshMaterial3d(materials.add(Color::srgb(0.8, 0.7, 0.6))),
            planet,
            AnimationRoot::new(),
            AnimationClipNode::new(clip_handle),
            Anim2Repeat::Forever,
        ))
        .id();

    commands.entity(planet_entity).insert((
        planet_id,
        Anim2AnimatedBy(planet_entity),
        children![(
            Transform::default(),
            Visibility::default(),
            orbit_controller,
            orbit_id,
            Anim2AnimatedBy(planet_entity),
            children![(
                Mesh3d(meshes.add(Cuboid::new(0.5, 0.5, 0.5))),
                MeshMaterial3d(materials.add(Color::srgb(0.3, 0.9, 0.3))),
                Transform::from_xyz(1.5, 0.0, 0.0),
                satellite_id,
                Anim2AnimatedBy(planet_entity),
                satellite,
            )],
        )],
    ));
}
