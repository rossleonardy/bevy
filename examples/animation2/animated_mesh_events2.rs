//! Side-by-side `bevy_animation2` equivalent of `examples/animation/animated_mesh_events.rs`.
//!
//! Uses `Fox.glb` via the standalone `helpers/gltf_bridge.rs` (zero edits to `bevy_gltf`),
//! native `AnimationEvent<Step>`, and per-blend-node `PlayTransition`.

use std::{f32::consts::PI, time::Duration};

use bevy::{
    light::CascadeShadowConfigBuilder, prelude::*, world_serialization::WorldInstanceReady,
};
use bevy_animation2::{
    clip::AnimationClip as Anim2Clip,
    event::AnimationEvent as Anim2Event,
    graph::{AnimationClipNode, AnimationRoot, BlendChildOf, BlendNode},
    playback::RepeatAnimation as Anim2Repeat,
    target::AnimationTargetId as Anim2TargetId,
    transition::PlayTransition,
    AnimationPlugin as Animation2Plugin,
};
use chacha20::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

#[path = "helpers/gltf_bridge.rs"]
mod gltf_bridge;

const FOX_PATH: &str = "models/animated/Fox.glb";

fn main() {
    App::new()
        .insert_resource(GlobalAmbientLight {
            color: Color::WHITE,
            brightness: 2000.,
            ..default()
        })
        .add_plugins((DefaultPlugins, Animation2Plugin))
        .init_resource::<ParticleAssets>()
        .init_resource::<FoxFeetTargets>()
        .add_systems(Startup, setup)
        .add_systems(Update, simulate_particles)
        .add_observer(observe_on_step)
        .run();
}

#[derive(Resource)]
struct SeededRng(ChaCha8Rng);

#[derive(Resource)]
struct RunClip(Handle<Anim2Clip>);

#[derive(Clone)]
struct Step;

fn observe_on_step(
    step: On<Anim2Event<Step>>,
    particle: Res<ParticleAssets>,
    mut commands: Commands,
    transforms: Query<&GlobalTransform>,
    mut seeded_rng: ResMut<SeededRng>,
) -> Result {
    let translation = transforms.get(step.entity)?.translation();
    for _ in 0..14 {
        let horizontal = seeded_rng.0.random::<Dir2>() * seeded_rng.0.random_range(8.0..12.0);
        let vertical = seeded_rng.0.random_range(0.0..4.0);
        let size = seeded_rng.0.random_range(0.2..1.0);

        commands.spawn((
            Particle {
                lifetime_timer: Timer::from_seconds(
                    seeded_rng.0.random_range(0.2..0.6),
                    TimerMode::Once,
                ),
                size,
                velocity: Vec3::new(horizontal.x, vertical, horizontal.y) * 10.0,
            },
            Mesh3d(particle.mesh.clone()),
            MeshMaterial3d(particle.material.clone()),
            Transform {
                translation,
                scale: Vec3::splat(size),
                ..Default::default()
            },
        ));
    }
    Ok(())
}

fn setup(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut clips: ResMut<Assets<Anim2Clip>>,
    feet: Res<FoxFeetTargets>,
) {
    let mut fox_clips = gltf_bridge::load_gltf_clips(FOX_PATH, &mut clips);
    let run_handle = fox_clips.swap_remove(2);

    // Attach footstep events directly to the loaded `bevy_animation2` clip.
    if let Some(mut running) = clips.get_mut(&run_handle) {
        running.add_event_to_target(feet.front_left, 0.625, Step);
        running.add_event_to_target(feet.front_right, 0.5, Step);
        running.add_event_to_target(feet.back_left, 0.0, Step);
        running.add_event_to_target(feet.back_right, 0.125, Step);
    }
    commands.insert_resource(RunClip(run_handle));

    commands.spawn((
        Camera3d::default(),
        Transform::from_xyz(100.0, 100.0, 150.0).looking_at(Vec3::new(0.0, 20.0, 0.0), Vec3::Y),
    ));

    commands.spawn((
        Mesh3d(meshes.add(Plane3d::default().mesh().size(500000.0, 500000.0))),
        MeshMaterial3d(materials.add(Color::srgb(0.3, 0.5, 0.3))),
    ));

    commands.spawn((
        Transform::from_rotation(Quat::from_euler(EulerRot::ZYX, 0.0, 1.0, -PI / 4.)),
        DirectionalLight {
            shadow_maps_enabled: true,
            ..default()
        },
        CascadeShadowConfigBuilder {
            first_cascade_far_bound: 200.0,
            maximum_distance: 400.0,
            ..default()
        }
        .build(),
    ));

    commands
        .spawn(WorldAssetRoot(
            asset_server.load(GltfAssetLabel::Scene(0).from_asset(FOX_PATH)),
        ))
        .observe(on_fox_ready);

    commands.insert_resource(SeededRng(ChaCha8Rng::seed_from_u64(19878367467712)));
}

