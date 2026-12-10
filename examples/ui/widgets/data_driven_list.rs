//! Demonstrates a data-driven list widget in `bevy_ui_widgets`.

use bevy::{
    input_focus::tab_navigation::{TabGroup, TabNavigationPlugin},
    prelude::*,
};

use bevy::ui::diff::DiffOutput;
use bevy::ui::diff::DiffOp;
use bevy::ui::diff::DiffItem;
use bevy::ui::diff::run_diff;
use bevy::ui::diff::apply_diff;


fn main() {
    let mut app = App::new();
    app
        .add_plugins((DefaultPlugins, TabNavigationPlugin))
        .add_systems(Startup, showcase.spawn());

    app.init_resource::<PlayerList>();

    app.add_systems(Update,
                    from_resource(|players: &PlayerList| players.0.clone())
                        .pipe(run_diff::<Player>)
                        .pipe(apply_diff::<PlayerListRoot, _, _, _>(player_row)));


    app.run();
}

#[derive(Resource)]
struct PlayerList(Vec<Player>);

impl Default for PlayerList {
    fn default() -> Self {
        Self(vec![Player { name: "Player 1".to_string() }])
    }
}

#[derive(Clone, Hash,)]
struct Player {
    name: String,
}

impl DiffItem for Player {
    type Id = String;
    fn id(&self) -> &Self::Id {
        &self.name
    }
    fn content_eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

pub fn player_row(player: &Player) -> impl Scene + use<> {
    bsn! {
        Node {
            width: percent(100.),
            height: px(48.),
            display: Display::Flex,
            align_items: AlignItems::Center,
        }
        BackgroundColor(Color::srgb(0.06, 0.07, 0.09))
        Text({player.name.clone()})
    }
}


pub fn from_resource<R, T>(
    mut extract: impl FnMut(&R) -> Vec<T> + Send + Sync + 'static,
) -> impl System<In = (), Out = Vec<T>>
where
    R: Resource,
    T: 'static,
{
    IntoSystem::into_system(move |res: Res<R>| extract(&res))
}



#[derive(Component, Default, Clone)]
struct PlayerListRoot;

fn low_level_api() -> impl SceneList {
    bsn_list! {
        Node {
            width: percent(100.),
            height: percent(100.),
        }
        PlayerListRoot
    }
}

fn showcase() -> impl SceneList {
    bsn_list! {
        Camera2d
        --
        Node {
            width: percent(100),
            height: percent(100),
            padding: UiRect::all(px(24)),
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Start,
            row_gap: px(12),
        }
        BackgroundColor(Color::srgb(0.06, 0.07, 0.09))
        Children [
            {low_level_api()}
        ]
    }
}
