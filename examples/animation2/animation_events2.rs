//! Side-by-side `bevy_animation2` equivalent of `examples/animation/animation_events.rs`.
//!
//! Uses native `EntityEvent` (`AnimationEvent<SetMessage>`) with no proc-macro
//! derive, no `BlendGraph` asset, and no `AnimationPlayer`.

use bevy::{
    color::palettes::css::{ALICE_BLUE, BLACK, CRIMSON},
    post_process::bloom::Bloom,
    prelude::*,
};
use bevy_animation2::{
    clip::AnimationClip as Anim2Clip,
    event::AnimationEvent as Anim2Event,
    graph::{AnimationClipNode, AnimationRoot},
    playback::RepeatAnimation as Anim2Repeat,
    AnimationPlugin as Animation2Plugin,
};

fn main() {
    App::new()
        .add_plugins((DefaultPlugins, Animation2Plugin))
        .add_systems(Startup, setup)
        .add_systems(Update, animate_text_opacity)
        .add_observer(on_set_message)
        .run();
}

#[derive(Component)]
struct MessageText;

// Plain `Clone` struct — no `#[derive(AnimationEvent)]` macro required!
#[derive(Clone)]
struct SetMessage {
    value: String,
    color: Color,
}

fn on_set_message(
    ev: On<Anim2Event<SetMessage>>,
    text: Single<(&mut Text2d, &mut TextColor), With<MessageText>>,
) {
    let (mut text, mut color) = text.into_inner();
    text.0 = ev.event.value.clone();
    color.0 = ev.event.color;
}

fn setup(mut commands: Commands, mut clips: ResMut<Assets<Anim2Clip>>) {
    commands.spawn((
        Camera2d,
        Camera {
            clear_color: ClearColorConfig::Custom(BLACK.into()),
            ..Default::default()
        },
        Bloom {
            intensity: 0.4,
            ..Bloom::NATURAL
        },
    ));

    commands.spawn((
        MessageText,
        Text2d::default(),
        TextFont {
            font_size: FontSize::Px(119.0),
            ..default()
        },
        TextColor(Color::NONE),
    ));

    let mut clip = Anim2Clip::default();
    clip.set_duration(2.0);
    clip.add_event(
        0.0,
        SetMessage {
            value: "HELLO".into(),
            color: ALICE_BLUE.into(),
        },
    );
    clip.add_event(
        1.0,
        SetMessage {
            value: "BYE".into(),
            color: CRIMSON.into(),
        },
    );

    // One-line spawn: no BlendGraph asset or AnimationPlayer needed.
    commands.spawn((
        AnimationRoot::new(),
        AnimationClipNode::new(clips.add(clip)),
        Anim2Repeat::Forever,
    ));
}

fn animate_text_opacity(mut colors: Query<&mut TextColor>, time: Res<Time>) {
    for mut color in &mut colors {
        let a = color.0.alpha();
        color.0.set_alpha(a - time.delta_secs());
    }
}