fn on_fox_ready(
    ready: On<WorldInstanceReady>,
    mut commands: Commands,
    run_clip: Res<RunClip>,
    children: Query<&Children>,
    names: Query<&Name>,
    transforms: Query<&Transform>,
) {
    let scene_entity = ready.entity;
    let anim_root = commands.spawn((AnimationRoot::new(), BlendNode::new())).id();
    let run_node = commands
        .spawn((
            BlendChildOf(anim_root),
            AnimationClipNode::new(run_clip.0.clone()),
            Anim2Repeat::Forever,
        ))
        .id();

    gltf_bridge::bind_gltf_hierarchy_to_animation2(
        &mut commands,
        anim_root,
        scene_entity,
        &children,
        &names,
        &transforms,
    );

    commands.trigger(PlayTransition::new(anim_root, run_node, Duration::ZERO));
}

fn simulate_particles(
    mut commands: Commands,
    mut query: Query<(Entity, &mut Transform, &mut Particle)>,
    time: Res<Time>,
) {
    for (entity, mut transform, mut particle) in &mut query {
        if particle.lifetime_timer.tick(time.delta()).just_finished() {
            commands.entity(entity).despawn();
        } else {
            transform.translation += particle.velocity * time.delta_secs();
            transform.scale =
                Vec3::splat(particle.size.lerp(0.0, particle.lifetime_timer.fraction()));
        }
    }
}

#[derive(Component)]
struct Particle {
    lifetime_timer: Timer,
    size: f32,
    velocity: Vec3,
}

#[derive(Resource)]
struct ParticleAssets {
    mesh: Handle<Mesh>,
    material: Handle<StandardMaterial>,
}

impl FromWorld for ParticleAssets {
    fn from_world(world: &mut World) -> Self {
        Self {
            mesh: world
                .resource_mut::<Assets<Mesh>>()
                .add(Sphere::new(10.0).mesh().ico(0).unwrap()),
            material: world
                .resource_mut::<Assets<StandardMaterial>>()
                .add(StandardMaterial {
                    base_color: Color::srgb(0.85, 0.85, 0.85),
                    ..default()
                }),
        }
    }
}

#[derive(Resource)]
struct FoxFeetTargets {
    front_right: Anim2TargetId,
    front_left: Anim2TargetId,
    back_left: Anim2TargetId,
    back_right: Anim2TargetId,
}

impl Default for FoxFeetTargets {
    fn default() -> Self {
        let base = ["root", "_rootJoint", "b_Root_00", "b_Hip_01"];
        let front = ["b_Spine01_02", "b_Spine02_03"];
        Self {
            front_right: Anim2TargetId::from_iter(base.into_iter().chain(front).chain([
                "b_RightUpperArm_06",
                "b_RightForeArm_07",
                "b_RightHand_08",
            ])),
            front_left: Anim2TargetId::from_iter(base.into_iter().chain(front).chain([
                "b_LeftUpperArm_09",
                "b_LeftForeArm_010",
                "b_LeftHand_011",
            ])),
            back_left: Anim2TargetId::from_iter(base.into_iter().chain([
                "b_LeftLeg01_015",
                "b_LeftLeg02_016",
                "b_LeftFoot01_017",
                "b_LeftFoot02_018",
            ])),
            back_right: Anim2TargetId::from_iter(base.into_iter().chain([
                "b_RightLeg01_019",
                "b_RightLeg02_020",
                "b_RightFoot01_021",
                "b_RightFoot02_022",
            ])),
        }
    }
}
