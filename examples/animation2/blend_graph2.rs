//! Side-by-side `bevy_animation2` equivalent of `examples/animation/blend_graph.rs`.
//!
//! Spawns a 3-clip (`Idle`, `Walk`, `Run`) ECS blend tree for `Fox.glb` using
//! `BlendChildOf` relationships and unified `AnimationWeight` components:
//!
//! ```text
//! Root (AnimationRoot + BlendNode)
//!  ├── Idle (AnimationClipNode)
//!  └── SubBlend (BlendNode, weight 0.5)
//!       ├── Walk (AnimationClipNode)
//!       └── Run  (AnimationClipNode)
//! ```
//!
//! Controls:
//! - `Q`/`A`: increase/decrease `Idle` weight
//! - `W`/`S`: increase/decrease `Walk` weight
//! - `E`/`D`: increase/decrease `Run` weight
//! - `R`: reset all weights to 1.0

use bevy::{
    color::palettes::basic::WHITE, prelude::*, world_serialization::WorldInstanceReady,
};
use bevy_animation2::{
    clip::AnimationClip as Anim2Clip,
    graph::{
        AnimationClipNode, AnimationRoot, AnimationWeight, BlendChildOf, BlendNode,
        CompiledBlendGraph,
    },
    playback::RepeatAnimation as Anim2Repeat,
    AnimationPlugin as Animation2Plugin,
};

#[path = "helpers/gltf_bridge.rs"]
mod gltf_bridge;

const FOX_PATH: &str = "models/animated/Fox.glb";

#[derive(Resource)]
struct FoxClips([Handle<Anim2Clip>; 3]);

#[derive(Resource)]
struct FoxBlendNodes {
    root: Entity,
    idle: Entity,
    walk: Entity,
    run: Entity,
}

#[derive(Component)]
struct HudText;

fn main() {
    App::new()
        .add_plugins((
            DefaultPlugins.set(WindowPlugin {
                primary_window: Some(Window {
                    title: "Bevy Animation2 Blend Tree Example".into(),
                    ..default()
                }),
                ..default()
            }),
            Animation2Plugin,
        ))
        .insert_resource(GlobalAmbientLight {
            color: WHITE.into(),
            brightness: 100.0,
            ..default()
        })
        .add_systems(Startup, setup)
        .add_systems(Update, (control_weights, update_hud))
        .run();
}

fn setup(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut clips: ResMut<Assets<Anim2Clip>>,
) {
    let loaded = gltf_bridge::load_gltf_clips(FOX_PATH, &mut clips);
    commands.insert_resource(FoxClips([
        loaded[0].clone(),
        loaded[1].clone(),
        loaded[2].clone(),
    ]));

    commands.spawn((
        Camera3d::default(),
        Transform::from_xyz(-15.0, 10.0, 20.0).looking_at(Vec3::new(0., 1., 0.), Vec3::Y),
    ));

    commands.spawn((
        PointLight {
            intensity: 10_000_000.0,
            shadow_maps_enabled: true,
            ..default()
        },
        Transform::from_xyz(-4.0, 8.0, 13.0),
    ));

    commands.spawn((
        Mesh3d(meshes.add(Circle::new(7.0))),
        MeshMaterial3d(materials.add(Color::srgb(0.3, 0.5, 0.3))),
        Transform::from_rotation(Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2)),
    ));

    commands
        .spawn((
            WorldAssetRoot(asset_server.load(GltfAssetLabel::Scene(0).from_asset(FOX_PATH))),
            Transform::from_scale(Vec3::splat(0.07)),
        ))
        .observe(on_fox_ready);

    commands.spawn((
        HudText,
        Text::new("Loading Fox.glb..."),
        Node {
            position_type: PositionType::Absolute,
            top: px(12),
            left: px(12),
            ..default()
        },
    ));
}

fn on_fox_ready(
    ready: On<WorldInstanceReady>,
    mut commands: Commands,
    fox_clips: Res<FoxClips>,
    children: Query<&Children>,
    names: Query<&Name>,
    transforms: Query<&Transform>,
) {
    let root = commands.spawn((AnimationRoot::new(), BlendNode::new())).id();
    let idle = commands
        .spawn((
            BlendChildOf(root),
            AnimationClipNode::new(fox_clips.0[0].clone()),
            AnimationWeight(1.0),
            Anim2Repeat::Forever,
        ))
        .id();
    let sub_blend = commands
        .spawn((BlendChildOf(root), BlendNode::new(), AnimationWeight(0.5)))
        .id();
    let walk = commands
        .spawn((
            BlendChildOf(sub_blend),
            AnimationClipNode::new(fox_clips.0[1].clone()),
            AnimationWeight(1.0),
            Anim2Repeat::Forever,
        ))
        .id();
    let run = commands
        .spawn((
            BlendChildOf(sub_blend),
            AnimationClipNode::new(fox_clips.0[2].clone()),
            AnimationWeight(1.0),
            Anim2Repeat::Forever,
        ))
        .id();

    gltf_bridge::bind_gltf_hierarchy_to_animation2(
        &mut commands,
        root,
        ready.entity,
        &children,
        &names,
        &transforms,
    );

    commands.insert_resource(FoxBlendNodes {
        root,
        idle,
        walk,
        run,
    });
}

fn control_weights(
    keys: Res<ButtonInput<KeyCode>>,
    time: Res<Time>,
    nodes: Option<Res<FoxBlendNodes>>,
    mut weights: Query<&mut AnimationWeight>,
) {
    let Some(nodes) = nodes else {
        return;
    };
    let delta = time.delta_secs();

    let adjust = |entity: Entity, up: KeyCode, down: KeyCode, weights: &mut Query<&mut AnimationWeight>| {
        if let Ok(mut w) = weights.get_mut(entity) {
            if keys.pressed(up) {
                w.0 = (w.0 + delta).clamp(0.0, 1.0);
            }
            if keys.pressed(down) {
                w.0 = (w.0 - delta).clamp(0.0, 1.0);
            }
        }
    };

    adjust(nodes.idle, KeyCode::KeyQ, KeyCode::KeyA, &mut weights);
    adjust(nodes.walk, KeyCode::KeyW, KeyCode::KeyS, &mut weights);
    adjust(nodes.run, KeyCode::KeyE, KeyCode::KeyD, &mut weights);

    if keys.just_pressed(KeyCode::KeyR) {
        for entity in [nodes.idle, nodes.walk, nodes.run] {
            if let Ok(mut w) = weights.get_mut(entity) {
                w.0 = 1.0;
            }
        }
    }
}

fn update_hud(
    nodes: Option<Res<FoxBlendNodes>>,
    weights: Query<&AnimationWeight>,
    compiled: Query<&CompiledBlendGraph>,
    mut hud: Single<&mut Text, With<HudText>>,
) {
    let Some(nodes) = nodes else {
        return;
    };
    let idle = weights.get(nodes.idle).map_or(0.0, |w| w.0);
    let walk = weights.get(nodes.walk).map_or(0.0, |w| w.0);
    let run = weights.get(nodes.run).map_or(0.0, |w| w.0);
    let compile_gen = compiled
        .get(nodes.root)
        .map_or(0, CompiledBlendGraph::compile_generation);

    hud.0 = format!(
        "bevy_animation2 Blend Tree (compile gen: {compile_gen})\n\
         [Q/A] Idle: {idle:.2}\n\
         [W/S] Walk: {walk:.2} (under 0.5 BlendNode)\n\
         [E/D] Run:  {run:.2} (under 0.5 BlendNode)\n\
         [R] Reset weights"
    );
}
