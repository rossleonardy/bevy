use bevy_app::Propagate;
use bevy_color::Srgba;
use bevy_ecs::{
    event::EntityEvent, hierarchy::Children, observer::On, reflect::ReflectComponent,
    system::Commands,
};
use bevy_reflect::{prelude::ReflectDefault, Reflect};
use bevy_scene::{bsn, bsn_list, on, Scene, SceneComponent, SceneList};
use bevy_text::{FontSourceTemplate, FontWeight};
use bevy_ui::{
    px, vh, vw, widget::Text, AlignItems, BoxShadow, Display, FixedNode, FlexDirection,
    GlobalZIndex, JustifyContent, Node, OverrideClip, PositionType, UiRect, Val,
};
use bevy_ui_widgets::{
    Activate, Dialog, DialogDragHandle, ModalDialog, ModalDialogBarrier, RequestClose,
};

use crate::{
    constants::{border, font, fonts, icons, radius, space},
    controls::{ButtonVariant, FeathersToolButton},
    display::icon,
    font_styles::InheritableFont,
    theme::{
        InheritableThemeTextColor, SurfaceLevel, ThemeBackgroundColor, ThemeBorderColor,
        ThemeContext, ThemedText,
    },
    tokens,
};

/// Props used to construct a [`FeathersDialog`] scene.
pub struct FeathersDialogProps {
    /// Content of this dialog box.
    pub contents: Box<dyn SceneList>,
    /// How wide this dialog box should be.
    pub width: Val,
}

impl Default for FeathersDialogProps {
    fn default() -> Self {
        Self {
            contents: Box::new(bsn_list! {}),
            width: Val::Auto,
        }
    }
}

/// A modal dialog box
#[derive(SceneComponent, Default, Clone, Reflect)]
#[scene(FeathersDialogProps)]
#[reflect(Component, Clone, Default)]
pub struct FeathersDialog;

impl FeathersDialog {
    /// Scene function for modal dialog.
    pub fn scene(props: FeathersDialogProps) -> impl Scene {
        bsn! {
            Node {
                display: Display::Flex,
                position_type: PositionType::Absolute,
                left: px(0),
                right: px(0),
                top: px(0),
                bottom: px(0),
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                padding: UiRect::axes(vw(0.05), vh(0.05)),
            }
            ModalDialogBarrier
            FixedNode
            OverrideClip
            GlobalZIndex(99) // One less than menu layer
            Children [
                Node {
                    display: Display::Flex,
                    flex_direction: FlexDirection::Column,
                    align_items: AlignItems::Stretch,
                    border_radius: {radius::M},
                    padding: {space::M},
                    border: border::THIN,
                    row_gap: {space::M},
                    width: {props.width},
                }
                ModalDialog
                ThemeBackgroundColor(tokens::DIALOG_BG)
                ThemeBorderColor(tokens::DIALOG_BORDER)
                InheritableThemeTextColor(tokens::DIALOG_TEXT)
                BoxShadow::new(
                    Srgba::BLACK.with_alpha(0.9).into(),
                    px(0),
                    px(0),
                    px(1),
                    px(4),
                )
                Children [
                    {props.contents}
                ]
            ]
        }
    }
}

/// Props used to construct a [`FeathersFloatingDialog`] scene.
pub struct FeathersFloatingDialogProps {
    /// Title shown in the window's drag bar.
    pub title: String,
    /// Body content of the window.
    pub contents: Box<dyn SceneList>,
    /// How wide the window should be.
    pub width: Val,
    /// Initial left offset (the window is absolutely positioned).
    pub left: Val,
    /// Initial top offset.
    pub top: Val,
}

impl Default for FeathersFloatingDialogProps {
    fn default() -> Self {
        Self {
            title: String::new(),
            contents: Box::new(bsn_list! {}),
            width: Val::Auto,
            left: px(120),
            top: px(120),
        }
    }
}

/// A non-modal, movable floating dialog with a draggable title bar and a close button.
#[derive(SceneComponent, Default, Clone, Reflect)]
#[scene(FeathersFloatingDialogProps)]
#[reflect(Component, Clone, Default)]
pub struct FeathersFloatingDialog;

