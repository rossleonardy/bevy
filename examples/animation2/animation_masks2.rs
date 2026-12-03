//! Side-by-side `bevy_animation2` equivalent of `examples/animation/animation_masks.rs`.
//!
//! Demonstrates per-entity `AnimationMaskGroups` on skeleton bones and live
//! non-inverted `AnimationMask` toggling on clip node entities without mutating
//! any graph asset or recompiling the blend tree.
//!
//! Controls:
//! - Keys `1`..=`6`: cycle active clip (`Idle` -> `Walk` -> `Run` -> `Off`) for
//!   Head, Front Left Leg, Front Right Leg, Hind Left Leg, Hind Right Leg, Tail.

use bevy::{
    color::palettes::css::WHITE, prelude::*, world_serialization::WorldInstanceReady,
};
use bevy_animation2::{
    clip::AnimationClip as Anim2Clip,
    graph::{
        AdditiveBlendNode, AnimationClipNode, AnimationRoot, AnimationWeight, BlendChildOf,
        BlendNode,
    },
    mask::{AnimationMask as Anim2Mask, AnimationMaskGroups, MaskGroup},
    playback::RepeatAnimation as Anim2Repeat,
    target::AnimationTargetId as Anim2TargetId,
    AnimationPlugin as Animation2Plugin,
};

#[path = "helpers/gltf_bridge.rs"]
mod gltf_bridge;

const FOX_PATH: &str = "models/animated/Fox.glb";

const GROUP_NAMES: [&str; 6] = [
    "Head",
    "Front Left Leg",
    "Front Right Leg",
    "Hind Left Leg",
    "Hind Right Leg",
    "Tail",
];

const MASK_GROUP_PATHS: [(&str, &str); 6] = [
    (
        "root/_rootJoint/b_Root_00/b_Hip_01/b_Spine01_02/b_Spine02_03",
        "b_Neck_04/b_Head_05",
    ),
    (
        "root/_rootJoint/b_Root_00/b_Hip_01/b_Spine01_02/b_Spine02_03/b_LeftUpperArm_09",
        "b_LeftForeArm_010/b_LeftHand_011",
    ),
    (
        "root/_rootJoint/b_Root_00/b_Hip_01/b_Spine01_02/b_Spine02_03/b_RightUpperArm_06",
        "b_RightForeArm_07/b_RightHand_08",
    ),
    (
        "root/_rootJoint/b_Root_00/b_Hip_01/b_LeftLeg01_015",
        "b_LeftLeg02_016/b_LeftFoot01_017/b_LeftFoot02_018",
    ),
    (
        "root/_rootJoint/b_Root_00/b_Hip_01/b_RightLeg01_019",
        "b_RightLeg02_020/b_RightFoot01_021/b_RightFoot02_022",
    ),
    (
        "root/_rootJoint/b_Root_00/b_Hip_01/b_Tail01_012",
        "b_Tail02_013/b_Tail03_014",
    ),
];

#[derive(Resource)]
struct FoxClips([Handle<Anim2Clip>; 3]);

#[derive(Resource)]
struct MaskState {
    clip_nodes: [Entity; 3],
    // 0 = Idle, 1 = Walk, 2 = Run, 3 = Off
    group_selection: [usize; 6],
}

#[derive(Component)]
struct HudText;

fn main() {
    App::new()
        .add_plugins((
            DefaultPlugins.set(WindowPlugin {
                primary_window: Some(Window {
                    title: "Bevy Animation2 Masks Example".into(),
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
        .add_systems(Update, (handle_mask_keys, update_hud))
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
    let add_node = commands
        .spawn((BlendChildOf(root), AdditiveBlendNode, AnimationWeight(1.0)))
        .id();

    let all_groups = (0..6).map(MaskGroup);
    let clip_nodes: [Entity; 3] = std::array::from_fn(|i| {
        // Idle starts enabled for all groups; Walk and Run start excluded for all groups.
        let mask = if i == 0 {
            Anim2Mask::only(all_groups.clone())
        } else {
            Anim2Mask::none()
        };
        commands
            .spawn((
                BlendChildOf(add_node),
                AnimationClipNode::new(fox_clips.0[i].clone()),
                mask,
                Anim2Repeat::Forever,
            ))
            .id()
    });

    let bound = gltf_bridge::bind_gltf_hierarchy_to_animation2(
        &mut commands,
        root,
        ready.entity,
        &children,
        &names,
        &transforms,
    );

    // Tag each bone chain directly with `AnimationMaskGroups` on its entity.
    for (group_idx, (prefix_str, suffix_str)) in MASK_GROUP_PATHS.iter().enumerate() {
        let prefix: Vec<Name> = prefix_str.split('/').map(Name::new).collect();
        let suffix: Vec<Name> = suffix_str.split('/').map(Name::new).collect();
        let group = MaskGroup(group_idx as u32);

        for chain_len in 0..=suffix.len() {
            let id = Anim2TargetId::from_names(prefix.iter().chain(suffix[0..chain_len].iter()));
            if let Some(&bone_entity) = bound.get(&id) {
                commands
                    .entity(bone_entity)
                    .insert(AnimationMaskGroups::from_group(group));
            }
        }
    }

    commands.insert_resource(MaskState {
        clip_nodes,
        group_selection: [0; 6],
    });
}

fn handle_mask_keys(
    keys: Res<ButtonInput<KeyCode>>,
    state: Option<ResMut<MaskState>>,
    mut masks: Query<&mut Anim2Mask>,
) {
    let Some(mut state) = state else {
        return;
    };

    let key_map = [
        KeyCode::Digit1,
        KeyCode::Digit2,
        KeyCode::Digit3,
        KeyCode::Digit4,
        KeyCode::Digit5,
        KeyCode::Digit6,
    ];

    for (group_idx, key) in key_map.into_iter().enumerate() {
        if !keys.just_pressed(key) {
            continue;
        }
        state.group_selection[group_idx] = (state.group_selection[group_idx] + 1) % 4;
        let selected = state.group_selection[group_idx];
        let group = MaskGroup(group_idx as u32);

        for (clip_idx, &clip_entity) in state.clip_nodes.iter().enumerate() {
            if let Ok(mut mask) = masks.get_mut(clip_entity) {
                if selected == clip_idx {
                    mask.include_group(group);
                } else {
                    mask.exclude_group(group);
                }
            }
        }
    }
}

fn update_hud(state: Option<Res<MaskState>>, mut hud: Single<&mut Text, With<HudText>>) {
    let Some(state) = state else {
        return;
    };
    let labels = ["Idle", "Walk", "Run", "Off"];
    let mut text = String::from("bevy_animation2 Masks (press 1-6 to cycle each group):\n");
    for i in 0..6 {
        text.push_str(&format!(
            "[{}] {}: {}\n",
            i + 1,
            GROUP_NAMES[i],
            labels[state.group_selection[i]]
        ));
    }
    hud.0 = text;
}
