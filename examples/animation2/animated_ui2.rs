//! Side-by-side `bevy_animation2` equivalent of `examples/animation/animated_ui.rs`.
//!
//! Demonstrates:
//! - Self-target animation (`clip.add_curve(...)` — no `Name`, `AnimationTargetId`, or `AnimatedBy`)
//! - Typed component registration (`register_animated_component::<UiTransform>()` & `TextColor`)
//! - Custom `AnimatedProperty` operating directly on `&TextColor` / `&mut TextColor`.

use core::{any::TypeId, f32::consts::TAU};

use bevy::prelude::*;
use bevy_animation2::{
    animated_field,
    clip::AnimationClip as Anim2Clip,
    curve::{
        AnimatedProperty, AnimationEvaluationError as Anim2Error,
        BlendableCurve as Anim2BlendableCurve, BlendableKeyframeCurve as Anim2KeyframeCurve,
        PropertyId,
    },
    graph::{AnimationClipNode, AnimationRoot},
    playback::RepeatAnimation as Anim2Repeat,
    AnimationAppExt, AnimationPlugin as Animation2Plugin,
};

fn main() {
    App::new()
        .add_plugins((DefaultPlugins, Animation2Plugin))
        .register_animated_component::<UiTransform>()
        .register_animated_component::<TextColor>()
        .add_systems(Startup, setup)
        .run();
}

fn setup(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    mut clips: ResMut<Assets<Anim2Clip>>,
) {
    let mut clip = Anim2Clip::default();

    clip.add_curve(Anim2BlendableCurve::new(
        animated_field!(UiTransform::scale),
        Anim2KeyframeCurve::new(
            [0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0]
                .into_iter()
                .zip([0.3, 1.0, 0.3, 1.0, 0.3, 1.0, 0.3].map(Vec2::splat)),
        )
        .expect("valid scale curve"),
    ));

    clip.add_curve(Anim2BlendableCurve::new(
        TextColorProperty,
        Anim2KeyframeCurve::new([0.0, 1.0, 2.0, 3.0].into_iter().zip([
            Srgba::RED,
            Srgba::GREEN,
            Srgba::BLUE,
            Srgba::RED,
        ]))
        .expect("valid color curve"),
    ));

    clip.add_curve(Anim2BlendableCurve::new(
        animated_field!(UiTransform::rotation),
        Anim2KeyframeCurve::new(
            [0.0, 1.0, 2.0, 3.0]
                .into_iter()
                .zip([0., TAU / 3., TAU / 1.5, TAU].map(Rot2::radians)),
        )
        .expect("valid rotation curve"),
    ));

    let clip_handle = clips.add(clip);

    commands.spawn(Camera2d);

    commands
        .spawn(Node {
            position_type: PositionType::Absolute,
            top: px(0),
            left: px(0),
            right: px(0),
            bottom: px(0),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..default()
        })
        .with_child((
            Text::new("Bevy"),
            TextFont {
                font: asset_server.load("fonts/FiraSans-Bold.ttf").into(),
                font_size: FontSize::Px(80.),
                ..default()
            },
            TextColor(Color::Srgba(Srgba::RED)),
            TextLayout::justify(Justify::Center),
            // Self-targeted single-entity animation: no Name/AnimatedBy/BlendGraph/AnimationPlayer!
            AnimationRoot::new(),
            AnimationClipNode::new(clip_handle),
            Anim2Repeat::Forever,
        ));
}

#[derive(Clone)]
struct TextColorProperty;

impl AnimatedProperty for TextColorProperty {
    type Component = TextColor;
    type Value = Srgba;

    fn get<'a>(&self, component: &'a TextColor) -> Result<&'a Srgba, Anim2Error> {
        match component.0 {
            Color::Srgba(ref color) => Ok(color),
            _ => Err(Anim2Error::PropertyNotPresent(TypeId::of::<Srgba>())),
        }
    }

    fn get_mut<'a>(&self, component: &'a mut TextColor) -> Result<&'a mut Srgba, Anim2Error> {
        match component.0 {
            Color::Srgba(ref mut color) => Ok(color),
            _ => Err(Anim2Error::PropertyNotPresent(TypeId::of::<Srgba>())),
        }
    }

    fn property_id(&self) -> PropertyId {
        PropertyId::Custom {
            component: TypeId::of::<TextColor>(),
            property: TypeId::of::<Self>(),
        }
    }
}
