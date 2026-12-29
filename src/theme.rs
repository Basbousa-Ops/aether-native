//! Overglow-inspired Liquid Glass theme palette & iced 0.13 style helpers.

use iced::gradient::Linear;
use iced::widget::{button, container, scrollable, slider, text_input};
use iced::{Background, Border, Color, Degrees, Shadow, Theme, Vector};

pub const BG_BASE: Color = Color::from_rgb(0.031, 0.027, 0.055); // #08070e
pub const BG_SIDEBAR: Color = Color::from_rgba(0.055, 0.051, 0.090, 0.92);
pub const BG_GLASS: Color = Color::from_rgba(0.095, 0.090, 0.145, 0.72);
pub const BG_GLASS_HOVER: Color = Color::from_rgba(0.145, 0.135, 0.215, 0.86);
pub const BG_PLAYER: Color = Color::from_rgba(0.055, 0.051, 0.088, 0.96);

pub const BORDER_GLASS: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.10);
pub const BORDER_LUMINOUS: Color = Color::from_rgba(0.65, 0.55, 1.0, 0.42);

pub const TEXT_PRIMARY: Color = Color::from_rgb(0.965, 0.965, 0.985); // #f6f6fb
pub const TEXT_SECONDARY: Color = Color::from_rgb(0.655, 0.655, 0.745); // #a7a7be
pub const TEXT_MUTED: Color = Color::from_rgb(0.435, 0.435, 0.525); // #6f6f86

pub const ACCENT_VIOLET: Color = Color::from_rgb(0.545, 0.361, 0.965); // #8b5cf6
pub const ACCENT_ROSE: Color = Color::from_rgb(0.957, 0.247, 0.369); // #f43f5e
pub const ACCENT_CYAN: Color = Color::from_rgb(0.133, 0.827, 0.933); // #22d3ee
pub const ACCENT_SPOTIFY: Color = Color::from_rgb(0.114, 0.725, 0.329); // #1db954

pub fn app_theme() -> Theme {
    Theme::custom(
        "Aether Liquid Glass".to_string(),
        iced::theme::Palette {
            background: BG_BASE,
            text: TEXT_PRIMARY,
            primary: ACCENT_VIOLET,
            success: ACCENT_SPOTIFY,
            danger: ACCENT_ROSE,
        },
    )
}

/// Deep obsidian-violet Liquid Glass backdrop gradient.
pub fn app_bg_style(_theme: &Theme) -> container::Style {
    let grad = Linear::new(Degrees(135.0))
        .add_stop(0.0, Color::from_rgb(0.055, 0.039, 0.110)) // deep indigo-violet
        .add_stop(0.48, Color::from_rgb(0.031, 0.027, 0.058)) // obsidian
        .add_stop(1.0, Color::from_rgb(0.020, 0.035, 0.065)); // midnight cyan tint
    container::Style {
        background: Some(Background::Gradient(grad.into())),
        ..Default::default()
    }
}

pub fn sidebar_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_SIDEBAR.into()),
        border: Border {
            color: BORDER_GLASS,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn glass_card_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_GLASS.into()),
        border: Border {
            color: BORDER_GLASS,
            width: 1.0,
            radius: 14.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.38),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 16.0,
        },
        ..Default::default()
    }
}

pub fn glass_card_active_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_GLASS_HOVER.into()),
        border: Border {
            color: BORDER_LUMINOUS,
            width: 1.0,
            radius: 14.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba(0.545, 0.361, 0.965, 0.22),
            offset: Vector::new(0.0, 4.0),
            blur_radius: 20.0,
        },
        ..Default::default()
    }
}

