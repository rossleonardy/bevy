//! Side-by-side `bevy_animation2` equivalent of `examples/animation/morph_targets.rs`.
//!
//! Plays a morph target animation from `MorphStressTest.gltf` using `bevy_animation2`
//! and the standalone `helpers/gltf_bridge.rs` (zero edits to `bevy_gltf`).

use std::f32::consts::PI;

use bevy::{prelude::*, world_serialization::WorldInstanceReady};
use bevy_animation2::{
    clip::AnimationClip as Anim2Clip,
    graph::{AnimationClipNode, AnimationRoot},
    playback::RepeatAnimation as Anim2Repeat,
    AnimationPlugin as Animation2Plugin,
};

#[path = "helpers/gltf_bridge.rs"]
mod gltf_bridge;

const GLTF_PATH: &str = "models/animated/MorphStressTest.gltf";

#[derive(Component)]
struct AnimationToPlay(Handle<Anim2Clip>);

fn main() {
    App::new()
        .add_plugins((DefaultPlugins, Animation2Plugin))
        .insert_resource(GlobalAmbientLight {
            brightness: 150.0,
            ..default()
        })
        .add_systems(Startup, setup)
        .add_systems(Update, name_morphs)
        .run();
}

fn setup(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    mut clips: ResMut<Assets<Anim2Clip>>,
) {
    let loaded = gltf_bridge::load_gltf_clips(GLTF_PATH, &mut clips);
    let clip_handle = loaded[2].clone();

    commands
        .spawn((
            AnimationToPlay(clip_handle),
            WorldAssetRoot(asset_server.load(GltfAssetLabel::Scene(0).from_asset(GLTF_PATH))),
        ))
        .observe(play_animation_when_ready);

    commands.spawn((
        DirectionalLight::default(),
        Transform::from_rotation(Quat::from_rotation_z(PI / 2.0)),
    ));

    commands.spawn((
        Camera3d::default(),
        Transform::from_xyz(3.0, 2.1, 10.2).looking_at(Vec3::ZERO, Vec3::Y),
    ));
}

fn play_animation_when_ready(
    scene_ready: On<WorldInstanceReady>,
    mut commands: Commands,
    animations_to_play: Query<&AnimationToPlay>,
    children: Query<&Children>,
    names: Query<&Name>,
    transforms: Query<&Transform>,
) {
    let Ok(anim) = animations_to_play.get(scene_ready.entity) else {
        return;
    };

    let anim_root = commands
        .spawn((
            AnimationRoot::new(),
            AnimationClipNode::new(anim.0.clone()),
            Anim2Repeat::Forever,
        ))
        .id();

    gltf_bridge::bind_gltf_hierarchy_to_animation2(
        &mut commands,
        anim_root,
        scene_ready.entity,
        &children,
        &names,
        &transforms,
    );
}

fn name_morphs(
    asset_server: Res<AssetServer>,
    mut events: MessageReader<AssetEvent<Mesh>>,
    meshes: Res<Assets<Mesh>>,
) {
    for event in events.read() {
        if let AssetEvent::<Mesh>::Added { id } = event
            && let Some(path) = asset_server.get_path(*id)
            && let Some(mesh) = meshes.get(*id)
            && let Some(names) = mesh.morph_target_names()
        {
            info!("Morph target names for {path:?}:");
            for name in names {
                info!("  {name}");
            }
        }
    }
}