impl FeathersFloatingDialog {
    /// Scene function for a floating window.
    pub fn scene(props: FeathersFloatingDialogProps) -> impl Scene {
        bsn! {
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Stretch,
                position_type: PositionType::Absolute,
                left: {props.left},
                top: {props.top},
                border_radius: {radius::M},
                border: border::THIN,
                width: {props.width},
            }
            Dialog
            ThemeBackgroundColor(tokens::DIALOG_BG)
            ThemeBorderColor(tokens::DIALOG_BORDER)
            InheritableThemeTextColor(tokens::DIALOG_TEXT)
            BoxShadow::new(
                Srgba::BLACK.with_alpha(0.9).into(),
                px(0),
                px(0),
                px(1),
                px(4),
            )
            // Closing despawns the window.
            on(|close: On<RequestClose>, mut commands: Commands| {
                commands.entity(close.event_target()).despawn();
            })
            Children [
                // Title bar; dragging it moves the window.
                Node {
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::SpaceBetween,
                    padding: {space::M},
                }
                DialogDragHandle
                InheritableThemeTextColor(tokens::DIALOG_HEADER_TEXT)
                ThemeBackgroundColor(tokens::DIALOG_HEADER_BG)
                Propagate::<ThemeContext>(ThemeContext(SurfaceLevel::Higher))
                InheritableFont {
                    font: FontSourceTemplate::Families(fonts::SANS),
                    font_size: {font::L},
                    weight: FontWeight::BOLD,
                }
                Children [
                    Text({props.title}) ThemedText
                    --
                    @FeathersDialogClose
                ]
                --
                @FeathersDialogBody
                Children [
                    {props.contents}
                ]
            ]
        }
    }
}

/// Header section for a modal dialog
#[derive(SceneComponent, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
pub struct FeathersDialogHeader;

impl FeathersDialogHeader {
    /// Scene function for modal dialog header.
    pub fn scene() -> impl Scene {
        bsn! {
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::SpaceBetween,
                padding: {space::M},
            }
            Propagate::<ThemeContext>(ThemeContext(SurfaceLevel::Higher))
            ThemeBackgroundColor(tokens::DIALOG_HEADER_BG)
            InheritableFont {
                font: FontSourceTemplate::Families(fonts::SANS),
                font_size: {font::L},
                weight: FontWeight::BOLD,
            }
        }
    }
}

/// Close button for dialog header
#[derive(SceneComponent, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
pub struct FeathersDialogClose;

impl FeathersDialogClose {
    /// Scene function for dialog close button.
    pub fn scene() -> impl Scene {
        bsn! {
            @FeathersToolButton {
                @variant: ButtonVariant::Plain,
                @caption: bsn! { @icon(icons::X) }
            }
            on(|activate: On<Activate>, mut commands: Commands| {
                commands.trigger(RequestClose { source: activate.event_target() });
            })
        }
    }
}

/// Central body section for a modal dialog
#[derive(SceneComponent, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
pub struct FeathersDialogBody;

impl FeathersDialogBody {
    /// Scene function for modal dialog body.
    pub fn scene() -> impl Scene {
        bsn! {
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Stretch,
                padding: {space::M},
            }
            Propagate::<ThemeContext>(ThemeContext(SurfaceLevel::Floating))
            InheritableFont {
                font: FontSourceTemplate::Families(fonts::SANS),
                font_size: {font::M},
                weight: FontWeight::NORMAL,
            }
        }
    }
}

/// Footer section for a modal dialog
#[derive(SceneComponent, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
pub struct FeathersDialogFooter;

impl FeathersDialogFooter {
    /// Scene function for modal dialog footer.
    pub fn scene() -> impl Scene {
        bsn! {
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::FlexEnd,
                column_gap: {space::M},
                padding: {space::M},
            }
            Propagate::<ThemeContext>(ThemeContext(SurfaceLevel::Floating))
            InheritableFont {
                font: FontSourceTemplate::Families(fonts::SANS),
                font_size: {font::M},
                weight: FontWeight::NORMAL,
            }
        }
    }
}