pub fn artwork_placeholder_style(_theme: &Theme) -> container::Style {
    let grad = Linear::new(Degrees(135.0))
        .add_stop(0.0, Color::from_rgba(0.545, 0.361, 0.965, 0.28))
        .add_stop(1.0, Color::from_rgba(0.133, 0.827, 0.933, 0.16));
    container::Style {
        background: Some(Background::Gradient(grad.into())),
        border: Border {
            color: BORDER_GLASS,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}

pub fn transparent_style(_theme: &Theme) -> container::Style {
    container::Style::default()
}

pub fn player_bar_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_PLAYER.into()),
        border: Border {
            color: BORDER_GLASS,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn badge_style(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(Color { a: 0.16, ..color }.into()),
        border: Border {
            color: Color { a: 0.45, ..color },
            width: 1.0,
            radius: 999.0.into(),
        },
        text_color: Some(color),
        ..Default::default()
    }
}

pub fn nav_button_style(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme: &Theme, status: button::Status| {
        let bg = if active {
            Some(Color { a: 0.22, ..ACCENT_VIOLET }.into())
        } else if matches!(status, button::Status::Hovered) {
            Some(Color::from_rgba(1.0, 1.0, 1.0, 0.07).into())
        } else {
            None
        };
        let border_color = if active {
            BORDER_LUMINOUS
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: bg,
            text_color: if active { TEXT_PRIMARY } else { TEXT_SECONDARY },
            border: Border {
                color: border_color,
                width: 1.0,
                radius: 10.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn pill_button_style(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme: &Theme, status: button::Status| {
        let bg = if active {
            ACCENT_VIOLET
        } else if matches!(status, button::Status::Hovered) {
            BG_GLASS_HOVER
        } else {
            BG_GLASS
        };
        button::Style {
            background: Some(bg.into()),
            text_color: if active { TEXT_PRIMARY } else { TEXT_SECONDARY },
            border: Border {
                color: if active { BORDER_LUMINOUS } else { BORDER_GLASS },
                width: 1.0,
                radius: 999.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn accent_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Color::from_rgb(0.62, 0.45, 0.99),
        button::Status::Pressed => Color::from_rgb(0.47, 0.29, 0.90),
        _ => ACCENT_VIOLET,
    };
    button::Style {
        background: Some(bg.into()),
        text_color: TEXT_PRIMARY,
        border: Border {
            color: BORDER_LUMINOUS,
            width: 1.0,
            radius: 999.0.into(),
        },
        ..Default::default()
    }
}

pub fn ghost_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Some(Color::from_rgba(1.0, 1.0, 1.0, 0.09).into()),
        button::Status::Pressed => Some(Color::from_rgba(1.0, 1.0, 1.0, 0.15).into()),
        _ => None,
    };
    button::Style {
        background: bg,
        text_color: TEXT_PRIMARY,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 999.0.into(),
        },
        ..Default::default()
    }
}

pub fn track_row_button_style(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme: &Theme, status: button::Status| {
        let bg = if active {
            Some(Color { a: 0.18, ..ACCENT_VIOLET }.into())
        } else if matches!(status, button::Status::Hovered) {
            Some(BG_GLASS_HOVER.into())
        } else {
            Some(BG_GLASS.into())
        };
        button::Style {
            background: bg,
            text_color: TEXT_PRIMARY,
            border: Border {
                color: if active { BORDER_LUMINOUS } else { BORDER_GLASS },
                width: 1.0,
                radius: 12.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn search_input_style(_theme: &Theme, status: text_input::Status) -> text_input::Style {
    let border_color = match status {
        text_input::Status::Focused => ACCENT_VIOLET,
        text_input::Status::Hovered => BORDER_LUMINOUS,
        _ => BORDER_GLASS,
    };
    text_input::Style {
        background: BG_GLASS.into(),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 12.0.into(),
        },
        icon: TEXT_SECONDARY,
        placeholder: TEXT_MUTED,
        value: TEXT_PRIMARY,
        selection: Color { a: 0.35, ..ACCENT_VIOLET },
    }
}

pub fn slider_style(_theme: &Theme, _status: slider::Status) -> slider::Style {
    slider::Style {
        rail: slider::Rail {
            backgrounds: (ACCENT_VIOLET.into(), Color::from_rgba(1.0, 1.0, 1.0, 0.14).into()),
            width: 4.0,
            border: Border {
                radius: 2.0.into(),
                ..Default::default()
            },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 6.0 },
            background: TEXT_PRIMARY.into(),
            border_width: 1.5,
            border_color: ACCENT_VIOLET,
        },
    }
}

pub fn scrollable_style(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut style = scrollable::default(theme, status);
    style.vertical_rail.scroller.color = Color::from_rgba(1.0, 1.0, 1.0, 0.16);
    style.vertical_rail.background = None;
    style
}
